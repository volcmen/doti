use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

pub struct Config {
    pub repo_path: PathBuf,
}

impl Config {
    /// Config file path: `$XDG_CONFIG_HOME/doti/config.toml` or `~/.config/doti/config.toml`.
    pub fn path() -> PathBuf {
        let config_dir = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                let home = std::env::var("HOME").unwrap_or_default();
                PathBuf::from(home).join(".config")
            });
        config_dir.join("doti").join("config.toml")
    }

    /// Load config from disk. Returns `None` if the file doesn't exist.
    pub fn load() -> Result<Option<Self>> {
        let path = Self::path();
        if !path.exists() {
            return Ok(None);
        }

        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read config: {}", path.display()))?;

        let table: toml::Table = content
            .parse()
            .with_context(|| format!("Invalid TOML in {}", path.display()))?;

        let raw_path = table
            .get("repo")
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("path"))
            .and_then(|v| v.as_str());

        let Some(raw) = raw_path else {
            bail!(
                "Config at {} is missing [repo] path",
                path.display()
            );
        };

        let repo_path = expand_tilde(raw);

        if !repo_path.is_dir() {
            bail!(
                "Repo path from config does not exist: {}",
                repo_path.display()
            );
        }

        Ok(Some(Config { repo_path }))
    }

    /// Write config pointing to the given repo path.
    pub fn save(repo_path: &Path) -> Result<()> {
        let config_path = Self::path();
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let display_path = collapse_tilde(repo_path);

        let content = format!(
            "\
[repo]
path = \"{display_path}\"
"
        );

        fs::write(&config_path, content)
            .with_context(|| format!("Failed to write config: {}", config_path.display()))?;

        Ok(())
    }
}

/// Expand `~/` to `$HOME/`.
fn expand_tilde(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        PathBuf::from(home).join(rest)
    } else {
        PathBuf::from(s)
    }
}

/// Replace `$HOME/` prefix with `~/` for cleaner display.
fn collapse_tilde(path: &Path) -> String {
    if let Ok(home) = std::env::var("HOME") {
        if let Ok(rest) = path.strip_prefix(&home) {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── expand_tilde ────────────────────────────────────────────────

    #[test]
    fn expand_tilde_with_home_prefix() {
        let result = expand_tilde("~/Documents/repo");
        let home = std::env::var("HOME").unwrap();
        assert_eq!(result, PathBuf::from(home).join("Documents/repo"));
    }

    #[test]
    fn expand_tilde_without_prefix() {
        let result = expand_tilde("/absolute/path");
        assert_eq!(result, PathBuf::from("/absolute/path"));
    }

    #[test]
    fn expand_tilde_bare_tilde_slash() {
        let result = expand_tilde("~/");
        let home = std::env::var("HOME").unwrap();
        assert_eq!(result, PathBuf::from(home).join(""));
    }

    #[test]
    fn expand_tilde_no_slash_after_tilde() {
        // "~foo" is NOT expanded — only "~/" is
        let result = expand_tilde("~foo");
        assert_eq!(result, PathBuf::from("~foo"));
    }

    // ── collapse_tilde ──────────────────────────────────────────────

    #[test]
    fn collapse_tilde_home_path() {
        let home = std::env::var("HOME").unwrap();
        let path = PathBuf::from(&home).join("Documents/repo");
        let result = collapse_tilde(&path);
        assert_eq!(result, "~/Documents/repo");
    }

    #[test]
    fn collapse_tilde_non_home_path() {
        let result = collapse_tilde(Path::new("/opt/something"));
        assert_eq!(result, "/opt/something");
    }

    #[test]
    fn collapse_tilde_exact_home() {
        let home = std::env::var("HOME").unwrap();
        let result = collapse_tilde(Path::new(&home));
        assert_eq!(result, "~/");
    }

    // ── Config::path ────────────────────────────────────────────────

    #[test]
    fn config_path_ends_with_expected() {
        let path = Config::path();
        assert!(path.ends_with("doti/config.toml"));
    }

    // ── Config::save + load roundtrip ───────────────────────────────

    #[test]
    fn save_creates_config_file() {
        let dir = std::env::temp_dir().join(format!("doti_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // We can't easily test save/load without controlling XDG_CONFIG_HOME
        // which would affect other tests running in parallel. Instead, test
        // the file content format directly.
        let display = collapse_tilde(&dir);
        let content = format!("[repo]\npath = \"{display}\"\n");
        let parsed: toml::Table = content.parse().unwrap();
        let path = parsed.get("repo").unwrap().as_table().unwrap()
            .get("path").unwrap().as_str().unwrap();
        assert_eq!(expand_tilde(path), dir);

        let _ = fs::remove_dir_all(&dir);
    }
}
