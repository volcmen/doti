//! Resolved, absolute locations: home, repo, state and config paths.
//!
//! Nothing here reads the process environment directly; callers pass a variable
//! lookup (`process_vars` for the real thing, a closure over a map in tests).

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::config::{Config, expand_tilde};

/// Name of the directory inside the repo that mirrors `$HOME`.
pub const REPO_HOME_DIR: &str = "home";

/// Variable lookup backed by the real process environment.
pub fn process_vars(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// Home, config file and state directory (everything except the repo).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    pub home: PathBuf,
    pub config_path: PathBuf,
    pub state_dir: PathBuf,
}

impl Dirs {
    /// `HOME` unset, empty or relative is an error. An empty or relative
    /// `XDG_CONFIG_HOME` / `XDG_STATE_HOME` is ignored.
    pub fn from_vars(vars: &impl Fn(&str) -> Option<OsString>) -> Result<Dirs> {
        let home = vars("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| anyhow!("HOME is not set to an absolute path"))?;
        let home = fs::canonicalize(&home)
            .with_context(|| format!("cannot resolve HOME {}", home.display()))?;
        let xdg = |name: &str, fallback: &[&str]| -> PathBuf {
            match vars(name).map(PathBuf::from).filter(|p| p.is_absolute()) {
                Some(p) => p,
                None => fallback.iter().fold(home.clone(), |acc, c| acc.join(c)),
            }
        };
        let config_dir = xdg("XDG_CONFIG_HOME", &[".config"]);
        let state_dir = xdg("XDG_STATE_HOME", &[".local", "state"]).join("doti");
        Ok(Dirs {
            home,
            config_path: config_dir.join("doti").join("config.toml"),
            state_dir,
        })
    }
}

/// Every path doti needs, absolute and canonical (`home`, `repo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Env {
    pub home: PathBuf,
    pub repo: PathBuf,
    /// `repo/home`
    pub repo_home: PathBuf,
    /// `$XDG_STATE_HOME/doti`
    pub state_dir: PathBuf,
    /// `state_dir/repos/<16 hex of blake3(repo path)>`: per-repo synced state and backups.
    pub repo_state_dir: PathBuf,
    pub config_path: PathBuf,
}

/// First 16 hex digits of blake3 over the repo path's bytes.
pub fn repo_state_key(repo: &Path) -> String {
    let hash = blake3::hash(repo.as_os_str().as_bytes());
    hash.to_hex()[..16].to_string()
}

impl Env {
    /// Build an `Env` for a known repo directory (canonicalised; must exist).
    pub fn with_repo(dirs: Dirs, repo: &Path) -> Result<Env> {
        let repo = fs::canonicalize(repo)
            .with_context(|| format!("repo directory {} does not exist", repo.display()))?;
        if !repo.is_dir() {
            bail!("repo path {} is not a directory", repo.display());
        }
        let repo_state_dir = dirs.state_dir.join("repos").join(repo_state_key(&repo));
        Ok(Env {
            repo_home: repo.join(REPO_HOME_DIR),
            home: dirs.home,
            repo,
            state_dir: dirs.state_dir,
            repo_state_dir,
            config_path: dirs.config_path,
        })
    }

    /// Repo precedence: `repo_override` (`--repo`) > `DOTI_REPO` > config
    /// `[repo] path` > nearest ancestor of `cwd` holding both `.git` and `home/`.
    pub fn resolve(
        repo_override: Option<PathBuf>,
        vars: &impl Fn(&str) -> Option<OsString>,
        cwd: &Path,
    ) -> Result<Env> {
        let dirs = Dirs::from_vars(vars)?;
        let absolute = |p: PathBuf| if p.is_absolute() { p } else { cwd.join(p) };

        if let Some(p) = repo_override.filter(|p| !p.as_os_str().is_empty()) {
            return Env::with_repo(dirs, &absolute(p));
        }
        if let Some(p) = vars("DOTI_REPO").filter(|v| !v.is_empty()) {
            return Env::with_repo(dirs, &absolute(PathBuf::from(p)));
        }
        let config = Config::load(&dirs.config_path, &dirs.home)?;
        if let Some(p) = config.repo_path {
            return Env::with_repo(dirs, &p);
        }
        if let Some(found) = find_repo_from(cwd) {
            return Env::with_repo(dirs, &found);
        }
        bail!("no dotfiles repo found; run `doti init <PATH>` or pass --repo");
    }

    /// Load the config file this environment points at (default when absent).
    pub fn load_config(&self) -> Result<Config> {
        Config::load(&self.config_path, &self.home)
    }

    pub fn synced_path(&self) -> PathBuf {
        self.repo_state_dir.join("synced.toml")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.repo_state_dir.join("backups")
    }

