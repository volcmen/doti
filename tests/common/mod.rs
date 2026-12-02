//! Shared helpers: every test builds its own throwaway world and runs the real
//! binary with `HOME`, `XDG_CONFIG_HOME` and `XDG_STATE_HOME` pointed into it.
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;
use tempfile::TempDir;

/// A string that the scanner must flag (GitHub classic token: `ghp_` + 36 chars).
pub const SECRET: &str = concat!("ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");

pub struct World {
    _tmp: TempDir,
    pub root: PathBuf,
    pub home: PathBuf,
    pub repo: PathBuf,
    pub config_home: PathBuf,
    pub state_home: PathBuf,
}

impl World {
    /// Home, a repo (`.git/` + `home/`) outside the home directory, and a
    /// config file pointing at it (what `doti init` would have written).
    pub fn new() -> World {
        let w = World::bare();
        w.write_config(&w.repo);
        w
    }

    /// Like `new` but without any config file.
    pub fn bare() -> World {
        let tmp = TempDir::new().expect("tempdir");
        let root = fs::canonicalize(tmp.path()).expect("canonical tempdir");
        let w = World {
            home: root.join("home"),
            repo: root.join("repo"),
            config_home: root.join("xdg-config"),
            state_home: root.join("xdg-state"),
            root,
            _tmp: tmp,
        };
        fs::create_dir_all(&w.home).expect("home");
        fs::create_dir_all(w.repo.join("home")).expect("repo/home");
        fs::create_dir_all(w.repo.join(".git")).expect("repo/.git");
        w
    }

    pub fn config_path(&self) -> PathBuf {
        self.config_home.join("doti").join("config.toml")
    }

    pub fn write_config(&self, repo: &Path) {
        let path = self.config_path();
        fs::create_dir_all(path.parent().expect("parent")).expect("config dir");
        fs::write(
            &path,
            format!("[repo]\npath = {:?}\n", repo.display().to_string()),
        )
        .expect("write config");
    }

    /// A second, empty repo directory (with `.git` and `home/`) next to the first.
    pub fn extra_repo(&self, name: &str) -> PathBuf {
        let repo = self.root.join(name);
        fs::create_dir_all(repo.join("home")).expect("extra repo/home");
        fs::create_dir_all(repo.join(".git")).expect("extra repo/.git");
        repo
    }

    /// The binary with an isolated environment, running in `$HOME`.
    pub fn cmd(&self) -> Command {
        let mut c = assert_cmd::cargo::cargo_bin_cmd!("doti");
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_STATE_HOME", &self.state_home)
            .env("NO_COLOR", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("DOTI_REPO")
            .current_dir(&self.home);
        c
    }

    pub fn cmd_in(&self, cwd: &Path) -> Command {
        let mut c = self.cmd();
        c.current_dir(cwd);
        c
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().expect("run doti")
    }

    pub fn home_file(&self, rel: &str, content: &str) -> &World {
        write(&self.home.join(rel), content.as_bytes());
        self
    }

    pub fn repo_file(&self, rel: &str, content: &str) -> &World {
        write(&self.repo.join("home").join(rel), content.as_bytes());
        self
    }

    pub fn read_home(&self, rel: &str) -> String {
        fs::read_to_string(self.home.join(rel)).expect("read home file")
    }

    pub fn read_repo(&self, rel: &str) -> String {
        fs::read_to_string(self.repo.join("home").join(rel)).expect("read repo file")
    }

    pub fn home_exists(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.home.join(rel)).is_ok()
    }

    pub fn repo_exists(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.repo.join("home").join(rel)).is_ok()
    }

    pub fn set_home_mode(&self, rel: &str, mode: u32) {
        fs::set_permissions(self.home.join(rel), fs::Permissions::from_mode(mode)).expect("chmod");
    }

    pub fn home_mode(&self, rel: &str) -> u32 {
        fs::metadata(self.home.join(rel))
            .expect("stat")
            .permissions()
            .mode()
            & 0o777
    }

    /// Backup batch directories under the state dir (undone ones included).
    pub fn backup_batches(&self) -> Vec<String> {
        let mut out = Vec::new();
        let repos = self.state_home.join("doti").join("repos");
        let Ok(rd) = fs::read_dir(&repos) else {
            return out;
        };
        for repo_dir in rd.flatten() {
            if let Ok(b) = fs::read_dir(repo_dir.path().join("backups")) {
                out.extend(
                    b.flatten()
                        .map(|e| e.file_name().to_string_lossy().into_owned()),
                );
            }
        }
        out.sort();
        out
    }
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("create parents");
    fs::write(path, bytes).expect("write file");
}

pub fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

pub fn code(o: &Output) -> i32 {
    o.status.code().expect("process exited with a code")
}
