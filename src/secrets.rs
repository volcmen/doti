use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};

struct Rule {
    name: &'static str,
    check: fn(&str) -> bool,
}

/// Scan all tracked (non-gitignored) files in the repo for secrets.
pub fn scan_repo() -> Result<()> {
    // Use git ls-files to respect .gitignore
    let output = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .output()?;

    if !output.status.success() {
        bail!("git ls-files failed — are you in a git repo?");
    }

    let file_list = String::from_utf8_lossy(&output.stdout);
    let rules = rules();
    let mut findings: Vec<(String, usize, &str, String)> = Vec::new();

    for file_path in file_list.lines() {
        if file_path.is_empty() {
            continue;
        }
        // Skip the scanner itself and binary-looking files
        if file_path.ends_with("secrets.rs") {
            continue;
        }

        let path = Path::new(file_path);
        let Ok(bytes) = fs::read(path) else {
            continue;
        };

        // Skip binary files
        let check = bytes.len().min(8192);
        if bytes[..check].contains(&0) {
            continue;
        }

        let content = String::from_utf8_lossy(&bytes);

        for (line_num, line) in content.lines().enumerate() {
            for rule in &rules {
                if (rule.check)(line) {
                    findings.push((
                        file_path.to_string(),
                        line_num + 1,
                        rule.name,
                        redact(line),
                    ));
                    break;
                }
            }
        }
    }

    if findings.is_empty() {
        println!("✓ No secrets found");
        return Ok(());
    }

    eprintln!("❌ Found {} potential secret(s):\n", findings.len());
    for (file, line, name, preview) in &findings {
        eprintln!("  {file}:{line}");
        eprintln!("    {name}: {preview}");
        eprintln!();
    }
    std::process::exit(1);
}

fn redact(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.len() > 60 {
        format!("{}...{}", &trimmed[..30], &trimmed[trimmed.len() - 10..])
    } else {
        trimmed.to_string()
    }
}

fn rules() -> Vec<Rule> {
    vec![
        Rule {
            name: "Private Key",
            check: |s| s.contains("-----BEGIN") && s.to_uppercase().contains("PRIVATE KEY"),
        },
        Rule {
            name: "AWS Access Key ID",
            check: |s| find_token(s, "AKIA", 16, |c| c.is_ascii_alphanumeric()),
        },
        Rule {
            name: "GitHub Token",
            check: |s| {
                ["ghp_", "gho_", "ghs_", "ghu_", "ghr_"]
                    .iter()
                    .any(|p| find_token(s, p, 36, |c| c.is_ascii_alphanumeric() || c == '_'))
            },
        },
        Rule {
            name: "GitLab Token",
            check: |s| find_token(s, "glpat-", 20, |c| c.is_ascii_alphanumeric() || c == '-'),
        },
        Rule {
            name: "OpenAI API Key",
            check: |s| find_token(s, "sk-", 20, |c| c.is_ascii_alphanumeric()),
        },
        Rule {
            name: "Slack Token",
            check: |s| {
                ["xoxb-", "xoxp-", "xoxo-", "xoxs-", "xoxa-"]
                    .iter()
                    .any(|p| s.contains(p))
            },
        },
        Rule {
            name: "Anthropic API Key",
            check: |s| find_token(s, "sk-ant-", 20, |c| c.is_ascii_alphanumeric() || c == '-'),
        },
        Rule {
            name: "Generic Secret/Password",
            check: check_generic_secret,
        },
    ]
}

fn find_token(s: &str, prefix: &str, min_len: usize, valid: fn(char) -> bool) -> bool {
    let mut search = s;
    while let Some(pos) = search.find(prefix) {
        let after = &search[pos + prefix.len()..];
        let token_len = after.chars().take_while(|c| valid(*c)).count();
        if token_len >= min_len {
            return true;
        }
        search = &search[pos + prefix.len()..];
    }
    false
}