    /// Create `repo_state_dir` (mode 0700) and its `repo.txt` marker.
    pub fn ensure_state_dir(&self) -> std::io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.repo_state_dir)?;
        let marker = self.repo_state_dir.join("repo.txt");
        let want = self.repo.as_os_str().as_bytes();
        if fs::read(&marker).ok().as_deref() != Some(want) {
            crate::fsops::replace::write_atomic(&marker, want, 0o600)?;
        }
        Ok(())
    }
}

/// Nearest ancestor of `start` (inclusive) with both `.git` and `home/`.
pub fn find_repo_from(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|d| d.join(".git").exists() && d.join(REPO_HOME_DIR).is_dir())
        .map(Path::to_path_buf)
}

/// Used by `doti init`: resolve `path` (`~`, absolute or relative to `cwd`) to
/// an absolute canonical directory and create `home/` inside it.
pub fn prepare_repo_dir(dirs: &Dirs, cwd: &Path, path: &str) -> Result<PathBuf> {
    let expanded = if path == "~" || path.starts_with("~/") {
        expand_tilde(path, &dirs.home)?
    } else {
        cwd.join(path)
    };
    let canon = fs::canonicalize(&expanded)
        .with_context(|| format!("directory {} does not exist", expanded.display()))?;
    if !canon.is_dir() {
        bail!("{} is not a directory", canon.display());
    }
    fs::create_dir_all(canon.join(REPO_HOME_DIR))?;
    Ok(canon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn vars_of(map: HashMap<&'static str, OsString>) -> impl Fn(&str) -> Option<OsString> {
        move |k| map.get(k).cloned()
    }

    struct World {
        _t: TempDir,
        home: PathBuf,
        base: HashMap<&'static str, OsString>,
    }

    fn world() -> World {
        let t = TempDir::new().unwrap();
        let home = fs::canonicalize(t.path()).unwrap().join("home");
        fs::create_dir(&home).unwrap();
        let mut base = HashMap::new();
        base.insert("HOME", home.clone().into_os_string());
        World { _t: t, home, base }
    }

    fn make_repo(parent: &Path, name: &str) -> PathBuf {
        let r = parent.join(name);
        fs::create_dir_all(r.join(".git")).unwrap();
        fs::create_dir_all(r.join("home")).unwrap();
        r
    }

    #[test]
    fn dirs_default_to_home_relative_xdg() {
        let w = world();
        let d = Dirs::from_vars(&vars_of(w.base.clone())).unwrap();
        assert_eq!(d.config_path, w.home.join(".config/doti/config.toml"));
        assert_eq!(d.state_dir, w.home.join(".local/state/doti"));
    }

    #[test]
    fn xdg_values_used_when_absolute_ignored_when_empty_or_relative() {
        let w = world();
        let mut m = w.base.clone();
        m.insert("XDG_CONFIG_HOME", "/x/cfg".into());
        m.insert("XDG_STATE_HOME", "/x/state".into());
        let d = Dirs::from_vars(&vars_of(m)).unwrap();
        assert_eq!(d.config_path, PathBuf::from("/x/cfg/doti/config.toml"));
        assert_eq!(d.state_dir, PathBuf::from("/x/state/doti"));

        for bad in ["", "relative/dir"] {
            let mut m = w.base.clone();
            m.insert("XDG_CONFIG_HOME", bad.into());
            m.insert("XDG_STATE_HOME", bad.into());
            let d = Dirs::from_vars(&vars_of(m)).unwrap();
            assert_eq!(d.config_path, w.home.join(".config/doti/config.toml"));
            assert_eq!(d.state_dir, w.home.join(".local/state/doti"));
        }
    }

    #[test]
    fn home_unset_or_relative_is_error() {
        assert!(Dirs::from_vars(&vars_of(HashMap::new())).is_err());
        let mut m = HashMap::new();
        m.insert("HOME", OsString::from("relative"));
        assert!(Dirs::from_vars(&vars_of(m)).is_err());
        let mut m = HashMap::new();
        m.insert("HOME", OsString::new());
        assert!(Dirs::from_vars(&vars_of(m)).is_err());
    }

    #[test]
    fn home_is_canonicalised() {
        let w = world();
        let link = w.home.parent().unwrap().join("homelink");
        std::os::unix::fs::symlink(&w.home, &link).unwrap();
        let mut m = HashMap::new();
        m.insert("HOME", link.into_os_string());
        let d = Dirs::from_vars(&vars_of(m)).unwrap();
        assert_eq!(d.home, w.home);
    }

    #[test]
    fn m6_precedence_flag_over_env_over_config_over_discovery() {
        let w = world();
        let flag = make_repo(&w.home, "flag");
        let envr = make_repo(&w.home, "envrepo");
        let cfgr = make_repo(&w.home, "cfgrepo");
        let disc = make_repo(&w.home, "disc");
        let cfg_path = w.home.join(".config/doti/config.toml");
        fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        fs::write(&cfg_path, "[repo]\npath = \"~/cfgrepo\"\n").unwrap();

        let mut m = w.base.clone();
        m.insert("DOTI_REPO", envr.clone().into_os_string());
        let v = vars_of(m.clone());
        assert_eq!(
            Env::resolve(Some(flag.clone()), &v, &disc).unwrap().repo,
            flag
        );
        assert_eq!(Env::resolve(None, &v, &disc).unwrap().repo, envr);
        m.remove("DOTI_REPO");
        let v = vars_of(m);
        assert_eq!(Env::resolve(None, &v, &disc).unwrap().repo, cfgr);
        fs::remove_file(&cfg_path).unwrap();
        assert_eq!(
            Env::resolve(None, &v, &disc.join("home")).unwrap().repo,
            disc
        );
    }

    #[test]
    fn discovery_needs_both_git_and_home() {
        let w = world();
        let only_git = w.home.join("g");
        fs::create_dir_all(only_git.join(".git")).unwrap();
        let only_home = w.home.join("h");
        fs::create_dir_all(only_home.join("home")).unwrap();
        let v = vars_of(w.base.clone());
        assert!(Env::resolve(None, &v, &only_git).is_err());
        assert!(Env::resolve(None, &v, &only_home).is_err());
        let err = Env::resolve(None, &v, &w.home).unwrap_err().to_string();
        assert!(err.contains("doti init"), "{err}");
    }

    #[test]
    fn missing_repo_directory_is_an_error() {
        let w = world();
        let v = vars_of(w.base.clone());
        assert!(Env::resolve(Some(w.home.join("nope")), &v, &w.home).is_err());
    }

    #[test]
    fn relative_override_is_made_absolute_and_repo_canonicalised() {
        let w = world();
        let real = make_repo(&w.home, "real");
        std::os::unix::fs::symlink(&real, w.home.join("alias")).unwrap();
        let v = vars_of(w.base.clone());
        let env = Env::resolve(Some(PathBuf::from("alias")), &v, &w.home).unwrap();
        assert_eq!(env.repo, real);
        assert_eq!(env.repo_home, real.join("home"));
    }

    #[test]
    fn broken_config_is_an_error_when_consulted_but_skipped_when_flag_given() {
        let w = world();
        let repo = make_repo(&w.home, "r");
        let cfg = w.home.join(".config/doti/config.toml");
        fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        fs::write(&cfg, "bogus = 1").unwrap();
        let v = vars_of(w.base.clone());
        assert!(Env::resolve(None, &v, &repo).is_err());
        assert!(Env::resolve(Some(repo.clone()), &v, &repo).is_ok());
    }

    #[test]
    fn repo_state_dir_is_per_repo_and_stable() {
        let w = world();
        let a = make_repo(&w.home, "a");
        let b = make_repo(&w.home, "b");
        let v = vars_of(w.base.clone());
        let ea = Env::resolve(Some(a.clone()), &v, &w.home).unwrap();
        let ea2 = Env::resolve(Some(a), &v, &w.home).unwrap();
        let eb = Env::resolve(Some(b), &v, &w.home).unwrap();
        assert_eq!(ea.repo_state_dir, ea2.repo_state_dir);
        assert_ne!(ea.repo_state_dir, eb.repo_state_dir);
        let key = ea.repo_state_dir.file_name().unwrap().to_str().unwrap();
        assert_eq!(key.len(), 16);
        assert!(ea.repo_state_dir.starts_with(ea.state_dir.join("repos")));
    }

    #[test]
    fn ensure_state_dir_writes_marker_with_private_mode() {
        use std::os::unix::fs::PermissionsExt;
        let w = world();
        let a = make_repo(&w.home, "a");
        let v = vars_of(w.base.clone());
        let e = Env::resolve(Some(a.clone()), &v, &w.home).unwrap();
        e.ensure_state_dir().unwrap();
        e.ensure_state_dir().unwrap();
        assert_eq!(
            fs::read(e.repo_state_dir.join("repo.txt")).unwrap(),
            a.as_os_str().as_bytes()
        );
        let mode = fs::metadata(&e.repo_state_dir)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn prepare_repo_dir_canonicalises_and_creates_home() {
        // H7: `.`/relative input must be stored absolute.
        let w = world();
        let d = Dirs::from_vars(&vars_of(w.base.clone())).unwrap();
        let repo = w.home.join("dots");
        fs::create_dir(&repo).unwrap();
        let got = prepare_repo_dir(&d, &w.home, "~/dots").unwrap();
        assert_eq!(got, repo);
        assert!(repo.join("home").is_dir());
        assert_eq!(prepare_repo_dir(&d, &w.home, ".").unwrap(), w.home);
        assert_eq!(prepare_repo_dir(&d, &w.home, "dots").unwrap(), repo);
        assert!(prepare_repo_dir(&d, &w.home, "~/missing").is_err());
    }
}
