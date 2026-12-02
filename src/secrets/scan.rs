//! Scanning text and repositories for secrets. Pure and char-safe: nothing
//! here prints, exits or slices a `str` at an unchecked byte offset.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, anyhow};
use globset::{Glob, GlobMatcher};

use super::rules::{
    BENIGN_KEY_SUFFIXES, KEY_RE, NETRC_ID, Rule, RuleKind, is_placeholder, rules, shannon_entropy,
};
use crate::config::{AllowEntry, Config};
use crate::env::REPO_HOME_DIR;
use crate::util::open_regular;

/// Files larger than this are not scanned by `scan_repo`.
pub const MAX_SCAN_BYTES: u64 = 5 * 1024 * 1024;
const BINARY_SNIFF: usize = 8 * 1024;
const MAX_GENERIC_ATTEMPTS: usize = 256;
const ALLOW_MARKER: &str = "doti:allow";

/// One potential secret. `masked` never contains the secret (see [`mask`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// 1-based line number.
    pub line: usize,
    /// 1-based column, counted in chars.
    pub column: usize,
    pub rule_id: &'static str,
    pub description: &'static str,
    pub masked: String,
    /// Length of the secret in chars.
    pub len: usize,
}

/// `prefix…(N chars)`; the prefix is shown only for rules with a fixed public prefix.
pub fn mask(secret: &str, public_prefix: Option<&str>) -> String {
    format!(
        "{}…({} chars)",
        public_prefix.unwrap_or(""),
        secret.chars().count()
    )
}

struct Raw<'a> {
    rule: &'a Rule,
    span: Range<usize>,
    prefix: Option<Range<usize>>,
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Scan `text` line by line. A line containing `doti:allow` is skipped.
/// `file_name` enables file-specific rules (`.netrc`-style passwords).
pub fn scan_text(text: &str, file_name: Option<&str>) -> Vec<Finding> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.contains(ALLOW_MARKER) {
            continue;
        }
        let lower = line.to_lowercase();
        let mut kept: Vec<Raw<'_>> = Vec::new();
        for rule in rules() {
            if let Some(names) = rule.file_names
                && !file_name.is_some_and(|f| names.iter().any(|n| n.eq_ignore_ascii_case(f)))
            {
                continue;
            }
            if !rule.keywords.is_empty() && !rule.keywords.iter().any(|k| lower.contains(k)) {
                continue;
            }
            let found = match rule.kind {
                RuleKind::Pattern => pattern_matches(rule, line),
                RuleKind::Generic => generic_matches(rule, line),
            };
            for raw in found {
                if !kept.iter().any(|k| overlaps(&k.span, &raw.span)) {
                    kept.push(raw);
                }
            }
        }
        kept.sort_by_key(|k| k.span.start);
        for k in kept {
            // Offsets come from regex matches, hence always char boundaries.
            let secret = &line[k.span.clone()];
            let prefix = k.prefix.as_ref().map(|p| &line[p.clone()]);
            out.push(Finding {
                line: idx + 1,
                column: line[..k.span.start].chars().count() + 1,
                rule_id: k.rule.id,
                description: k.rule.description,
                masked: mask(secret, prefix),
                len: secret.chars().count(),
            });
        }
    }
    out
}

fn pattern_matches<'a>(rule: &'a Rule, line: &str) -> Vec<Raw<'a>> {
    let mut out = Vec::new();
    // `.netrc` has no comments, but prose such as `# the password is …` is common.
    if rule.id == NETRC_ID && line.trim_start().starts_with('#') {
        return out;
    }
    for caps in rule.regex.captures_iter(line) {
        let Some(m) = caps.name("secret") else {
            continue;
        };
        let secret = m.as_str();
        let before = line[..m.start()].chars().next_back();
        let after = line[m.end()..].chars().next();
        if !rule.bounds.accepts(before, after) {
            continue;
        }
        if rule
            .min_entropy
            .is_some_and(|t| shannon_entropy(secret) < t)
        {
            continue;
        }
        if rule.validate.is_some_and(|v| !v(secret)) {
            continue;
        }
        out.push(Raw {
            rule,
            span: m.range(),
            prefix: caps.name("prefix").map(|p| p.range()),
        });
    }
    out
}

fn value_is_url_without_userinfo(v: &str) -> bool {
    let Some((_, rest)) = v.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.contains('@')
}

/// Value checks of the generic rule (spec 8.7).
fn generic_value_ok(v: &str) -> bool {
    if v.chars().count() < 8 || v.chars().any(char::is_whitespace) {
        return false;
    }
    if v.starts_with('/') || v.starts_with("~/") || v.starts_with("./") || v.starts_with('$') {
        return false;
    }
    if value_is_url_without_userinfo(v) || is_placeholder(v) {
        return false;
    }
    let entropy = shannon_entropy(v);
    if entropy < 3.0 {
        return false;
    }
    let plain_words = v
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    !(plain_words && entropy < 3.5)
}

