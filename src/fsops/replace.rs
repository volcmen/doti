//! `replace_file`: the only way file content is written.

use std::fmt;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use blake3::Hash;
use tempfile::Builder;

use crate::model::relpath::RelPath;
use crate::model::status::Fingerprint;
use crate::util::{open_regular, read_full};

const CHUNK: usize = 64 * 1024;
const TMP_PREFIX: &str = ".doti-tmp-";

/// Directories (first path component) whose files are created private.
const SENSITIVE_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".password-store",
];
/// File names (any depth) that are created private.
const SENSITIVE_NAMES: &[&str] = &[
    ".netrc",
    ".authinfo",
    ".pgpass",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    "credentials",
];
/// Newly created parent directories with these names get mode 0700.
const PRIVATE_DIR_NAMES: &[&str] = &[".ssh", ".gnupg"];

/// Is `rel` a path whose newly created copy must not be group/world readable?
pub fn is_sensitive_path(rel: &RelPath) -> bool {
    let mut comps = rel.as_path().components();
    let first = comps.next().map(|c| c.as_os_str().to_owned());
    let in_dir = rel.depth() > 1
        && first
            .as_deref()
            .and_then(|f| f.to_str())
            .is_some_and(|f| SENSITIVE_DIRS.contains(&f));
    in_dir
        || rel
            .file_name()
            .to_str()
            .is_some_and(|n| SENSITIVE_NAMES.contains(&n))
}

#[derive(Debug)]
pub enum ReplaceError {
    SrcNotRegular(PathBuf),
    /// Destination exists and is a symlink, directory or special file.
    DstNotRegular(PathBuf, &'static str),
    DstHardlinked(PathBuf),
    SameFile(PathBuf),
    /// The source no longer matches the expected fingerprint.
    SourceChanged(PathBuf),
    /// The destination no longer matches what was planned.
    DestinationChanged(PathBuf),
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplaceError::SrcNotRegular(p) => {
                write!(f, "{} is not a regular file", p.display())
            }
            ReplaceError::DstNotRegular(p, what) => {
                write!(f, "refusing to write over {} ({what})", p.display())
            }
            ReplaceError::DstHardlinked(p) => write!(
                f,
                "{} has several hard links; replacing it would break them",
                p.display()
            ),
            ReplaceError::SameFile(p) => {
                write!(
                    f,
                    "source and destination are the same file ({})",
                    p.display()
                )
            }
            ReplaceError::SourceChanged(p) => {
                write!(f, "{} changed while being copied", p.display())
            }
            ReplaceError::DestinationChanged(p) => {
                write!(f, "{} changed since it was planned", p.display())
            }
            ReplaceError::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for ReplaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReplaceError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> ReplaceError + '_ {
    move |source| ReplaceError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Options for [`replace_file`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ReplaceOpts<'a> {
    /// Abort if `src` does not match (checked before and after copying).
    pub expect_src: Option<&'a Fingerprint>,
    /// `None`: do not check. `Some(None)`: the destination must still be
    /// missing. `Some(Some(fp))`: it must still match `fp`.
    pub expect_dst: Option<Option<&'a Fingerprint>>,
    /// A newly created destination gets 0600/0700 instead of the source mode.
    pub sensitive: bool,
    /// Force exactly these permission bits (used by undo).
    pub mode: Option<u32>,
}

/// Mode for an existing destination: keep its permission bits, but the exec
/// bits follow `src`: for each of u/g/o, exec is set iff `src` has any exec
/// bit AND that class can read the kept mode.
pub fn merged_mode(existing: u32, src: u32) -> u32 {
    let kept = existing & 0o777;
    let src_exec = src & 0o111 != 0;
    let mut mode = kept & !0o111;
    if src_exec {
        for shift in [6, 3, 0] {
            if kept & (0o4 << shift) != 0 {
                mode |= 0o1 << shift;
            }
        }
    }
    mode
}

fn new_file_mode(src: u32, sensitive: bool) -> u32 {
    if sensitive {
        if src & 0o111 != 0 { 0o700 } else { 0o600 }
    } else {
        src & 0o777
    }
}

/// Create missing parent directories (`.ssh`/`.gnupg` get 0700).
fn create_parents(dir: &Path) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = dir;
    loop {
        match fs::symlink_metadata(cur) {
            Ok(_) => {
                if !fs::metadata(cur)?.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        format!("{} is not a directory", cur.display()),
                    ));
                }
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing.push(cur);
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p,
                    _ => break,
                }
            }
            Err(e) => return Err(e),
        }
    }
    for d in missing.into_iter().rev() {
        let private = d
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| PRIVATE_DIR_NAMES.contains(&n));
        let mut b = DirBuilder::new();
        if private {
            b.mode(0o700);
        }
        match b.create(d) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn kind_name(ft: fs::FileType) -> &'static str {
    if ft.is_symlink() {
        "symlink"
    } else if ft.is_dir() {
        "directory"
    } else {
        "not a regular file"
    }
}

