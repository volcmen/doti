//! File kinds, fingerprints and the repo-vs-system comparison.

use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use blake3::Hash;

use crate::util::{open_regular, read_full};

const CHUNK: usize = 64 * 1024;

/// What a path is, taken from `symlink_metadata` (links are never followed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileKind {
    Missing,
    File {
        len: u64,
        mode: u32,
    },
    Symlink {
        target: PathBuf,
    },
    Dir,
    /// FIFO, socket, device.
    Other,
}

impl FileKind {
    pub fn from_metadata(path: &Path, meta: &Metadata) -> io::Result<FileKind> {
        let ft = meta.file_type();
        Ok(if ft.is_symlink() {
            FileKind::Symlink {
                target: fs::read_link(path)?,
            }
        } else if ft.is_file() {
            FileKind::File {
                len: meta.len(),
                mode: meta.mode() & 0o7777,
            }
        } else if ft.is_dir() {
            FileKind::Dir
        } else {
            FileKind::Other
        })
    }

    pub fn is_file(&self) -> bool {
        matches!(self, FileKind::File { .. })
    }
}

/// Cheap identity of a path at one moment, re-checked right before it is changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub kind: FileKind,
    pub len: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
    pub dev: u64,
    pub ino: u64,
}

impl Fingerprint {
    pub fn missing() -> Fingerprint {
        Fingerprint {
            kind: FileKind::Missing,
            len: 0,
            mtime_ns: 0,
            ctime_ns: 0,
            dev: 0,
            ino: 0,
        }
    }