fn key_is_secret_name(key: &str) -> bool {
    if !KEY_RE.is_match(key) {
        return false;
    }
    let bare = key.trim_matches(['"', '\'']);
    let last = bare
        .rsplit(['_', '.', '-', ' ', '\t'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    !BENIGN_KEY_SUFFIXES.contains(&last.as_str())
}

fn generic_matches<'a>(rule: &'a Rule, line: &str) -> Vec<Raw<'a>> {
    let mut out = Vec::new();
    let mut pos = 0;
    for _ in 0..MAX_GENERIC_ATTEMPTS {
        let Some(caps) = rule.regex.captures_at(line, pos) else {
            break;
        };
        let (Some(whole), Some(key)) = (caps.get(0), caps.name("key")) else {
            break;
        };
        let value = caps
            .name("dq")
            .or_else(|| caps.name("sq"))
            .or_else(|| caps.name("raw"));
        let accepted = value.and_then(|v| {
            let mut range = v.range();
            if caps.name("raw").is_some() {
                let trimmed = v.as_str().trim_end_matches([',', ';', ')', ']', '}']);
                range.end = range.start + trimmed.len();
            }
            (key_is_secret_name(key.as_str()) && generic_value_ok(&line[range.clone()]))
                .then_some(range)
        });
        match accepted {
            Some(range) => {
                pos = whole.end();
                out.push(Raw {
                    rule,
                    span: range,
                    prefix: None,
                });
            }
            // Keep looking inside the value (e.g. `url = "…?password=…"`).
            None => pos = key.end(),
        }
        if pos >= line.len() {
            break;
        }
    }
    out
}

// ---- allow list ---------------------------------------------------------------

/// `[secrets] allow` entries compiled: a glob over the path and a rule id (or `*`).
#[derive(Clone, Debug, Default)]
pub struct AllowList {
    entries: Vec<(GlobMatcher, bool, String)>,
}

impl AllowList {
    pub fn none() -> AllowList {
        AllowList::default()
    }

    pub fn new(entries: &[AllowEntry]) -> Result<AllowList> {
        let mut out = Vec::new();
        for e in entries {
            let glob = Glob::new(&e.path)
                .map_err(|err| anyhow!("secrets.allow: invalid glob {:?}: {err}", e.path))?;
            out.push((
                glob.compile_matcher(),
                !e.path.contains('/'),
                e.rule.clone(),
            ));
        }
        Ok(AllowList { entries: out })
    }

    pub fn from_config(config: &Config) -> Result<AllowList> {
        AllowList::new(&config.secrets.allow)
    }

    /// Is `rule_id` allowed for `path`? A pattern without `/` also matches the file name.
    pub fn is_allowed(&self, path: &Path, rule_id: &str) -> bool {
        self.entries.iter().any(|(m, by_name, rule)| {
            (rule == "*" || rule == rule_id)
                && (m.is_match(path)
                    || (*by_name && path.file_name().is_some_and(|n| m.is_match(Path::new(n)))))
        })
    }
}

// ---- repository scan ----------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoFinding {
    /// Path relative to the repo root.
    pub path: PathBuf,
    pub finding: Finding,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub findings: Vec<RepoFinding>,
    pub files_scanned: usize,
    pub skipped_binary: usize,
    pub skipped_large: usize,
    /// Listed files that could not be read (excluding files that vanished).
    pub unreadable: Vec<(PathBuf, String)>,
    /// The file list came from `git ls-files` (otherwise a directory walk).
    pub used_git: bool,
}

fn git_file_list(repo: &Path) -> Option<BTreeSet<PathBuf>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        out.stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| PathBuf::from(std::ffi::OsStr::from_bytes(p)))
            .collect(),
    )
}

fn walk_file_list(repo: &Path) -> BTreeSet<PathBuf> {
    walkdir::WalkDir::new(repo)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".git")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.path().strip_prefix(repo).ok().map(Path::to_path_buf))
        .collect()
}

