//! The rule table. Rules are addressed by `id`, never by position.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

pub const GENERIC_ID: &str = "generic-secret";
pub const NETRC_ID: &str = "netrc-password";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleKind {
    /// Plain regex; the `secret` capture (or whole match) is the secret.
    Pattern,
    /// `key = value` assignment heuristics (see `scan::generic_matches`).
    Generic,
}

/// Word-boundary rules checked in code (the `regex` crate has no look-around,
/// and a consumed boundary char would hide an adjacent second match).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bounds {
    None,
    /// Not preceded by an alphanumeric or `_`.
    LeadIdent,
    /// Not preceded by an alphanumeric, `_` or `-`.
    LeadIdentDash,
    /// Not adjacent to base64 alphabet characters (`A-Za-z0-9+/`).
    Base64,
    /// Neither preceded nor followed by an alphanumeric, `_` or `-`.
    IdentDash,
}

impl Bounds {
    fn ident(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    fn ident_dash(c: char) -> bool {
        Bounds::ident(c) || c == '-'
    }

    fn base64(c: char) -> bool {
        c.is_ascii_alphanumeric() || c == '+' || c == '/'
    }

    /// `before` / `after` are the chars adjacent to the match, if any.
    pub fn accepts(self, before: Option<char>, after: Option<char>) -> bool {
        let bad = |f: fn(char) -> bool, c: Option<char>| c.is_some_and(f);
        match self {
            Bounds::None => true,
            Bounds::LeadIdent => !bad(Bounds::ident, before),
            Bounds::LeadIdentDash => !bad(Bounds::ident_dash, before),
            Bounds::Base64 => !bad(Bounds::base64, before) && !bad(Bounds::base64, after),
            Bounds::IdentDash => {
                !bad(Bounds::ident_dash, before) && !bad(Bounds::ident_dash, after)
            }
        }
    }
}

#[derive(Debug)]
pub struct Rule {
    pub id: &'static str,
    pub description: &'static str,
    pub kind: RuleKind,
    pub regex: Regex,
    /// Lowercase substrings; at least one must occur in the (lowercased) line
    /// before the regex runs. Empty means no pre-filter.
    pub keywords: &'static [&'static str],
    /// Boundary checks around the `secret` capture.
    pub bounds: Bounds,
    /// Minimum Shannon entropy of the secret, if any.
    pub min_entropy: Option<f32>,
    /// Only apply to files with one of these names.
    pub file_names: Option<&'static [&'static str]>,
    /// Extra check on the secret text; `false` discards the match.
    pub validate: Option<fn(&str) -> bool>,
}

/// Shannon entropy in bits per char.
pub fn shannon_entropy(s: &str) -> f32 {
    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut n = 0usize;
    for c in s.chars() {
        *counts.entry(c).or_default() += 1;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }
    let n = n as f32;
    counts
        .values()
        .map(|&c| {
            let p = c as f32 / n;
            -p * p.log2()
        })
        .sum()
}

/// Obvious non-secrets: templates, shell expansions, filler.
pub fn is_placeholder(value: &str) -> bool {
    let v = value.trim();
    let lower = v.to_lowercase();
    v.is_empty()
        || v.starts_with('$')
        || v.starts_with("{{")
        || v.contains("{{")
        || v.starts_with("%(")
        || (v.starts_with('<') && v.ends_with('>'))
        || lower.contains("changeme")
        || lower.contains("change_me")
        || lower.contains("change-me")
        || lower.contains("example")
        || lower.starts_with("your_")
        || lower.starts_with("your-")
        || lower.starts_with("xxxx")
        || (v.chars().count() >= 4
            && v.chars()
                .all(|c| matches!(c, 'x' | 'X' | '*' | '.' | '#' | '-' | '_')))
        || matches!(
            lower.as_str(),
            "null" | "none" | "nil" | "true" | "false" | "undefined"
        )
}

fn not_example_suffix(s: &str) -> bool {
    !s.ends_with("EXAMPLE")
}

fn not_placeholder(s: &str) -> bool {
    !is_placeholder(s)
}

fn url_password_ok(s: &str) -> bool {
    s.chars().count() >= 4
        && !is_placeholder(s)
        && !matches!(
            s.to_lowercase().as_str(),
            "password" | "pass" | "secret" | "token" | "passwd" | "pwd"
        )
}