    pub fn from_metadata(path: &Path, meta: &Metadata) -> io::Result<Fingerprint> {
        Ok(Fingerprint {
            kind: FileKind::from_metadata(path, meta)?,
            len: meta.len(),
            mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
            ctime_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// `symlink_metadata` fingerprint; a missing path yields [`FileKind::Missing`].
    pub fn capture(path: &Path) -> io::Result<Fingerprint> {
        match fs::symlink_metadata(path) {
            Ok(meta) => Fingerprint::from_metadata(path, &meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Fingerprint::missing()),
            Err(e) => Err(e),
        }
    }

    pub fn is_missing(&self) -> bool {
        self.kind == FileKind::Missing
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drift {
    SystemChanged,
    RepoChanged,
    Both,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// The system path is a symlink (to this target).
    SystemSymlink(PathBuf),
    SystemNotRegular,
    /// System file with more than one hard link; replacing it would break the link.
    SystemHardlinked,
    RepoNotRegular,
    /// Repo and system path are the very same file (same device and inode),
    /// e.g. a parent directory of the system path is a symlink into the repo.
    SystemIsRepoFile,
    Unreadable(String),
}

impl Blocked {
    /// Human explanation (UI/CLI display).
    pub fn reason(&self) -> String {
        match self {
            Blocked::SystemSymlink(t) => {
                format!("system path is a symlink to {}", t.display())
            }
            Blocked::SystemNotRegular => "system path is not a regular file".into(),
            Blocked::SystemHardlinked => "system file has multiple hard links".into(),
            Blocked::RepoNotRegular => "repo entry is not a regular file".into(),
            Blocked::SystemIsRepoFile => {
                "system path points into the repo (it is the same file as the repo copy)".into()
            }
            Blocked::Unreadable(e) => format!("unreadable: {e}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Synced,
    Differs(Drift),
    /// Repo file exists, system path missing.
    Absent,
    Blocked(Blocked),
}

/// Result of comparing one tracked file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compared {
    pub status: Status,
    pub repo: Fingerprint,
    pub system: Fingerprint,
    /// Set for Synced and Differs when both are readable regular files.
    pub repo_hash: Option<Hash>,
    pub system_hash: Option<Hash>,
}

fn blocked(status: Blocked, repo: Fingerprint, system: Fingerprint) -> Compared {
    Compared {
        status: Status::Blocked(status),
        repo,
        system,
        repo_hash: None,
        system_hash: None,
    }
}

/// Compare the repo copy with the system file.
///
/// Sizes first, then a chunked stream compare that hashes both sides as it
/// reads (blake3), so Synced entries always carry their hash. FIFOs, sockets
/// and devices are never opened. Mode is not part of the comparison.
/// `recorded` is the last-synced hash used to derive [`Drift`].
pub fn compare(repo_path: &Path, system_path: &Path, recorded: Option<&Hash>) -> Compared {
    let (repo_meta, sys_meta) = (
        fs::symlink_metadata(repo_path),
        fs::symlink_metadata(system_path),
    );
    let repo_fp = match &repo_meta {
        Ok(m) => Fingerprint::from_metadata(repo_path, m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Fingerprint::missing()),
        Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
    };
    let sys_fp = match &sys_meta {
        Ok(m) => Fingerprint::from_metadata(system_path, m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Fingerprint::missing()),
        Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
    };
    let (repo_fp, sys_fp) = match (repo_fp, sys_fp) {
        (Ok(r), Ok(s)) => (r, s),
        (r, s) => {
            let msg = r
                .err()
                .or(s.err())
                .map(|e| e.to_string())
                .unwrap_or_default();
            return blocked(
                Blocked::Unreadable(msg),
                Fingerprint::missing(),
                Fingerprint::missing(),
            );
        }
    };

    if !repo_fp.kind.is_file() {
        let b = if repo_fp.is_missing() {
            Blocked::Unreadable("repo file vanished".into())
        } else {
            Blocked::RepoNotRegular
        };
        return blocked(b, repo_fp, sys_fp);
    }
    match &sys_fp.kind {
        FileKind::Missing => {
            return Compared {
                status: Status::Absent,
                repo: repo_fp,
                system: sys_fp,
                repo_hash: None,
                system_hash: None,
            };
        }
        FileKind::Symlink { target } => {
            let t = target.clone();
            return blocked(Blocked::SystemSymlink(t), repo_fp, sys_fp);
        }
        FileKind::Dir | FileKind::Other => {
            return blocked(Blocked::SystemNotRegular, repo_fp, sys_fp);
        }
        FileKind::File { .. } => {}
    }
    if repo_fp.dev == sys_fp.dev && repo_fp.ino == sys_fp.ino {
        return blocked(Blocked::SystemIsRepoFile, repo_fp, sys_fp);
    }
    if sys_meta.as_ref().map(|m| m.nlink() > 1).unwrap_or(false) {
        return blocked(Blocked::SystemHardlinked, repo_fp, sys_fp);
    }

    match hash_and_compare(repo_path, system_path, repo_fp.len == sys_fp.len) {
        Err(e) => blocked(Blocked::Unreadable(e.to_string()), repo_fp, sys_fp),
        Ok((same, rh, sh)) => {
            let status = if same {
                Status::Synced
            } else {
                Status::Differs(match recorded {
                    None => Drift::Unknown,
                    Some(h) if *h == rh => Drift::SystemChanged,
                    Some(h) if *h == sh => Drift::RepoChanged,
                    Some(_) => Drift::Both,
                })
            };
            Compared {
                status,
                repo: repo_fp,
                system: sys_fp,
                repo_hash: Some(rh),
                system_hash: Some(sh),
            }
        }
    }
}

/// Returns (identical, repo hash, system hash). With different sizes the two
/// files are hashed independently, never compared byte by byte.
fn hash_and_compare(repo: &Path, system: &Path, same_len: bool) -> io::Result<(bool, Hash, Hash)> {
    let (mut rf, _) = open_regular(repo)?;
    let (mut sf, _) = open_regular(system)?;
    let (mut rh, mut sh) = (blake3::Hasher::new(), blake3::Hasher::new());
    let (mut rb, mut sb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    let mut identical = same_len;
    loop {
        let rn = read_full(&mut rf, &mut rb)?;
        let sn = read_full(&mut sf, &mut sb)?;
        if rn != sn || rb[..rn] != sb[..sn] {
            identical = false;
        }
        rh.update(&rb[..rn]);
        sh.update(&sb[..sn]);
        if rn == 0 && sn == 0 {
            break;
        }
    }
    Ok((identical, rh.finalize(), sh.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;
    use std::os::unix::fs::PermissionsExt;

    fn cmp(fx: &Fixture, rel: &str, rec: Option<&Hash>) -> Compared {
        let env = fx.env();
        compare(&env.repo_home.join(rel), &env.home.join(rel), rec)
    }

    #[test]
    fn synced_carries_hash_and_ignores_mode() {
        let fx = Fixture::new()
            .repo(".bashrc", "same")
            .system(".bashrc", "same")
            .mode(".bashrc", 0o600);
        let c = cmp(&fx, ".bashrc", None);
        assert_eq!(c.status, Status::Synced);
        assert_eq!(c.repo_hash, Some(blake3::hash(b"same")));
        assert_eq!(c.repo_hash, c.system_hash);
    }

    #[test]
    fn differing_content_same_length_and_different_length() {
        let fx = Fixture::new()
            .repo("a", "aaaa")
            .system("a", "aaab")
            .repo("b", "short")
            .system("b", "much longer");
        assert!(matches!(
            cmp(&fx, "a", None).status,
            Status::Differs(Drift::Unknown)
        ));
        let b = cmp(&fx, "b", None);
        assert!(matches!(b.status, Status::Differs(_)));
        assert_eq!(b.repo_hash, Some(blake3::hash(b"short")));
        assert_eq!(b.system_hash, Some(blake3::hash(b"much longer")));
    }

    #[test]
    fn system_path_that_is_the_repo_file_is_blocked() {
        let fx = Fixture::new().repo(".config/x/f", "only copy");
        let target = fx.env().repo_home.join(".config/x");
        let fx = fx.symlink(".config/x", target.to_str().unwrap());
        let c = cmp(&fx, ".config/x/f", None);
        assert_eq!(c.status, Status::Blocked(Blocked::SystemIsRepoFile));
        assert!(c.status != Status::Synced);
        assert!(Blocked::SystemIsRepoFile.reason().contains("repo"));
    }

    #[test]
    fn drift_is_derived_from_the_recorded_hash() {
        let fx = Fixture::new().repo("f", "new-repo").system("f", "new-sys!");
        let repo_h = blake3::hash(b"new-repo");
        let sys_h = blake3::hash(b"new-sys!");
        let other = blake3::hash(b"ancient");
        let d = |h: Option<&Hash>| match cmp(&fx, "f", h).status {
            Status::Differs(d) => d,
            s => panic!("{s:?}"),
        };
        assert_eq!(d(Some(&repo_h)), Drift::SystemChanged);
        assert_eq!(d(Some(&sys_h)), Drift::RepoChanged);
        assert_eq!(d(Some(&other)), Drift::Both);
        assert_eq!(d(None), Drift::Unknown);
    }

    #[test]
    fn absent_when_system_missing() {
        let fx = Fixture::new().repo("f", "x");
        let c = cmp(&fx, "f", None);
        assert_eq!(c.status, Status::Absent);
        assert!(c.system.is_missing());
    }

    #[test]
    fn h1_system_symlink_is_blocked_and_not_followed() {
        let fx = Fixture::new()
            .repo(".vimrc", "x")
            .system("real", "x")
            .symlink(".vimrc", "real");
        let c = cmp(&fx, ".vimrc", None);
        assert!(
            matches!(c.status, Status::Blocked(Blocked::SystemSymlink(_))),
            "{:?}",
            c.status
        );
    }

    #[test]
    fn h1_system_symlink_to_the_repo_file_is_blocked_not_synced() {
        let fx = Fixture::new().repo(".vimrc", "x");
        let env = fx.env();
        std::os::unix::fs::symlink(env.repo_home.join(".vimrc"), env.home.join(".vimrc")).unwrap();
        assert!(matches!(
            cmp(&fx, ".vimrc", None).status,
            Status::Blocked(Blocked::SystemSymlink(_))
        ));
    }

    #[test]
    fn dangling_system_symlink_is_blocked() {
        let fx = Fixture::new().repo("f", "x").symlink("f", "nowhere");
        assert!(matches!(
            cmp(&fx, "f", None).status,
            Status::Blocked(Blocked::SystemSymlink(_))
        ));
    }

    #[test]
    fn repo_symlink_is_blocked_never_followed() {
        let fx = Fixture::new()
            .system("f", "x")
            .system("target", "x")
            .repo_symlink("f", "../../home/target");
        assert_eq!(
            cmp(&fx, "f", None).status,
            Status::Blocked(Blocked::RepoNotRegular)
        );
    }

    #[test]
    fn system_dir_and_fifo_are_not_regular() {
        let fx = Fixture::new()
            .repo("d", "x")
            .system("d/inner", "y")
            .repo("p", "")
            .fifo("p");
        assert_eq!(
            cmp(&fx, "d", None).status,
            Status::Blocked(Blocked::SystemNotRegular)
        );
        assert_eq!(
            cmp(&fx, "p", None).status,
            Status::Blocked(Blocked::SystemNotRegular)
        );
    }

    #[test]
    fn m2_empty_repo_file_vs_system_fifo_does_not_block() {
        // Equal length (0) used to send `fs::read` into the FIFO forever.
        let fx = Fixture::new().repo("q", "").fifo("q");
        let c = cmp(&fx, "q", None);
        assert_eq!(c.status, Status::Blocked(Blocked::SystemNotRegular));
    }

    #[test]
    fn m2_repo_fifo_is_never_opened() {
        let fx = Fixture::new().system("q", "").repo_fifo("q");
        assert_eq!(
            cmp(&fx, "q", None).status,
            Status::Blocked(Blocked::RepoNotRegular)
        );
    }

    #[test]
    fn hardlinked_system_file_is_blocked() {
        let fx = Fixture::new().repo("f", "x").system("f", "x");
        let env = fx.env();
        fs::hard_link(env.home.join("f"), env.home.join("f2")).unwrap();
        assert_eq!(
            cmp(&fx, "f", None).status,
            Status::Blocked(Blocked::SystemHardlinked)
        );
    }

    #[test]
    fn m3_non_utf8_content_differs_and_is_detected() {
        let fx = Fixture::new()
            .repo_bytes("f", &[0xff, 0xfe, 1])
            .system_bytes("f", &[0xff, 0xfd, 1]);
        assert!(matches!(cmp(&fx, "f", None).status, Status::Differs(_)));
    }

    #[test]
    fn unreadable_system_file_is_blocked_not_differs() {
        if running_as_root() {
            return;
        }
        let fx = Fixture::new()
            .repo("f", "x")
            .system("f", "x")
            .mode("f", 0o000);
        assert!(matches!(
            cmp(&fx, "f", None).status,
            Status::Blocked(Blocked::Unreadable(_))
        ));
        let env = fx.env();
        fs::set_permissions(env.home.join("f"), fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn running_as_root() -> bool {
        // root ignores mode bits; detect via a file we make unreadable
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("x");
        fs::write(&p, "x").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
        fs::read(&p).is_ok()
    }

    #[test]
    fn fingerprint_changes_when_content_or_identity_changes() {
        let fx = Fixture::new().system("f", "one");
        let p = fx.env().home.join("f");
        let a = Fingerprint::capture(&p).unwrap();
        assert_eq!(a, Fingerprint::capture(&p).unwrap());
        fs::write(&p, "three").unwrap();
        assert_ne!(a, Fingerprint::capture(&p).unwrap());
        assert!(
            Fingerprint::capture(&p.with_extension("none"))
                .unwrap()
                .is_missing()
        );
    }

    #[test]
    fn large_file_compare_is_chunked() {
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let mut other = big.clone();
        other[250_000] ^= 1;
        let fx = Fixture::new()
            .repo_bytes("big", &big)
            .system_bytes("big", &big)
            .repo_bytes("big2", &big)
            .system_bytes("big2", &other);
        assert_eq!(cmp(&fx, "big", None).status, Status::Synced);
        assert!(matches!(cmp(&fx, "big2", None).status, Status::Differs(_)));
    }
}