/// Scan every file of the repo at `repo` (never the current directory).
///
/// Files come from `git -C <repo> ls-files -z --cached --others --exclude-standard`
/// (so `.gitignore` is respected and non-ASCII names are not C-quoted), or from a
/// directory walk skipping `.git` when that fails. Binary files and files over
/// 5 MiB are counted, not scanned. `allow` entries match the repo-relative path
/// and, for files below `home/`, the home-relative path.
pub fn scan_repo(repo: &Path, allow: &AllowList) -> Result<ScanReport> {
    if !repo.is_dir() {
        return Err(anyhow!("{} is not a directory", repo.display()));
    }
    let mut report = ScanReport::default();
    let files = match git_file_list(repo) {
        Some(f) => {
            report.used_git = true;
            f
        }
        None => walk_file_list(repo),
    };
    for rel in files {
        let path = repo.join(&rel);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                report.unreadable.push((rel, e.to_string()));
                continue;
            }
        };
        if !meta.file_type().is_file() {
            continue; // symlinks, submodule directories
        }
        if meta.len() > MAX_SCAN_BYTES {
            report.skipped_large += 1;
            continue;
        }
        let bytes = match open_regular(&path).and_then(|(mut f, _)| {
            let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
            f.by_ref().take(MAX_SCAN_BYTES + 1).read_to_end(&mut buf)?;
            Ok(buf)
        }) {
            Ok(b) => b,
            Err(e) => {
                report.unreadable.push((rel, e.to_string()));
                continue;
            }
        };
        if crate::text::looks_binary(&bytes[..bytes.len().min(BINARY_SNIFF)]) {
            report.skipped_binary += 1;
            continue;
        }
        report.files_scanned += 1;
        let name = rel.file_name().and_then(|n| n.to_str());
        let home_rel = rel.strip_prefix(REPO_HOME_DIR).ok();
        for finding in scan_text(&String::from_utf8_lossy(&bytes), name) {
            let allowed = allow.is_allowed(&rel, finding.rule_id)
                || home_rel.is_some_and(|h| allow.is_allowed(h, finding.rule_id));
            if !allowed {
                report.findings.push(RepoFinding {
                    path: rel.clone(),
                    finding,
                });
            }
        }
    }
    report.findings.sort_by(|a, b| {
        (&a.path, a.finding.line, a.finding.column).cmp(&(
            &b.path,
            b.finding.line,
            b.finding.column,
        ))
    });
    Ok(report)
}