#[allow(clippy::too_many_arguments)]
fn pat(
    id: &'static str,
    description: &'static str,
    regex: String,
    keywords: &'static [&'static str],
    bounds: Bounds,
    min_entropy: Option<f32>,
    file_names: Option<&'static [&'static str]>,
    validate: Option<fn(&str) -> bool>,
) -> Rule {
    Rule {
        id,
        description,
        kind: RuleKind::Pattern,
        // The patterns are constants exercised by the unit tests below.
        regex: Regex::new(&regex).unwrap_or_else(|e| panic!("bad regex for rule {id}: {e}")),
        keywords,
        bounds,
        min_entropy,
        file_names,
        validate,
    }
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        pat(
            "private-key",
            "PEM private key header",
            r"(?P<secret>(?P<prefix>-----BEGIN )(?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----)".into(),
            &["private key"],
            Bounds::None,
            None,
            None,
            None,
        ),
        pat(
            "aws-access-key-id",
            "AWS access key id",
            r"(?P<secret>(?P<prefix>A(?:KIA|SIA))[A-Z0-9]{16})".into(),
            &["akia", "asia"],
            Bounds::Base64,
            None,
            None,
            Some(not_example_suffix),
        ),
        pat(
            "github-token",
            "GitHub token",
            r"(?P<secret>(?P<prefix>gh[pousr]_)[A-Za-z0-9]{36,255})".into(),
            &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"],
            Bounds::LeadIdent,
            None,
            None,
            None,
        ),
        pat(
            "github-fine-grained-token",
            "GitHub fine-grained personal access token",
            r"(?P<secret>(?P<prefix>github_pat_)[A-Za-z0-9_]{36,})".into(),
            &["github_pat_"],
            Bounds::LeadIdent,
            None,
            None,
            None,
        ),
        pat(
            "gitlab-token",
            "GitLab personal access token",
            r"(?P<secret>(?P<prefix>glpat-)[A-Za-z0-9_\-]{20,})".into(),
            &["glpat-"],
            Bounds::LeadIdentDash,
            None,
            None,
            None,
        ),
        pat(
            "slack-token",
            "Slack bot, user or app token",
            r"(?P<secret>(?P<prefix>xox[abposr]-|xapp-)[A-Za-z0-9\-]{20,})".into(),
            &["xox", "xapp-"],
            Bounds::LeadIdentDash,
            None,
            None,
            None,
        ),
        pat(
            "slack-webhook",
            "Slack incoming webhook URL",
            r"(?P<secret>(?P<prefix>https://hooks\.slack\.com/services/)T[A-Z0-9]{6,}/B[A-Z0-9]{6,}/[A-Za-z0-9]{16,})".into(),
            &["hooks.slack.com"],
            Bounds::None,
            None,
            None,
            None,
        ),
        pat(
            "stripe-key",
            "Stripe secret or restricted key",
            r"(?P<secret>(?P<prefix>[sr]k_(?:live|test)_)[A-Za-z0-9]{16,})".into(),
            &["sk_", "rk_"],
            Bounds::LeadIdent,
            None,
            None,
            None,
        ),
        pat(
            "openai-api-key",
            "OpenAI project, service-account or admin key",
            r"(?P<secret>(?P<prefix>sk-(?:proj|svcacct|admin)-)[A-Za-z0-9_\-]{20,})".into(),
            &["sk-proj-", "sk-svcacct-", "sk-admin-"],
            Bounds::LeadIdentDash,
            None,
            None,
            None,
        ),
        pat(
            "openai-legacy-key",
            "OpenAI legacy API key",
            r"(?P<secret>(?P<prefix>sk-)[A-Za-z0-9]{48})".into(),
            &["sk-"],
            Bounds::IdentDash,
            Some(3.0),
            None,
            None,
        ),
        pat(
            "anthropic-api-key",
            "Anthropic API key",
            r"(?P<secret>(?P<prefix>sk-ant-)[A-Za-z0-9_\-]{20,})".into(),
            &["sk-ant-"],
            Bounds::LeadIdentDash,
            None,
            None,
            None,
        ),
        pat(
            "google-api-key",
            "Google API key",
            r"(?P<secret>(?P<prefix>AIza)[0-9A-Za-z_\-]{35})".into(),
            &["aiza"],
            Bounds::IdentDash,
            None,
            None,
            None,
        ),
        pat(
            "npm-token",
            "npm access token",
            r"(?P<secret>(?P<prefix>npm_)[A-Za-z0-9]{36})".into(),
            &["npm_"],
            Bounds::LeadIdent,
            None,
            None,
            None,
        ),
        pat(
            "pypi-token",
            "PyPI upload token",
            r"(?P<secret>(?P<prefix>pypi-AgEIcHlwaS5vcmc)[A-Za-z0-9_\-]{50,})".into(),
            &["pypi-"],
            Bounds::None,
            None,
            None,
            None,
        ),
        pat(
            "jwt",
            "JSON Web Token",
            r"(?P<secret>eyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,})".into(),
            &["eyj"],
            Bounds::LeadIdentDash,
            None,
            None,
            None,
        ),
        pat(
            "age-secret-key",
            "age secret key",
            r"(?P<secret>(?P<prefix>AGE-SECRET-KEY-1)[QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7L]{58})".into(),
            &["age-secret-key-1"],
            Bounds::None,
            None,
            None,
            None,
        ),
        pat(
            NETRC_ID,
            ".netrc / .authinfo password",
            r#"(?:^|\s)password\s+"?(?P<secret>[^\s"]+)"#.into(),
            &["password"],
            Bounds::None,
            None,
            Some(&[".netrc", "_netrc", ".authinfo"]),
            Some(not_placeholder),
        ),
        pat(
            "url-credentials",
            "credentials embedded in a URL",
            r#"[A-Za-z][A-Za-z0-9+.\-]*://[^\s:/@'"<>]*:(?P<secret>[^\s@/'"<>]+)@[^\s/'"<>]+"#.into(),
            &["://"],
            Bounds::None,
            None,
            None,
            Some(url_password_ok),
        ),
        // Must stay last: its findings yield to every specific rule.
        Rule {
            id: GENERIC_ID,
            description: "hard-coded password, token or key assignment",
            kind: RuleKind::Generic,
            regex: Regex::new(
                r#"(?P<key>"[^"\s=:]+"|'[^'\s=:]+'|[A-Za-z0-9_.\-]+)\s*(?P<sep>[=:])\s*(?:"(?P<dq>[^"]*)"|'(?P<sq>[^']*)'|(?P<raw>[^\s"']+))"#,
            )
            .unwrap_or_else(|e| panic!("bad generic regex: {e}")),
            keywords: &[
                "pass",
                "secret",
                "token",
                "api_key",
                "api-key",
                "apikey",
                "access_key",
                "access-key",
                "accesskey",
                "private_key",
                "private-key",
                "privatekey",
                "credential",
            ],
            bounds: Bounds::None,
            min_entropy: Some(3.0),
            file_names: None,
            validate: None,
        },
    ]
});