/// Copy `src` over `dst` atomically and return the blake3 of the bytes written.
///
/// * `src` must be a regular file; `dst` must be missing or a regular file
///   (never a symlink, directory or special file) with a single hard link.
/// * Same file (dev+ino) is refused.
/// * Content goes to `.doti-tmp-*` in the destination directory, is fsynced
///   and renamed over `dst`; the temp file is removed on every failure path.
/// * `src` is re-stat'ed after the copy and before the rename.
pub fn replace_file(src: &Path, dst: &Path, opts: &ReplaceOpts<'_>) -> Result<Hash, ReplaceError> {
    replace_inner(src, dst, opts, &mut || {})
}

fn replace_inner(
    src: &Path,
    dst: &Path,
    opts: &ReplaceOpts<'_>,
    after_copy: &mut dyn FnMut(),
) -> Result<Hash, ReplaceError> {
    let src_meta = fs::symlink_metadata(src).map_err(io_err(src))?;
    if !src_meta.file_type().is_file() {
        return Err(ReplaceError::SrcNotRegular(src.to_path_buf()));
    }
    let src_fp = Fingerprint::from_metadata(src, &src_meta).map_err(io_err(src))?;
    if let Some(expected) = opts.expect_src
        && *expected != src_fp
    {
        return Err(ReplaceError::SourceChanged(src.to_path_buf()));
    }

    let dst_meta = match fs::symlink_metadata(dst) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(dst)(e)),
    };
    let dst_fp = match &dst_meta {
        Some(m) => Some(Fingerprint::from_metadata(dst, m).map_err(io_err(dst))?),
        None => None,
    };
    if let Some(m) = &dst_meta {
        if m.dev() == src_meta.dev() && m.ino() == src_meta.ino() {
            return Err(ReplaceError::SameFile(dst.to_path_buf()));
        }
        if !m.file_type().is_file() {
            return Err(ReplaceError::DstNotRegular(
                dst.to_path_buf(),
                kind_name(m.file_type()),
            ));
        }
        if m.nlink() > 1 {
            return Err(ReplaceError::DstHardlinked(dst.to_path_buf()));
        }
    }
    if let Some(expected) = opts.expect_dst
        && expected != dst_fp.as_ref()
    {
        return Err(ReplaceError::DestinationChanged(dst.to_path_buf()));
    }

    let dir = match dst.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    create_parents(dir).map_err(io_err(dir))?;

    let mut tmp = Builder::new()
        .prefix(TMP_PREFIX)
        .rand_bytes(8)
        .tempfile_in(dir)
        .map_err(io_err(dir))?;

    // Open through O_NOFOLLOW and make sure it is still the file we statted.
    let (mut input, in_meta) = open_regular(src).map_err(io_err(src))?;
    if in_meta.dev() != src_meta.dev() || in_meta.ino() != src_meta.ino() {
        return Err(ReplaceError::SourceChanged(src.to_path_buf()));
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = read_full(&mut input, &mut buf).map_err(io_err(src))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        tmp.as_file_mut()
            .write_all(&buf[..n])
            .map_err(io_err(tmp.path()))?;
    }

    let src_mode = src_meta.mode() & 0o777;
    let mode = match (opts.mode, &dst_meta) {
        (Some(m), _) => m & 0o777,
        (None, Some(m)) => merged_mode(m.mode(), src_mode),
        (None, None) => new_file_mode(src_mode, opts.sensitive),
    };
    tmp.as_file()
        .set_permissions(Permissions::from_mode(mode))
        .map_err(io_err(tmp.path()))?;
    tmp.as_file().sync_all().map_err(io_err(tmp.path()))?;

    after_copy();

    // Re-check the source and destination right before the rename.
    let now_src = Fingerprint::capture(src).map_err(io_err(src))?;
    if now_src != *opts.expect_src.unwrap_or(&src_fp) {
        return Err(ReplaceError::SourceChanged(src.to_path_buf()));
    }
    let now_dst = Fingerprint::capture(dst).map_err(io_err(dst))?;
    let unchanged = match &dst_fp {
        Some(fp) => now_dst == *fp,
        None => now_dst.is_missing(),
    };
    if !unchanged {
        return Err(ReplaceError::DestinationChanged(dst.to_path_buf()));
    }

    tmp.persist(dst).map_err(|e| io_err(dst)(e.error))?;
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(hasher.finalize())
}