/// Is `id` one of the known rule ids? (Useful to validate `[secrets] allow`.)
pub fn is_known_rule(id: &str) -> bool {
    id == "*" || rules().iter().any(|r| r.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // All values below are fabricated; none is a live credential.
    const GH: &str = concat!("ghp_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");
    const AWS: &str = concat!("AKIA", "Q3TZ5R7WJ2KX9PLM");
    const PW: &str = "Xk29vLq0pZr81mNw";

    fn ids(text: &str) -> Vec<&'static str> {
        scan_text(text, None)
            .into_iter()
            .map(|f| f.rule_id)
            .collect()
    }

    fn ids_named(text: &str, name: &str) -> Vec<&'static str> {
        scan_text(text, Some(name))
            .into_iter()
            .map(|f| f.rule_id)
            .collect()
    }

    /// (rule id, file name, positives, negatives)
    type Case = (&'static str, Option<&'static str>, Vec<String>, Vec<String>);

    fn cases() -> Vec<Case> {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        vec![
            (
                "private-key",
                None,
                s(&[
                    concat!("-----BEGIN RSA PRIVATE", " KEY-----"),
                    concat!("-----BEGIN PRIVATE", " KEY-----"),
                    concat!("-----BEGIN OPENSSH PRIVATE", " KEY-----"),
                    concat!("  -----BEGIN PGP PRIVATE", " KEY BLOCK-----"),
                ]),
                s(&[
                    "-----BEGIN PUBLIC KEY-----",
                    "-----BEGIN CERTIFICATE-----",
                    "private key rotation policy",
                ]),
            ),
            (
                "aws-access-key-id",
                None,
                s(&[
                    &format!("aws_access_key_id = {AWS}"),
                    &format!("key: \"{AWS}\""),
                    concat!("AKIA", "Q3TZ5R7WJ2KX9PLM"),
                    concat!("ASIA", "Q3TZ5R7WJ2KX9PLM"),
                ]),
                s(&[
                    concat!("AKIA", "IOSFODNN7EXAMPLE"),
                    "AKIAQ3TZ5R7WJ2KX9PL",
                    concat!("AKIA", "Q3TZ5R7WJ2KX9PLMQ"),
                    &format!("blob/{AWS}/more"),
                    &format!("YWJjZGVm{AWS}ZGVmZ2hp"),
                    "akiaq3tz5r7wj2kx9plm",
                ]),
            ),
            (
                "github-token",
                None,
                s(&[
                    &format!("token = {GH}"),
                    &format!("https://x/?t={GH}"),
                    concat!("gho_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6"),
                    concat!("ghs_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6"),
                ]),
                s(&[
                    "ghp_short",
                    "ghx_aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6",
                    concat!("xghp_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6"),
                    "ghp_ghp_ghp",
                ]),
            ),
            (
                "github-fine-grained-token",
                None,
                s(&[concat!(
                    "github_pat_",
                    "11ABCDEFG0aB3dE6gH9jK2_mN5pQ8sT1vW4yZ7bC0eF3hJ6kL9nM2"
                )]),
                s(&[
                    "github_pat_short",
                    concat!(
                        "my_github_pat_",
                        "11ABCDEFG0aB3dE6gH9jK2_mN5pQ8sT1vW4yZ7bC0eF3hJ6kL9nM2"
                    ),
                ]),
            ),
            (
                "gitlab-token",
                None,
                s(&[
                    concat!("glpat-", "aB3dE6gH9jK2mN5pQ8sT"),
                    concat!("GITLAB_TOKEN=glpat-", "aB3dE6gH9jK2mN5pQ8sT1v"),
                ]),
                s(&[
                    "glpat-short",
                    concat!("noglpat-", "aB3dE6gH9jK2mN5pQ8sT1vW4"),
                ]),
            ),
            (
                "slack-token",
                None,
                s(&[
                    concat!(
                        "xoxb-",
                        "123456789012-1234567890123-AbCdEfGhIjKlMnOpQrStUvWx"
                    ),
                    concat!(
                        "SLACK=xoxp-",
                        "1234567890-1234567890-1234567890-abcdef0123456789"
                    ),
                    concat!(
                        "xapp-",
                        "1-A0123456789-1234567890123-abcdef0123456789abcdef"
                    ),
                ]),
                s(&["xoxb-", "xoxb-1234", "box-xoxb"]),
            ),
            (
                "slack-webhook",
                None,
                s(&[concat!(
                    "hook = https://hooks.slack.com/services/",
                    "T01234ABCDE/B01234ABCDE/aB3dE6gH9jK2mN5pQ8sT1vW4"
                )]),
                s(&[
                    "https://hooks.slack.com/services/",
                    "https://hooks.slack.com/docs",
                ]),
            ),
            (
                "stripe-key",
                None,
                s(&[
                    concat!("sk_live_", "aB3dE6gH9jK2mN5pQ8sT1vW4"),
                    concat!("STRIPE=sk_test_", "aB3dE6gH9jK2mN5pQ8sT1vW4"),
                    concat!("rk_live_", "aB3dE6gH9jK2mN5pQ8sT1vW4"),
                ]),
                s(&[
                    "sk_live_short",
                    "sk_prod_aB3dE6gH9jK2mN5pQ8sT1vW4",
                    concat!("task_live_", "aB3dE6gH9jK2mN5pQ8sT1vW4"),
                ]),
            ),
            (
                "openai-api-key",
                None,
                s(&[
                    concat!("OPENAI=sk-proj-", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF"),
                    concat!("sk-svcacct-", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7b"),
                    concat!("sk-admin-", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7b_-x"),
                ]),
                s(&[
                    "sk-proj-short",
                    "sk-project-aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF",
                    concat!("risk-proj-", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF"),
                ]),
            ),
            (
                "openai-legacy-key",
                None,
                s(&[concat!(
                    "OPENAI_API_KEY=sk-",
                    "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6kL9nM2qR5tU8"
                )]),
                s(&[
                    concat!("sk-", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6kL9nM2qR5tU8x"),
                    "sk-short",
                    concat!("task-", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6kL9nM2qR5tU8"),
                    concat!("sk-", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                ]),
            ),
            (
                "anthropic-api-key",
                None,
                s(&[
                    concat!(
                        "ANTHROPIC_API_KEY=sk-ant-",
                        "api03-aB3dE6gH9jK2mN5pQ8sT1vW4yZ7b"
                    ),
                    concat!("sk-ant-", "aB3dE6gH9jK2mN5pQ8sT"),
                ]),
                s(&[
                    "sk-ant-short",
                    "sk-anthropic-aB3dE6gH9jK2mN5pQ8sT1vW4",
                    concat!("ask-ant-", "aB3dE6gH9jK2mN5pQ8sT1vW4"),
                ]),
            ),
            (
                "google-api-key",
                None,
                s(&[
                    concat!("key=AIza", "SyA1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q"),
                    concat!("\"AIza", "SyA1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q\""),
                ]),
                s(&[
                    "AIzaShort",
                    concat!("AIza", "SyA1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6QEXTRA"),
                    concat!("xAIza", "SyA1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q"),
                ]),
            ),
            (
                "npm-token",
                None,
                s(&[
                    concat!(
                        "//registry.npmjs.org/:_authToken=npm_",
                        "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6"
                    ),
                    concat!("NPM=npm_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6"),
                ]),
                s(&[
                    "npm_short",
                    "npm_install_all_the_things",
                    concat!("mynpm_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6"),
                ]),
            ),
            (
                "pypi-token",
                None,
                s(&[concat!(
                    "password = pypi-AgEI",
                    "cHlwaS5vcmcCJGE4ZjAxMjM0LTU2NzgtOWFiYy1kZWYwLTEyMzQ1Njc4OWFiYwACKlszLCJ4Il0AAAYg"
                )]),
                s(&[
                    "pypi-AgEIcHlwaS5vcmc",
                    "pypi-other-token-format-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ]),
            ),
            (
                "jwt",
                None,
                s(&[concat!(
                    "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9",
                    ".eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r_wW1gFWFOEjXk"
                )]),
                s(&[
                    "eyJhbGciOiJIUzI1NiJ9",
                    concat!("eyJhbGciOiJIUzI1NiJ9", ".eyJzdWIiOiIxMjM0NTY3ODkwIn0"),
                    "a.b.c",
                ]),
            ),
            (
                "age-secret-key",
                None,
                s(&[concat!(
                    "AGE-SECRET-KEY-1",
                    "QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ"
                )]),
                s(&[
                    "AGE-SECRET-KEY-1SHORT",
                    "age1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
                ]),
            ),
            (
                "netrc-password",
                Some(".netrc"),
                s(&[
                    "machine example.com login me password x",
                    "password hunter2",
                    "  password \"pa ss\"",
                ]),
                s(&[
                    "password ${NETRC_PW}",
                    "machine example.com login me",
                    "# the password is stored elsewhere",
                ]),
            ),
            (
                "url-credentials",
                None,
                s(&[
                    "postgres://admin:Xk29vLq0pZr8@db.internal:5432/app",
                    "git remote add o https://me:tok3nValue@github.com/me/r.git",
                    "url: \"redis://:s3cretPw@cache:6379\"".trim_start_matches("url: "),
                ]),
                s(&[
                    "https://example.org:8080/path",
                    "https://github.com/me/repo.git",
                    "git@github.com:me/repo.git",
                    "ssh://git@github.com/me/repo",
                    "postgres://user:${DB_PASSWORD}@db/app",
                    "postgres://user:password@localhost/app",
                    "http://localhost:3000/@me",
                ]),
            ),
            (
                "generic-secret",
                None,
                s(&[
                    &format!("password = \"{PW}\""),
                    &format!("PASSWORD={PW}"),
                    &format!("\"api_key\": \"{PW}\""),
                    &format!("set imap_pass=\"{PW}\""),
                    "export AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYzzzzzzzzz",
                    &format!("client_secret: '{PW}'"),
                    &format!("my.auth-token = {PW}"),
                    &format!("--password={PW}"),
                    &format!("db_password={PW}  # prod"),
                    &format!("{{\"token\":\"{PW}\"}}"),
                    &format!("note=x password={PW}"),
                    &format!("url = \"https://h/?password={PW}\""),
                    "secret = \"p4$$w0rd!Zq\"",
                ]),
                s(&[
                    "password = \"${DB_PASSWORD}\"",
                    "password = $(pass show db)",
                    "password=$DB_PASSWORD",
                    "token = \"<your-token>\"",
                    "secret: changeme-please",
                    "password = \"short\"",
                    "password = \"correct horse battery\"",
                    "password = null",
                    "password = /run/secrets/db_password",
                    "token_file = \"/home/me/.token\"",
                    "api_key = \"{{ vault_api_key }}\"",
                    "password = \"xxxxxxxxxxxx\"",
                    "token = \"abcdefgh\"",
                    "secret = \"aaaaaaaaaaaa\"",
                    "password: example-password",
                    "# password",
                    "tokenizer = \"cl100k_base\"",
                    "mypassword_hint = true",
                    "bypass = Xk29vLq0pZr81mNw",
                ]),
            ),
        ]
    }

    #[test]
    fn per_rule_positive_and_negative_cases_by_id() {
        for (id, file, positives, negatives) in cases() {
            for p in &positives {
                let got: Vec<_> = scan_text(p, file).into_iter().map(|f| f.rule_id).collect();
                assert!(
                    got.contains(&id),
                    "{id}: expected a finding in {p:?}, got {got:?}"
                );
            }
            for n in &negatives {
                let got: Vec<_> = scan_text(n, file).into_iter().map(|f| f.rule_id).collect();
                assert!(!got.contains(&id), "{id}: unexpected finding in {n:?}");
            }
        }
    }

    #[test]
    fn every_rule_has_cases() {
        let covered: BTreeSet<&str> = cases().iter().map(|c| c.0).collect();
        for r in rules() {
            assert!(covered.contains(r.id), "rule {} has no test cases", r.id);
        }
    }

    #[test]
    fn netrc_rule_only_applies_to_netrc_style_files() {
        let line = "machine h login me password x";
        assert_eq!(ids_named(line, ".netrc"), ["netrc-password"]);
        assert_eq!(ids_named(line, "_netrc"), ["netrc-password"]);
        assert_eq!(ids_named(line, ".authinfo"), ["netrc-password"]);
        assert!(ids_named(line, "notes.txt").is_empty());
        assert!(ids(line).is_empty());
    }

    #[test]
    fn h2_masked_output_never_contains_the_secret() {
        // The old scanner printed `password = "hunter2hunter2"` verbatim.
        for (id, file, positives, _) in cases() {
            for p in &positives {
                for f in scan_text(p, file) {
                    let start: usize = p.char_indices().nth(f.column - 1).map(|(i, _)| i).unwrap();
                    let secret: String = p[start..].chars().take(f.len).collect();
                    assert_eq!(secret.chars().count(), f.len, "{id}");
                    // at most a short public prefix is shown; the body never is
                    let shown = f.masked.split('…').next().unwrap();
                    assert!(shown.chars().count() <= 40, "{id}: {}", f.masked);
                    assert!(
                        secret.starts_with(shown),
                        "{id}: prefix {shown:?} must be a prefix of the secret"
                    );
                    let hidden = &secret[shown.len()..];
                    if hidden.chars().count() >= 4 {
                        assert!(
                            !f.masked.contains(hidden),
                            "{id}: {} leaks {hidden}",
                            f.masked
                        );
                    }
                    assert!(
                        f.masked.ends_with(&format!("({} chars)", f.len)),
                        "{}",
                        f.masked
                    );
                }
            }
        }
    }

    #[test]
    fn masking_prefix_only_for_fixed_public_prefixes() {
        let f = &scan_text(&format!("t = {GH}"), None)[0];
        assert_eq!(f.masked, "ghp_…(40 chars)");
        let f = &scan_text(&format!("x {AWS}"), None)[0];
        assert_eq!(f.masked, "AKIA…(20 chars)");
        let f = &scan_text(&format!("password = \"{PW}\""), None)[0];
        assert_eq!(f.masked, "…(16 chars)");
        let f = &scan_text("postgres://admin:Xk29vLq0pZr8@db/app", None)[0];
        assert_eq!(f.masked, "…(12 chars)");
        let f = &scan_text("password abc", None);
        assert!(f.is_empty());
        let f = &scan_text("password sekrit", Some(".netrc"))[0];
        assert_eq!(f.masked, "…(6 chars)");
    }

    #[test]
    fn false_positive_corpus_produces_nothing() {
        // Spec 8.7 lines first, then lookalikes found in real dotfiles.
        let corpus = [
            "\"password-store\": \"gnome-libsecret\"",
            "credential.helper=osxkeychain",
            "tokenizer = \"cl100k_base\"",
            "init-author-url=https://example.org/me",
            "[credential]",
            "\thelper = store",
            "password_store_dir = ~/.password-store",
            concat!(
                "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQC7vbqajDhA+AKIA",
                "Q3TZ5R7WJ2KX9PLMabcdefghij== me@host"
            ),
            "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
            "integrity \"sha512-Xk29vLq0pZr81mNwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==\"",
            "\"version\": \"1.2.3\"",
            "commit 3f786850e387550fdab836ed7e6dc881de23001b",
            "id=550e8400-e29b-41d4-a716-446655440000",
            "export PATH=\"$HOME/.local/bin:$PATH\"",
            "alias gp='git push'",
            "bind '\"\\C-p\": history-search-backward'",
            "Host *\n  ServerAliveInterval 60",
            "# token: put yours here",
            "set -g status-right '#(whoami)@#H'",
            "export GPG_TTY=$(tty)",
            "read -s password",
            "password_file = /etc/secret/pw",
            "TOKEN_FILE=/run/secrets/token",
            "--token-file /run/secrets/token",
            "pass show email/work",
            "api_key=${API_KEY}",
            "secret_name = \"my-app-secret\"",
            "auth = \"none\"",
            "git config --global user.email me@example.org",
            "<path d=\"M12.5 3.25c-1.5 0-2.75 1.25-2.75 2.75s1.25 2.75 2.75 2.75\"/>",
            "font = JetBrainsMono Nerd Font 11",
            "background #1e1e2e",
        ];
        for line in corpus {
            assert!(
                scan_text(line, None).is_empty(),
                "false positive on {line:?}: {:?}",
                scan_text(line, None)
            );
        }
    }

    #[test]
    fn imap_pass_example_is_found() {
        let found = scan_text("set imap_pass=\"Xk29vLq0pZr81mNw\"", None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule_id, "generic-secret");
        assert_eq!(found[0].column, 16);
    }

    #[test]
    fn h3_non_ascii_input_never_panics_and_columns_are_chars() {
        // The old scanner sliced by byte and panicked on Cyrillic / `İ`.
        let cyr = format!(
            "# комментарий с очень длинным текстом тут и ещё немного ещё больше слов\npassword = \"{PW}\""
        );
        let f = scan_text(&cyr, None);
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].line, f[0].column), (2, 13));
        // lowercasing changes byte lengths (İ -> i̇, Kelvin sign -> k)
        let tricky = format!("İİpassword=é\"x\"\nİİ password = \"{PW}\" K");
        let f = scan_text(&tricky, None);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].line, 2);
        let wide = format!("名前 = \"日本語\" token={PW} 終わり");
        let f = scan_text(&wide, None);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].column, 18);
        assert!(
            scan_text(
                "\u{feff}password=é\u{0301}é\u{0301}é\u{0301}é\u{0301}é\u{0301}",
                None
            )
            .len()
                <= 1
        );
        for s in [
            "",
            "\n\n",
            "\u{0}\u{0}",
            "=",
            ":",
            "\"\"",
            "password=",
            "password=\"",
            "a=\"é",
        ] {
            let _ = scan_text(s, Some(".netrc"));
        }
    }

    #[test]
    fn h4_multiple_findings_on_one_line_and_keyword_repeats() {
        let line = format!("a_password=\"{PW}\" b_token={GH} c_secret=\"{PW}2\"");
        let f = scan_text(&line, None);
        let got: Vec<_> = f.iter().map(|x| x.rule_id).collect();
        assert_eq!(
            got,
            ["generic-secret", "github-token", "generic-secret"],
            "{f:?}"
        );
        assert!(f.windows(2).all(|w| w[0].column < w[1].column));
        // keyword appears first in an innocent key, second is the secret
        assert_eq!(
            ids(&format!("password_store_dir=x password={PW}")),
            ["generic-secret"]
        );
    }

    #[test]
    fn h4_unquoted_assignments_and_trailing_comments() {
        assert_eq!(ids(&format!("API_KEY={PW}")), ["generic-secret"]);
        // a trailing comment after the closing quote is not part of the value
        let f = scan_text(&format!("password = \"{PW}\" # hunter"), None);
        assert_eq!(f[0].len, 16);
        assert_eq!(
            ids("password = \"ab\" # Xk29vLq0pZr81mNw"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn h4_aws_key_inside_base64_blob_is_not_a_finding_but_standalone_is() {
        assert!(
            ids(&format!(
                "data:image/png;base64,iVBORw0KGgoAAAA{AWS}AAAANSUhEUgAA"
            ))
            .is_empty()
        );
        assert_eq!(
            ids(&format!("AWS_ACCESS_KEY_ID={AWS}")),
            ["aws-access-key-id"]
        );
        assert_eq!(
            ids(&format!("{AWS},{AWS}")),
            ["aws-access-key-id", "aws-access-key-id"]
        );
    }

    #[test]
    fn specific_rules_win_over_generic_on_the_same_span() {
        let f = scan_text(&format!("GITHUB_TOKEN={GH}"), None);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule_id, "github-token");
        let f = scan_text(
            concat!(
                "password = \"sk-ant-",
                "api03-aB3dE6gH9jK2mN5pQ8sT1vW4yZ7b\""
            ),
            None,
        );
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule_id, "anthropic-api-key");
        let f = scan_text(&format!("remote = https://me:{GH}@github.com/x"), None);
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn allow_marker_skips_only_that_line() {
        let text = format!("a = \"{PW}\" # doti:allow\npassword = \"{PW}\"\n{GH} doti:allow\n");
        let f = scan_text(&text, None);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].line, 2);
    }

    #[test]
    fn line_numbers_handle_crlf_and_blank_lines() {
        let f = scan_text(&format!("x\r\n\r\npassword={PW}\r\n"), None);
        assert_eq!((f[0].line, f[0].column), (3, 10));
    }

    #[test]
    fn allow_list_matches_path_glob_and_rule() {
        let al = AllowList::new(&[
            AllowEntry {
                path: ".netrc".into(),
                rule: "*".into(),
            },
            AllowEntry {
                path: "docs/**".into(),
                rule: "generic-secret".into(),
            },
        ])
        .unwrap();
        assert!(al.is_allowed(Path::new(".netrc"), "anything"));
        assert!(
            al.is_allowed(Path::new("deep/dir/.netrc"), "anything"),
            "bare names match any depth"
        );
        assert!(al.is_allowed(Path::new("docs/a/b.md"), "generic-secret"));
        assert!(!al.is_allowed(Path::new("docs/a/b.md"), "github-token"));
        assert!(!al.is_allowed(Path::new("src/a.md"), "generic-secret"));
        assert!(
            AllowList::new(&[AllowEntry {
                path: "[".into(),
                rule: "*".into()
            }])
            .is_err()
        );
        assert!(!AllowList::none().is_allowed(Path::new("x"), "y"));
        assert!(is_known_rule("*") && is_known_rule("jwt") && !is_known_rule("zzz"));
    }

    // ---- scan_repo -----------------------------------------------------------

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .output()
            .expect("git is required for these tests");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(dir: &Path, rel: &str, content: &[u8]) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    #[test]
    fn h4_scan_repo_finds_secrets_in_non_ascii_file_names_via_git() {
        // git C-quotes `ä.conf` without -z; the old scanner silently skipped it.
        let t = TempDir::new().unwrap();
        git(t.path(), &["init", "-q"]);
        write(t.path(), "a.conf", format!("k = {AWS}\n").as_bytes());
        write(t.path(), "ä.conf", format!("k = {AWS}\n").as_bytes());
        write(
            t.path(),
            "日本語/設定.toml",
            format!("t = {GH}\n").as_bytes(),
        );
        git(t.path(), &["add", "ä.conf"]);
        let rep = scan_repo(t.path(), &AllowList::none()).unwrap();
        assert!(rep.used_git);
        let paths: Vec<_> = rep
            .findings
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(paths, ["a.conf", "ä.conf", "日本語/設定.toml"]);
        assert_eq!(rep.files_scanned, 3);
    }

    #[test]
    fn h4_scan_repo_scans_the_given_repo_not_the_current_directory() {
        let t = TempDir::new().unwrap();
        git(t.path(), &["init", "-q"]);
        write(t.path(), "deep/er/f", format!("k = {AWS}\n").as_bytes());
        // scanning a subdirectory path still works (and only that subtree)
        let rep = scan_repo(&t.path().join("deep"), &AllowList::none()).unwrap();
        assert_eq!(rep.findings.len(), 1);
        assert_eq!(rep.findings[0].path, Path::new("er/f"));
    }

    #[test]
    fn scan_repo_respects_gitignore_and_includes_untracked() {
        let t = TempDir::new().unwrap();
        git(t.path(), &["init", "-q"]);
        write(t.path(), ".gitignore", b"ignored.conf\n");
        write(t.path(), "ignored.conf", format!("k = {AWS}\n").as_bytes());
        write(
            t.path(),
            "untracked.conf",
            format!("k = {AWS}\n").as_bytes(),
        );
        let rep = scan_repo(t.path(), &AllowList::none()).unwrap();
        assert_eq!(rep.findings.len(), 1);
        assert_eq!(rep.findings[0].path, Path::new("untracked.conf"));
    }

    #[test]
    fn scan_repo_falls_back_to_walking_outside_git_and_skips_dot_git() {
        let t = TempDir::new().unwrap();
        write(t.path(), "f", format!("k = {AWS}\n").as_bytes());
        write(t.path(), ".git/config", format!("k = {AWS}\n").as_bytes());
        let rep = scan_repo(t.path(), &AllowList::none()).unwrap();
        assert!(!rep.used_git);
        assert_eq!(rep.findings.len(), 1);
        assert_eq!(rep.findings[0].path, Path::new("f"));
    }

    #[test]
    fn scan_repo_skips_binary_and_large_files_and_counts_them() {
        let t = TempDir::new().unwrap();
        let mut bin = format!("k = {AWS}\n").into_bytes();
        bin.insert(2, 0);
        write(t.path(), "bin", &bin);
        let mut big = format!("k = {AWS}\n").into_bytes();
        big.resize(usize::try_from(MAX_SCAN_BYTES).unwrap() + 1, b' ');
        write(t.path(), "big", &big);
        write(t.path(), "ok", b"nothing here\n");
        let rep = scan_repo(t.path(), &AllowList::none()).unwrap();
        assert!(rep.findings.is_empty());
        assert_eq!(
            (rep.skipped_binary, rep.skipped_large, rep.files_scanned),
            (1, 1, 1)
        );
    }

    #[test]
    fn scan_repo_has_no_secrets_rs_special_case_and_handles_non_utf8_content() {
        let t = TempDir::new().unwrap();
        let mut latin1 = b"caf\xe9 = ".to_vec();
        latin1.extend_from_slice(AWS.as_bytes());
        write(t.path(), "secrets.rs", format!("k = {AWS}\n").as_bytes());
        write(t.path(), "latin1.txt", &latin1);
        let rep = scan_repo(t.path(), &AllowList::none()).unwrap();
        let paths: Vec<_> = rep
            .findings
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(paths, ["latin1.txt", "secrets.rs"]);
    }

    #[test]
    fn scan_repo_applies_allow_list_to_repo_and_home_relative_paths() {
        let t = TempDir::new().unwrap();
        write(t.path(), "home/.netrc", format!("k = {AWS}\n").as_bytes());
        write(t.path(), "docs/x.md", format!("k = {AWS}\n").as_bytes());
        write(t.path(), "other.txt", format!("k = {AWS}\n").as_bytes());
        let al = AllowList::new(&[
            AllowEntry {
                path: ".netrc".into(),
                rule: "aws-access-key-id".into(),
            },
            AllowEntry {
                path: "docs/*".into(),
                rule: "*".into(),
            },
        ])
        .unwrap();
        let rep = scan_repo(t.path(), &al).unwrap();
        let paths: Vec<_> = rep
            .findings
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(paths, ["other.txt"]);
        let al = AllowList::new(&[AllowEntry {
            path: "home/.netrc".into(),
            rule: "*".into(),
        }])
        .unwrap();
        assert_eq!(scan_repo(t.path(), &al).unwrap().findings.len(), 2);
    }

    #[test]
    fn scan_repo_does_not_follow_symlinks_and_reports_missing_dir() {
        let t = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        write(outside.path(), "leak", format!("k = {AWS}\n").as_bytes());
        std::os::unix::fs::symlink(outside.path().join("leak"), t.path().join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path(), t.path().join("dirlink")).unwrap();
        let rep = scan_repo(t.path(), &AllowList::none()).unwrap();
        assert!(rep.findings.is_empty());
        assert!(scan_repo(&t.path().join("nope"), &AllowList::none()).is_err());
    }

    #[test]
    fn findings_are_sorted_by_path_line_column() {
        let t = TempDir::new().unwrap();
        write(t.path(), "b", format!("{AWS}\n{AWS} {AWS}\n").as_bytes());
        write(t.path(), "a", format!("{AWS}\n").as_bytes());
        let rep = scan_repo(t.path(), &AllowList::none()).unwrap();
        let keys: Vec<_> = rep
            .findings
            .iter()
            .map(|f| {
                (
                    f.path.to_string_lossy().into_owned(),
                    f.finding.line,
                    f.finding.column,
                )
            })
            .collect();
        assert_eq!(
            keys,
            [
                ("a".into(), 1, 1),
                ("b".into(), 1, 1),
                ("b".into(), 2, 1),
                ("b".into(), 2, 22)
            ]
        );
    }
}