// Made pub(crate) for testing
pub(crate) fn check_generic_secret(s: &str) -> bool {
    let lower = s.to_lowercase();
    const KEYWORDS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "api_key",
        "apikey",
        "auth_token",
        "access_token",
        "private_key",
        "client_secret",
    ];

    for kw in KEYWORDS {
        let Some(pos) = lower.find(kw) else {
            continue;
        };
        let rest = &s[pos + kw.len()..];
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '_');

        if !rest.starts_with('=') && !rest.starts_with(':') {
            continue;
        }

        let value_part = rest[1..].trim();
        // Must have a quoted or clearly assigned value
        if !value_part.starts_with('"') && !value_part.starts_with('\'') {
            continue;
        }
        let value = value_part.trim_matches(|c| c == '"' || c == '\'' || c == ' ');

        if value.len() < 8
            || value.starts_with("${")
            || value.starts_with("$(")
            || value.starts_with("env.")
            || value.starts_with("process.env")
        {
            continue;
        }

        const PLACEHOLDERS: &[&str] = &[
            "changeme",
            "password",
            "xxxxxxxx",
            "your_",
            "<your",
            "example",
            "replace_me",
            "todo",
            "fixme",
            "none",
            "null",
            "false",
            "true",
        ];
        let lower_val = value.to_lowercase();
        if PLACEHOLDERS.iter().any(|p| lower_val.starts_with(p)) {
            continue;
        }

        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── find_token ──────────────────────────────────────────────────

    #[test]
    fn find_token_matches_valid_prefix() {
        assert!(find_token("key=AKIA1234567890ABCDEF", "AKIA", 16, |c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn find_token_rejects_short_suffix() {
        assert!(!find_token("key=AKIAshort", "AKIA", 16, |c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn find_token_no_match_without_prefix() {
        assert!(!find_token("no token here", "AKIA", 16, |c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn find_token_matches_second_occurrence() {
        // First AKIA is too short, second is valid
        let line = "bad=AKIAabc good=AKIA1234567890ABCDEF";
        assert!(find_token(line, "AKIA", 16, |c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn find_token_respects_char_validator() {
        // Token has dashes but validator only allows alphanumeric
        assert!(!find_token("key=AKIA1234-5678-90AB-CDEF", "AKIA", 16, |c| c.is_ascii_alphanumeric()));
    }

    // ── redact ──────────────────────────────────────────────────────

    #[test]
    fn redact_short_line_unchanged() {
        assert_eq!(redact("  short line  "), "short line");
    }

    #[test]
    fn redact_long_line_truncated() {
        let long = "a".repeat(80);
        let result = redact(&long);
        assert!(result.contains("..."));
        assert!(result.len() < 80);
    }

    #[test]
    fn redact_exactly_60_chars() {
        let line = "a".repeat(60);
        let result = redact(&line);
        assert_eq!(result, line); // 60 chars is not > 60
    }

    #[test]
    fn redact_61_chars_truncated() {
        let line = "a".repeat(61);
        let result = redact(&line);
        assert!(result.contains("..."));
    }

    // ── Rule: Private Key ───────────────────────────────────────────

    #[test]
    fn detects_rsa_private_key() {
        let rules = rules();
        let r = &rules[0]; // Private Key
        assert!((r.check)("-----BEGIN RSA PRIVATE KEY-----"));
    }

    #[test]
    fn detects_ec_private_key() {
        let rules = rules();
        let r = &rules[0];
        assert!((r.check)("-----BEGIN EC PRIVATE KEY-----"));
    }

    #[test]
    fn ignores_public_key() {
        let rules = rules();
        let r = &rules[0];
        assert!(!(r.check)("-----BEGIN PUBLIC KEY-----"));
    }

    // ── Rule: AWS Access Key ID ─────────────────────────────────────

    #[test]
    fn detects_aws_key() {
        let rules = rules();
        let r = &rules[1];
        assert!((r.check)("aws_key = AKIA1234567890ABCDEF"));
    }

    #[test]
    fn ignores_short_aws_prefix() {
        let rules = rules();
        let r = &rules[1];
        assert!(!(r.check)("AKIA12345")); // too short after prefix
    }

    // ── Rule: GitHub Token ──────────────────────────────────────────

    #[test]
    fn detects_github_pat() {
        let rules = rules();
        let r = &rules[2];
        assert!((r.check)("token = ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmn"));
    }

    #[test]
    fn detects_github_oauth() {
        let rules = rules();
        let r = &rules[2];
        assert!((r.check)("gho_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmn"));
    }

    #[test]
    fn ignores_short_github_token() {
        let rules = rules();
        let r = &rules[2];
        assert!(!(r.check)("ghp_short"));
    }

    // ── Rule: GitLab Token ──────────────────────────────────────────

    #[test]
    fn detects_gitlab_token() {
        let rules = rules();
        let r = &rules[3];
        assert!((r.check)("glpat-abcdefghijklmnopqrstuvwx"));
    }

    #[test]
    fn ignores_short_gitlab_token() {
        let rules = rules();
        let r = &rules[3];
        assert!(!(r.check)("glpat-short"));
    }

    // ── Rule: OpenAI API Key ────────────────────────────────────────

    #[test]
    fn detects_openai_key() {
        let rules = rules();
        let r = &rules[4];
        assert!((r.check)("sk-abcdefghijklmnopqrstuvwx"));
    }

    // ── Rule: Slack Token ───────────────────────────────────────────

    #[test]
    fn detects_slack_bot_token() {
        let rules = rules();
        let r = &rules[5];
        assert!((r.check)("SLACK_TOKEN=xoxb-something"));
    }

    #[test]
    fn detects_slack_user_token() {
        let rules = rules();
        let r = &rules[5];
        assert!((r.check)("xoxp-user-token"));
    }

    // ── Rule: Anthropic API Key ─────────────────────────────────────

    #[test]
    fn detects_anthropic_key() {
        let rules = rules();
        let r = &rules[6];
        assert!((r.check)("sk-ant-abcdefghijklmnopqrstuvwx"));
    }

    // ── Rule: Generic Secret ────────────────────────────────────────

    #[test]
    fn detects_generic_password_quoted() {
        assert!(check_generic_secret(r#"password = "supersecretvalue123""#));
    }

    #[test]
    fn detects_generic_secret_colon() {
        assert!(check_generic_secret(r#"secret: "my_real_secret_value""#));
    }

    #[test]
    fn detects_api_key_single_quotes() {
        assert!(check_generic_secret("api_key = 'arealsecretkey12'"));
    }

    #[test]
    fn ignores_env_var_reference() {
        assert!(!check_generic_secret(r#"password = "${DB_PASSWORD}""#));
    }

    #[test]
    fn ignores_process_env() {
        assert!(!check_generic_secret(r#"secret = "process.env.SECRET""#));
    }

    #[test]
    fn ignores_placeholder_values() {
        assert!(!check_generic_secret(r#"password = "changeme_please""#));
        assert!(!check_generic_secret(r#"secret = "your_secret_here""#));
        assert!(!check_generic_secret(r#"api_key = "<your-api-key>""#));
        assert!(!check_generic_secret(r#"password = "xxxxxxxxxxxxxxx""#));
    }

    #[test]
    fn ignores_short_values() {
        assert!(!check_generic_secret(r#"password = "short""#));
    }

    #[test]
    fn ignores_unquoted_values() {
        assert!(!check_generic_secret("password = barevalue123456"));
    }

    #[test]
    fn ignores_no_assignment() {
        assert!(!check_generic_secret("enter your password below"));
    }

    #[test]
    fn detects_with_extra_whitespace() {
        assert!(check_generic_secret(r#"  password  =  "arealsecretvalue" "#));
    }

    #[test]
    fn detects_client_secret() {
        assert!(check_generic_secret(r#"client_secret = "abcdefghijklmnop""#));
    }

    #[test]
    fn ignores_example_placeholder() {
        assert!(!check_generic_secret(r#"password = "example_password_here""#));
    }

    #[test]
    fn ignores_env_function_call() {
        assert!(!check_generic_secret(r#"secret = "env.SECRET_KEY""#));
    }

    #[test]
    fn ignores_shell_substitution() {
        assert!(!check_generic_secret(r#"password = "$(vault read secret)""#));
    }
}