/// Atomically write `bytes` to `dst` (temp file + rename), creating parents.
/// Unlike [`replace_file`] this is for doti's own state files.
pub fn write_atomic(dst: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let dir = match dst.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir)?;
    let mut tmp = Builder::new()
        .prefix(TMP_PREFIX)
        .rand_bytes(8)
        .tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file()
        .set_permissions(Permissions::from_mode(mode & 0o777))?;
    tmp.as_file().sync_all()?;
    tmp.persist(dst).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;
    use std::os::unix::fs::symlink;

    fn mode_of(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn no_temp_files(dir: &Path) {
        let leftovers: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(TMP_PREFIX))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    }

    fn setup(src: &str, dst: Option<&str>) -> (Fixture, PathBuf, PathBuf) {
        let mut fx = Fixture::new().repo("f", src);
        if let Some(d) = dst {
            fx = fx.system("f", d);
        }
        let env = fx.env();
        let (s, d) = (env.repo_home.join("f"), env.home.join("f"));
        (fx, s, d)
    }

    #[test]
    fn copies_content_and_returns_hash_of_bytes_written() {
        let (_fx, s, d) = setup("hello", None);
        let h = replace_file(&s, &d, &ReplaceOpts::default()).unwrap();
        assert_eq!(fs::read(&d).unwrap(), b"hello");
        assert_eq!(h, blake3::hash(b"hello"));
    }

    #[test]
    fn h1_existing_mode_is_kept_0600_stays_0600() {
        let (fx, s, d) = setup("new", Some("old"));
        fs::set_permissions(&s, Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&d, Permissions::from_mode(0o600)).unwrap();
        replace_file(&s, &d, &ReplaceOpts::default()).unwrap();
        assert_eq!(mode_of(&d), 0o600);
        assert_eq!(fs::read(&d).unwrap(), b"new");
        no_temp_files(fx.env().home.as_path());
    }

    #[test]
    fn exec_bits_follow_source_but_only_where_readable() {
        assert_eq!(merged_mode(0o600, 0o755), 0o700);
        assert_eq!(merged_mode(0o644, 0o755), 0o755);
        assert_eq!(merged_mode(0o640, 0o750), 0o750);
        assert_eq!(merged_mode(0o600, 0o644), 0o600);
        assert_eq!(merged_mode(0o755, 0o644), 0o644);
        assert_eq!(merged_mode(0o070, 0o700), 0o070 | 0o010);
        assert_eq!(merged_mode(0o4755, 0o755), 0o755, "setuid is never carried");
        let (_fx, s, d) = setup("x", Some("y"));
        fs::set_permissions(&s, Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&d, Permissions::from_mode(0o600)).unwrap();
        replace_file(&s, &d, &ReplaceOpts::default()).unwrap();
        assert_eq!(mode_of(&d), 0o700);
    }

    #[test]
    fn new_destination_takes_source_mode_masked_to_0777() {
        let (_fx, s, d) = setup("x", None);
        fs::set_permissions(&s, Permissions::from_mode(0o4755)).unwrap();
        replace_file(&s, &d, &ReplaceOpts::default()).unwrap();
        assert_eq!(mode_of(&d), 0o755);
    }

    #[test]
    fn sensitive_new_destination_is_private() {
        let (_fx, s, d) = setup("x", None);
        fs::set_permissions(&s, Permissions::from_mode(0o644)).unwrap();
        let o = ReplaceOpts {
            sensitive: true,
            ..Default::default()
        };
        replace_file(&s, &d, &o).unwrap();
        assert_eq!(mode_of(&d), 0o600);
        fs::remove_file(&d).unwrap();
        fs::set_permissions(&s, Permissions::from_mode(0o755)).unwrap();
        replace_file(&s, &d, &o).unwrap();
        assert_eq!(mode_of(&d), 0o700);
    }

    #[test]
    fn sensitive_does_not_tighten_an_existing_destination() {
        let (_fx, s, d) = setup("x", Some("y"));
        fs::set_permissions(&d, Permissions::from_mode(0o644)).unwrap();
        let o = ReplaceOpts {
            sensitive: true,
            ..Default::default()
        };
        replace_file(&s, &d, &o).unwrap();
        assert_eq!(mode_of(&d), 0o644);
    }

    #[test]
    fn sensitive_path_table() {
        let p = |s: &str| is_sensitive_path(&RelPath::new(s).unwrap());
        for yes in [
            ".ssh/config",
            ".gnupg/gpg.conf",
            ".aws/config",
            ".kube/config",
            ".docker/config.json",
            ".password-store/x.gpg",
            ".netrc",
            ".authinfo",
            ".pgpass",
            ".git-credentials",
            ".npmrc",
            ".pypirc",
            "x/credentials",
            "deep/dir/.npmrc",
        ] {
            assert!(p(yes), "{yes}");
        }
        for no in [
            ".bashrc",
            ".config/ssh/config",
            "ssh/config",
            ".sshrc",
            ".ssh",
        ] {
            assert!(!p(no), "{no}");
        }
    }

    #[test]
    fn mode_override_is_exact() {
        let (_fx, s, d) = setup("x", Some("y"));
        let o = ReplaceOpts {
            mode: Some(0o640),
            ..Default::default()
        };
        replace_file(&s, &d, &o).unwrap();
        assert_eq!(mode_of(&d), 0o640);
    }

    #[test]
    fn h1_refuses_to_write_through_a_symlink_and_leaves_target_alone() {
        let fx = Fixture::new()
            .repo("f", "new")
            .system("real", "precious")
            .symlink("f", "real");
        let env = fx.env();
        let err = replace_file(
            &env.repo_home.join("f"),
            &env.home.join("f"),
            &Default::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, ReplaceError::DstNotRegular(_, "symlink")),
            "{err}"
        );
        assert_eq!(fs::read(env.home.join("real")).unwrap(), b"precious");
        assert!(
            fs::symlink_metadata(env.home.join("f"))
                .unwrap()
                .is_symlink()
        );
        no_temp_files(&env.home);
    }

    #[test]
    fn h1_dangling_symlink_destination_creates_nothing() {
        let fx = Fixture::new()
            .repo("f", "new")
            .symlink("f", "elsewhere/file");
        let env = fx.env();
        let err = replace_file(
            &env.repo_home.join("f"),
            &env.home.join("f"),
            &Default::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ReplaceError::DstNotRegular(..)));
        assert!(!env.home.join("elsewhere").exists());
    }

    #[test]
    fn h1_same_file_via_symlink_is_refused_and_content_survives() {
        // Applying when the system path is a symlink to the repo file used to empty it.
        let fx = Fixture::new().repo("f", "content");
        let env = fx.env();
        symlink(env.repo_home.join("f"), env.home.join("f")).unwrap();
        let r = replace_file(
            &env.repo_home.join("f"),
            &env.home.join("f"),
            &Default::default(),
        );
        assert!(r.is_err());
        assert_eq!(fs::read(env.repo_home.join("f")).unwrap(), b"content");
    }

    #[test]
    fn h1_same_file_via_hardlink_and_same_path_is_refused() {
        let fx = Fixture::new().repo("f", "content");
        let env = fx.env();
        let (s, d) = (env.repo_home.join("f"), env.home.join("f"));
        fs::hard_link(&s, &d).unwrap();
        assert!(matches!(
            replace_file(&s, &d, &Default::default()),
            Err(ReplaceError::SameFile(_))
        ));
        assert!(matches!(
            replace_file(&s, &s, &Default::default()),
            Err(ReplaceError::SameFile(_))
        ));
        assert_eq!(fs::read(&s).unwrap(), b"content");
    }

    #[test]
    fn hardlinked_destination_is_refused() {
        let (fx, s, d) = setup("new", Some("old"));
        fs::hard_link(&d, fx.env().home.join("other")).unwrap();
        assert!(matches!(
            replace_file(&s, &d, &Default::default()),
            Err(ReplaceError::DstHardlinked(_))
        ));
        assert_eq!(fs::read(&d).unwrap(), b"old");
    }

    #[test]
    fn directory_and_fifo_destinations_are_refused() {
        let fx = Fixture::new()
            .repo("f", "x")
            .system("d/inner", "y")
            .fifo("p");
        let env = fx.env();
        let s = env.repo_home.join("f");
        assert!(matches!(
            replace_file(&s, &env.home.join("d"), &Default::default()),
            Err(ReplaceError::DstNotRegular(_, "directory"))
        ));
        assert!(matches!(
            replace_file(&s, &env.home.join("p"), &Default::default()),
            Err(ReplaceError::DstNotRegular(..))
        ));
    }

    #[test]
    fn source_must_be_regular() {
        let fx = Fixture::new().system("t", "x").symlink("l", "t").fifo("p");
        let env = fx.env();
        let d = env.home.join("out");
        for s in ["l", "p", "."] {
            let r = replace_file(&env.home.join(s), &d, &Default::default());
            assert!(matches!(r, Err(ReplaceError::SrcNotRegular(_))), "{s}");
        }
        assert!(!d.exists());
        no_temp_files(&env.home);
    }

    #[test]
    fn m2_fifo_source_does_not_hang() {
        let fx = Fixture::new().fifo("p");
        let env = fx.env();
        assert!(
            replace_file(
                &env.home.join("p"),
                &env.home.join("o"),
                &Default::default()
            )
            .is_err()
        );
    }

    #[test]
    fn atomic_failure_after_copy_leaves_no_temp_file_and_dst_untouched() {
        let (fx, s, d) = setup("new", Some("old"));
        let s2 = s.clone();
        let r = replace_inner(&s, &d, &Default::default(), &mut || {
            fs::write(&s2, "mutated-during-copy").unwrap();
        });
        assert!(matches!(r, Err(ReplaceError::SourceChanged(_))), "{r:?}");
        assert_eq!(fs::read(&d).unwrap(), b"old");
        no_temp_files(&fx.env().home);
    }

    #[test]
    fn m4_destination_changed_between_plan_and_rename_is_detected() {
        let (fx, s, d) = setup("new", Some("old"));
        let d2 = d.clone();
        let fp = Fingerprint::capture(&d).unwrap();
        let o = ReplaceOpts {
            expect_dst: Some(Some(&fp)),
            ..Default::default()
        };
        let r = replace_inner(&s, &d, &o, &mut || {
            fs::write(&d2, "edited by user!").unwrap()
        });
        assert!(
            matches!(r, Err(ReplaceError::DestinationChanged(_))),
            "{r:?}"
        );
        assert_eq!(fs::read(&d).unwrap(), b"edited by user!");
        no_temp_files(&fx.env().home);
    }

    #[test]
    fn m4_expect_src_and_expect_dst_are_enforced() {
        let (fx, s, d) = setup("new", Some("old"));
        let wrong = Fingerprint::missing();
        let o = ReplaceOpts {
            expect_src: Some(&wrong),
            ..Default::default()
        };
        assert!(matches!(
            replace_file(&s, &d, &o),
            Err(ReplaceError::SourceChanged(_))
        ));
        // dst must still be missing, but it exists
        let o = ReplaceOpts {
            expect_dst: Some(None),
            ..Default::default()
        };
        assert!(matches!(
            replace_file(&s, &d, &o),
            Err(ReplaceError::DestinationChanged(_))
        ));
        // must match a fingerprint, but dst is missing
        let o = ReplaceOpts {
            expect_dst: Some(Some(&wrong)),
            ..Default::default()
        };
        let gone = fx.env().home.join("gone");
        assert!(matches!(
            replace_file(&s, &gone, &o),
            Err(ReplaceError::DestinationChanged(_))
        ));
        assert_eq!(fs::read(&d).unwrap(), b"old");
        assert!(!gone.exists());
        no_temp_files(&fx.env().home);
        // and the happy path with correct fingerprints
        let sfp = Fingerprint::capture(&s).unwrap();
        let dfp = Fingerprint::capture(&d).unwrap();
        let o = ReplaceOpts {
            expect_src: Some(&sfp),
            expect_dst: Some(Some(&dfp)),
            ..Default::default()
        };
        replace_file(&s, &d, &o).unwrap();
        assert_eq!(fs::read(&d).unwrap(), b"new");
    }

    #[test]
    fn creates_parent_dirs_with_private_ssh_and_gnupg() {
        let fx = Fixture::new().repo(".ssh/config", "Host *");
        let env = fx.env();
        let d = env.home.join(".ssh/nested/config");
        replace_file(&env.repo_home.join(".ssh/config"), &d, &Default::default()).unwrap();
        assert_eq!(mode_of(&env.home.join(".ssh")), 0o700);
        assert!(d.is_file());
        let d2 = env.home.join(".gnupg/x");
        replace_file(&env.repo_home.join(".ssh/config"), &d2, &Default::default()).unwrap();
        assert_eq!(mode_of(&env.home.join(".gnupg")), 0o700);
        let d3 = env.home.join(".config/app/x");
        replace_file(&env.repo_home.join(".ssh/config"), &d3, &Default::default()).unwrap();
        assert_ne!(mode_of(&env.home.join(".config/app")), 0o700);
    }

    #[test]
    fn parent_that_is_a_file_fails_cleanly() {
        let fx = Fixture::new().repo("f", "x").system("blocker", "file");
        let env = fx.env();
        let r = replace_file(
            &env.repo_home.join("f"),
            &env.home.join("blocker/f"),
            &Default::default(),
        );
        assert!(matches!(r, Err(ReplaceError::Io { .. })));
        no_temp_files(&env.home);
    }

    #[test]
    fn large_multi_chunk_file_is_copied_and_hashed() {
        let big: Vec<u8> = (0..400_000u32).map(|i| (i % 253) as u8).collect();
        let fx = Fixture::new().repo_bytes("big", &big);
        let env = fx.env();
        let h = replace_file(
            &env.repo_home.join("big"),
            &env.home.join("big"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(fs::read(env.home.join("big")).unwrap(), big);
        assert_eq!(h, blake3::hash(&big));
    }

    #[test]
    fn write_atomic_creates_parents_and_replaces() {
        let fx = Fixture::new();
        let p = fx.env().home.join("a/b/c.txt");
        write_atomic(&p, b"one", 0o600).unwrap();
        write_atomic(&p, b"two", 0o600).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(mode_of(&p), 0o600);
        no_temp_files(p.parent().unwrap());
    }
}
