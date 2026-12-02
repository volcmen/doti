//! `config.toml`: the user's persistent settings.
//!
//! All sections are optional. Unknown keys are rejected (the serde error names
//! the key). The repo path accepts `~` / `~/…` and is collapsed back on save.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use globset::Glob;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_ADD_FILES: usize = 2000;
pub const DEFAULT_MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
pub const DEFAULT_BACKUP_KEEP: usize = 20;

/// One `[secrets] allow` entry: suppress `rule` (or every rule when `*`) for
/// files whose path matches the glob `path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowEntry {
    pub path: String,
    #[serde(default = "star")]
    pub rule: String,
}

fn star() -> String {
    "*".to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UntrackedConfig {
    pub ignore: Vec<String>,
    pub max_add_files: usize,
    pub max_file_bytes: u64,
}

impl Default for UntrackedConfig {
    fn default() -> Self {
        UntrackedConfig {
            ignore: Vec::new(),
            max_add_files: DEFAULT_MAX_ADD_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupConfig {
    pub keep: usize,
}

impl Default for BackupConfig {
    fn default() -> Self {
        BackupConfig {
            keep: DEFAULT_BACKUP_KEEP,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretsConfig {
    pub allow: Vec<AllowEntry>,
}

/// Parsed configuration. `repo_path` is already tilde-expanded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub repo_path: Option<PathBuf>,
    pub untracked: UntrackedConfig,
    pub backup: BackupConfig,
    pub secrets: SecretsConfig,
}

// ---- on-disk representation ------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawConfig {
    repo: RawRepo,
    untracked: RawUntracked,
    backup: RawBackup,
    secrets: RawSecrets,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawRepo {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawUntracked {
    ignore: Vec<String>,
    max_add_files: usize,
    max_file_bytes: u64,
}

impl Default for RawUntracked {
    fn default() -> Self {
        RawUntracked {
            ignore: Vec::new(),
            max_add_files: DEFAULT_MAX_ADD_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawBackup {
    keep: usize,
}

impl Default for RawBackup {
    fn default() -> Self {
        RawBackup {
            keep: DEFAULT_BACKUP_KEEP,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawSecrets {
    allow: Vec<AllowEntry>,
}

impl Config {
    /// Parse config text. `home` is used to expand `~`.
    pub fn parse(text: &str, home: &Path) -> Result<Config> {
        let raw: RawConfig = toml::from_str(text).map_err(|e| anyhow!("{e}"))?;
        let repo_path = match raw.repo.path {
            None => None,
            Some(s) => Some(expand_tilde(&s, home)?),
        };
        let cfg = Config {
            repo_path,
            untracked: UntrackedConfig {
                ignore: raw.untracked.ignore,
                max_add_files: raw.untracked.max_add_files,
                max_file_bytes: raw.untracked.max_file_bytes,
            },
            backup: BackupConfig {
                keep: raw.backup.keep,
            },
            secrets: SecretsConfig {
                allow: raw.secrets.allow,
            },
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Load from `path`. A missing file yields the default configuration.
    pub fn load(path: &Path, home: &Path) -> Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text, home)
                .with_context(|| format!("invalid config {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read config {}", path.display())),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.backup.keep == 0 {
            bail!("backup.keep must be at least 1");
        }
        if self.untracked.max_add_files == 0 {
            bail!("untracked.max_add_files must be at least 1");
        }
        for pat in &self.untracked.ignore {
            Glob::new(pat).map_err(|e| anyhow!("untracked.ignore: invalid glob {pat:?}: {e}"))?;
        }
        for a in &self.secrets.allow {
            Glob::new(&a.path)
                .map_err(|e| anyhow!("secrets.allow: invalid glob {:?}: {e}", a.path))?;
        }
        Ok(())
    }

    /// Serialise with the repo path collapsed to `~/…` when it lies under `home`.
    pub fn to_toml(&self, home: &Path) -> Result<String> {
        let path = match &self.repo_path {
            None => None,
            Some(p) => Some(collapse_tilde(p, home)?),
        };
        let raw = RawConfig {
            repo: RawRepo { path },
            untracked: RawUntracked {
                ignore: self.untracked.ignore.clone(),
                max_add_files: self.untracked.max_add_files,
                max_file_bytes: self.untracked.max_file_bytes,
            },
            backup: RawBackup {
                keep: self.backup.keep,
            },
            secrets: RawSecrets {
                allow: self.secrets.allow.clone(),
            },
        };
        Ok(toml::to_string_pretty(&raw)?)
    }

    /// Write atomically (temp file + rename), creating parent directories.
    pub fn save(&self, path: &Path, home: &Path) -> Result<()> {
        let text = self.to_toml(home)?;
        crate::fsops::replace::write_atomic(path, text.as_bytes(), 0o600)
            .with_context(|| format!("cannot write config {}", path.display()))
    }
}

/// `~` and `~/…` expand against `home`; anything else must be absolute.
pub fn expand_tilde(s: &str, home: &Path) -> Result<PathBuf> {
    if s == "~" {
        return Ok(home.to_path_buf());
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return Ok(home.join(rest));
    }
    let p = PathBuf::from(s);
    if !p.is_absolute() {
        bail!("repo.path {s:?} must be absolute or start with `~/`");
    }
    Ok(p)
}

/// Inverse of [`expand_tilde`]. Errors for non-UTF-8 paths (not representable).
pub fn collapse_tilde(path: &Path, home: &Path) -> Result<String> {
    let as_str = |p: &Path| {
        p.to_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("path {} is not valid UTF-8", p.display()))
    };
    if path == home {
        return Ok("~".to_string());
    }
    if let Ok(rest) = path.strip_prefix(home) {
        return Ok(format!("~/{}", as_str(rest)?));
    }
    as_str(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn home() -> PathBuf {
        PathBuf::from("/home/tester")
    }

    #[test]
    fn defaults_when_empty() {
        let c = Config::parse("", &home()).unwrap();
        assert_eq!(c, Config::default());
        assert_eq!(c.untracked.max_add_files, 2000);
        assert_eq!(c.untracked.max_file_bytes, 5_242_880);
        assert_eq!(c.backup.keep, 20);
    }

    #[test]
    fn tilde_expands_and_collapses() {
        let c = Config::parse("[repo]\npath = \"~/dotfiles\"\n", &home()).unwrap();
        assert_eq!(
            c.repo_path.as_deref(),
            Some(Path::new("/home/tester/dotfiles"))
        );
        let text = c.to_toml(&home()).unwrap();
        assert!(text.contains("path = \"~/dotfiles\""), "{text}");
        let bare = Config::parse("[repo]\npath = \"~\"\n", &home()).unwrap();
        assert_eq!(bare.repo_path.unwrap(), home());
    }

    #[test]
    fn relative_repo_path_rejected() {
        // H7: `path = "."` must never be accepted.
        for bad in [".", "dotfiles", "~foo"] {
            let text = format!("[repo]\npath = \"{bad}\"\n");
            assert!(Config::parse(&text, &home()).is_err(), "{bad}");
        }
    }

    #[test]
    fn unknown_key_names_the_key() {
        let err = Config::parse("[repo]\npth = \"/x\"\n", &home()).unwrap_err();
        assert!(err.to_string().contains("pth"), "{err}");
        let err = Config::parse("bogus = 1\n", &home()).unwrap_err();
        assert!(err.to_string().contains("bogus"), "{err}");
        let err = Config::parse("[untracked]\nignor = []\n", &home()).unwrap_err();
        assert!(err.to_string().contains("ignor"), "{err}");
    }

    #[test]
    fn invalid_values_rejected() {
        assert!(Config::parse("[backup]\nkeep = 0\n", &home()).is_err());
        assert!(Config::parse("[untracked]\nmax_add_files = 0\n", &home()).is_err());
        assert!(Config::parse("[untracked]\nignore = [\"[\"]\n", &home()).is_err());
        assert!(Config::parse("[backup]\nkeep = \"x\"\n", &home()).is_err());
    }

    #[test]
    fn secrets_allow_parses_with_default_rule() {
        let c = Config::parse(
            "[secrets]\nallow = [{ path = \".netrc\", rule = \"url-credentials\" }, { path = \"a/**\" }]\n",
            &home(),
        )
        .unwrap();
        assert_eq!(c.secrets.allow.len(), 2);
        assert_eq!(c.secrets.allow[0].rule, "url-credentials");
        assert_eq!(c.secrets.allow[1].rule, "*");
    }

    #[test]
    fn roundtrip_with_hostile_characters() {
        // Low-severity audit item: paths with quotes/backslashes must survive.
        let c = Config {
            repo_path: Some(PathBuf::from("/tmp/we\"ird\\path")),
            untracked: UntrackedConfig {
                ignore: vec!["a/**".into()],
                max_add_files: 7,
                max_file_bytes: 9,
            },
            backup: BackupConfig { keep: 3 },
            secrets: SecretsConfig {
                allow: vec![AllowEntry {
                    path: "x".into(),
                    rule: "*".into(),
                }],
            },
        };
        let text = c.to_toml(&home()).unwrap();
        assert_eq!(Config::parse(&text, &home()).unwrap(), c);
    }

    #[test]
    fn non_utf8_repo_path_cannot_be_saved() {
        use std::os::unix::ffi::OsStringExt;
        let p = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/\xff".to_vec()));
        let c = Config {
            repo_path: Some(p),
            ..Config::default()
        };
        assert!(c.to_toml(&home()).is_err());
    }

    #[test]
    fn save_and_load_roundtrip_in_tempdir() {
        let t = TempDir::new().unwrap();
        let home = t.path().join("home");
        let path = t.path().join("cfg/doti/config.toml");
        let c = Config {
            repo_path: Some(home.join("dotfiles")),
            ..Config::default()
        };
        c.save(&path, &home).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("~/dotfiles")
        );
        assert_eq!(Config::load(&path, &home).unwrap(), c);
        // no temp files left behind
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
    }

    #[test]
    fn missing_file_is_default_and_broken_file_is_error() {
        let t = TempDir::new().unwrap();
        let p = t.path().join("nope.toml");
        assert_eq!(Config::load(&p, t.path()).unwrap(), Config::default());
        std::fs::write(&p, "[[[").unwrap();
        assert!(Config::load(&p, t.path()).is_err());
    }
}