/// The compiled rule table (built once).
pub fn rules() -> &'static [Rule] {
    &RULES
}

pub fn rule(id: &str) -> Option<&'static Rule> {
    rules().iter().find(|r| r.id == id)
}

/// Key-name test of the generic rule, applied to the key token only.
pub(crate) static KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:^|[_.\-\s"'])(pass|passwd|password|secret|token|api[_-]?key|auth[_-]?token|access[_-]?key|client[_-]?secret|private[_-]?key|credentials?)(?:["'_.\-\s]|$)"#,
    )
    .unwrap_or_else(|e| panic!("bad key regex: {e}"))
});

/// Trailing key words that mean "this names a thing, not a secret".
pub(crate) const BENIGN_KEY_SUFFIXES: &[&str] = &[
    "store", "helper", "file", "path", "dir", "url", "uri", "endpoint", "cmd", "command", "prompt",
    "manager", "type", "mode", "length", "policy", "field", "format", "name", "label", "provider",
    "program", "backend", "script", "source", "env", "var", "expiry", "expires", "ttl", "timeout",
    "count", "regex", "pattern",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_rules_compile_and_have_unique_ids() {
        let mut ids: Vec<_> = rules().iter().map(|r| r.id).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n);
        assert_eq!(
            rules().last().map(|r| r.id),
            Some(GENERIC_ID),
            "generic stays last"
        );
        for r in rules() {
            assert!(
                r.keywords.iter().all(|k| *k == k.to_lowercase()),
                "{}",
                r.id
            );
            if r.kind == RuleKind::Pattern {
                assert!(
                    r.regex.capture_names().flatten().any(|n| n == "secret"),
                    "{}",
                    r.id
                );
            }
        }
    }

    #[test]
    fn lookup_by_id() {
        assert!(rule("github-token").is_some());
        assert!(rule("nope").is_none());
    }

    #[test]
    fn entropy_values() {
        assert_eq!(shannon_entropy(""), 0.0);
        assert_eq!(shannon_entropy("aaaa"), 0.0);
        assert!((shannon_entropy("abcd") - 2.0).abs() < 1e-6);
        assert!(shannon_entropy("Xk29vLq0pZr81mNw") > 3.9);
        // multi-byte chars count as one symbol each
        assert!((shannon_entropy("éèéè") - 1.0).abs() < 1e-6);
    }

    #[test]
    fn placeholders() {
        for p in [
            "${PASSWORD}",
            "$(pass show x)",
            "$PASSWORD",
            "{{ vault.pw }}",
            "<your-token>",
            "changeme",
            "CHANGE_ME",
            "my-example-token",
            "your_token_here",
            "xxxxxxxx",
            "XXXXXXXXXXXX",
            "********",
            "null",
            "None",
            "TRUE",
            "false",
            "",
            "%(password)s",
        ] {
            assert!(is_placeholder(p), "{p}");
        }
        for real in ["Xk29vLq0pZr81mNw", "hunter2hunter2", "s3cr3t-value"] {
            assert!(!is_placeholder(real), "{real}");
        }
    }
}
