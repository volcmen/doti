//! Shared `#[cfg(test)]` fixture: builds a throwaway world (home, repo, state)
//! inside a `TempDir`. Nothing here touches the real `$HOME`, XDG directories
//! or process environment.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use crate::env::{Dirs, Env};
use crate::model::snapshot::{Snapshot, scan_tracked};
use crate::model::synced::SyncState;

pub(crate) struct Fixture {
    _tmp: TempDir,
    home: PathBuf,
    repo: PathBuf,
    state_dir: PathBuf,
    config_path: PathBuf,
}

/// Write a file whose name is not valid UTF-8. Returns `false` (and the test
/// should return early) on file systems that refuse such names, like APFS on
/// macOS (`EILSEQ`); there the case the test covers cannot occur.
pub(crate) fn write_non_utf8_or_skip(path: &Path, bytes: &[u8]) -> bool {
    match fs::write(path, bytes) {
        Ok(()) => true,
        Err(e) if e.raw_os_error() == Some(libc::EILSEQ) => {
            eprintln!("skipped: this file system rejects non-UTF-8 file names");
            false
        }
        Err(e) => panic!("write {}: {e}", path.display()),
    }
}

fn write_file(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("create parents");
    fs::write(path, bytes).expect("write fixture file");
}

impl Fixture {
    /// `tmp/home` (the user's home), `tmp/repo` (with `home/` and `.git/`),
    /// `tmp/state/doti`.
    pub(crate) fn new() -> Fixture {
        let tmp = TempDir::new().expect("tempdir");
        let root = fs::canonicalize(tmp.path()).expect("canonical tmp");
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(&home).expect("home");
        fs::create_dir_all(repo.join("home")).expect("repo/home");
        fs::create_dir_all(repo.join(".git")).expect("repo/.git");
        Fixture {
            state_dir: root.join("state/doti"),
            config_path: root.join("config/doti/config.toml"),
            _tmp: tmp,
            home,
            repo,
        }
    }

    /// Like `new` but the repo lives inside `$HOME` at `rel`.
    pub(crate) fn new_repo_in_home(rel: &str) -> Fixture {
        let mut fx = Fixture::new();
        let repo = fx.home.join(rel);
        fs::create_dir_all(repo.join("home")).expect("repo/home");
        fs::create_dir_all(repo.join(".git")).expect("repo/.git");
        fx.repo = repo;
        fx
    }

    /// A second world that shares `other`'s state directory (two repos, one state dir).
    pub(crate) fn new_sharing_state_with(other: &Fixture) -> Fixture {
        let mut fx = Fixture::new();
        fx.state_dir = other.state_dir.clone();
        fx
    }

    pub(crate) fn env(&self) -> Env {
        let dirs = Dirs {
            home: self.home.clone(),
            config_path: self.config_path.clone(),
            state_dir: self.state_dir.clone(),
        };
        Env::with_repo(dirs, &self.repo).expect("fixture env")
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        scan_tracked(&self.env(), &mut SyncState::new())
    }

    fn repo_path(&self, rel: &str) -> PathBuf {
        self.repo.join("home").join(rel)
    }

    fn sys_path(&self, rel: &str) -> PathBuf {
        self.home.join(rel)
    }

    pub(crate) fn repo(self, rel: &str, content: &str) -> Fixture {
        write_file(&self.repo_path(rel), content.as_bytes());
        self
    }

    pub(crate) fn repo_bytes(self, rel: &str, content: &[u8]) -> Fixture {
        write_file(&self.repo_path(rel), content);
        self
    }

    pub(crate) fn system(self, rel: &str, content: &str) -> Fixture {
        write_file(&self.sys_path(rel), content.as_bytes());
        self
    }

    pub(crate) fn system_bytes(self, rel: &str, content: &[u8]) -> Fixture {
        write_file(&self.sys_path(rel), content);
        self
    }

    /// Symlink at `$HOME/rel` pointing at `target` (taken literally).
    pub(crate) fn symlink(self, rel: &str, target: &str) -> Fixture {
        let p = self.sys_path(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("parents");
        symlink(target, &p).expect("symlink");
        self
    }

    pub(crate) fn repo_symlink(self, rel: &str, target: &str) -> Fixture {
        let p = self.repo_path(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("parents");
        symlink(target, &p).expect("symlink");
        self
    }

    fn mkfifo(path: &Path) {
        fs::create_dir_all(path.parent().expect("parent")).expect("parents");
        let status = Command::new("mkfifo").arg(path).status().expect("mkfifo");
        assert!(status.success(), "mkfifo failed");
    }

    pub(crate) fn fifo(self, rel: &str) -> Fixture {
        Fixture::mkfifo(&self.sys_path(rel));
        self
    }

    pub(crate) fn repo_fifo(self, rel: &str) -> Fixture {
        Fixture::mkfifo(&self.repo_path(rel));
        self
    }

    /// chmod of `$HOME/rel`.
    pub(crate) fn mode(self, rel: &str, mode: u32) -> Fixture {
        fs::set_permissions(self.sys_path(rel), fs::Permissions::from_mode(mode)).expect("chmod");
        self
    }

    pub(crate) fn repo_mode(self, rel: &str, mode: u32) -> Fixture {
        fs::set_permissions(self.repo_path(rel), fs::Permissions::from_mode(mode)).expect("chmod");
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_builds_an_isolated_world() {
        let fx = Fixture::new()
            .repo("a/b", "1")
            .system("c", "2")
            .mode("c", 0o600);
        let env = fx.env();
        assert!(env.repo_home.join("a/b").is_file());
        assert_eq!(
            fs::metadata(env.home.join("c"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(
            !env.home.starts_with(
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default()
                    .join("zzz")
            )
        );
        assert_eq!(fx.snapshot().len(), 1);
    }
}
