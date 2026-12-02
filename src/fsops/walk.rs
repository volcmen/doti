//! Walking the untracked side of `$HOME`: one level at a time or bounded recursion.
//! Symlinks are never followed.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};

use crate::env::Env;
use crate::model::relpath::RelPath;

/// Always-applied ignore globs (user patterns are appended).
pub const BUILTIN_IGNORES: &[&str] = &[
    ".git",
    "**/.git",
    ".cache",
    ".local/share/Trash",
    ".local/share/Steam",
    ".local/state/doti",
    "**/node_modules",
    ".cargo/registry",
    ".cargo/git",
    ".rustup",
    ".npm",
    ".bun/install",
    "**/__pycache__",
    ".mozilla/firefox/*/cache2",
    ".var/app/*/cache",
    ".Trash",
    ".local/share/containers",
    ".local/share/docker",
    ".local/share/flatpak",
    ".vscode*/extensions",
    ".gradle",
    ".m2",
];

#[derive(Debug)]
pub enum WalkError {
    /// More than `limit` files (`untracked.max_add_files`).
    TooManyFiles {
        limit: usize,
    },
    Cancelled,
    /// The directory (or one of its ancestors) is not a real directory.
    NotADirectory(PathBuf),
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for WalkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WalkError::TooManyFiles { limit } => write!(
                f,
                "found more than {limit} files; refusing (raise untracked.max_add_files or add a narrower path)"
            ),
            WalkError::Cancelled => write!(f, "cancelled"),
            WalkError::NotADirectory(p) => write!(
                f,
                "{} is not a plain directory (symlinks are not followed)",
                p.display()
            ),
            WalkError::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for WalkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WalkError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Glob set with `literal_separator(true)`; an entry is ignored when it or
/// any ancestor matches. Patterns match the home-relative path.
#[derive(Clone, Debug)]
pub struct IgnoreSet {
    set: GlobSet,
}

impl IgnoreSet {
    pub fn new(user: &[String]) -> Result<IgnoreSet> {
        let mut b = GlobSetBuilder::new();
        for pat in BUILTIN_IGNORES
            .iter()
            .copied()
            .chain(user.iter().map(String::as_str))
        {
            let glob: Glob = GlobBuilder::new(pat)
                .literal_separator(true)
                .build()
                .map_err(|e| anyhow::anyhow!("invalid ignore pattern {pat:?}: {e}"))?;
            b.add(glob);
        }
        Ok(IgnoreSet { set: b.build()? })
    }

    pub fn builtin() -> IgnoreSet {
        // Built-in patterns are constants covered by tests; this cannot fail.
        IgnoreSet::new(&[]).unwrap_or_else(|_| IgnoreSet {
            set: GlobSet::empty(),
        })
    }

    pub fn is_ignored(&self, rel: &RelPath) -> bool {
        rel.as_path()
            .ancestors()
            .filter(|p| !p.as_os_str().is_empty())
            .any(|p| self.set.is_match(p))
    }

    /// Like [`is_ignored`](Self::is_ignored) but only for the parts of `rel`
    /// strictly below `base`: the explicitly named directory (and everything
    /// above it) is exempt, patterns still apply to what lies beneath.
    pub fn is_ignored_below(&self, rel: &RelPath, base: &RelPath) -> bool {
        let depth = base.as_path().components().count();
        rel.as_path()
            .ancestors()
            .filter(|p| p.components().count() > depth)
            .any(|p| self.set.is_match(p))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildKind {
    Dir,
    File {
        len: u64,
    },
    /// Listed so the user sees it; never descended into, never addable.
    Symlink,
    /// Could not be inspected.
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Child {
    pub rel: RelPath,
    pub kind: ChildKind,
}

/// Paths that must never be listed: the repo root and the doti state dir,
/// recognised by `(dev, ino)` rather than by path.
struct Excluded(Vec<(u64, u64)>);

impl Excluded {
    fn new(env: &Env) -> Excluded {
        let ids = [&env.repo, &env.state_dir]
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .map(|m| (m.dev(), m.ino()))
            .collect();
        Excluded(ids)
    }

    fn contains(&self, m: &fs::Metadata) -> bool {
        self.0.contains(&(m.dev(), m.ino()))
    }
}

/// Every component of `rel` below `$HOME` must be a real directory.
fn ensure_real_dir(env: &Env, rel: &RelPath) -> Result<PathBuf, WalkError> {
    let mut cur = env.home.clone();
    for c in rel.as_path().components() {
        cur.push(c);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(WalkError::NotADirectory(cur)),
            Err(source) => return Err(WalkError::Io { path: cur, source }),
        }
    }
    Ok(cur)
}

/// One level of `dir` (`None` = `$HOME`), sorted. At the top level only
/// dot-entries are returned unless `show_all`. Excluded: tracked files, ignored
/// entries, the repo root, the state dir, sockets/FIFOs/devices.
pub fn list_dir(
    env: &Env,
    ignore: &IgnoreSet,
    tracked: &BTreeSet<RelPath>,
    dir: Option<&RelPath>,
    show_all: bool,
) -> Result<Vec<Child>, WalkError> {
    let abs = match dir {
        None => env.home.clone(),
        Some(d) => ensure_real_dir(env, d)?,
    };
    let excluded = Excluded::new(env);
    let rd = fs::read_dir(&abs).map_err(|source| WalkError::Io {
        path: abs.clone(),
        source,
    })?;
    let mut out = Vec::new();
    for item in rd {
        let Ok(item) = item else {
            continue; // an entry that vanished mid-listing; nothing to show
        };
        let name = item.file_name();
        if dir.is_none() && !show_all && !name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let rel_path = match dir {
            Some(d) => d.as_path().join(&name),
            None => PathBuf::from(&name),
        };
        let Ok(rel) = RelPath::new(&rel_path) else {
            continue;
        };
        if ignore.is_ignored(&rel) || tracked.contains(&rel) {
            continue;
        }
        let kind = match fs::symlink_metadata(item.path()) {
            Err(_) => ChildKind::Unreadable,
            Ok(m) => {
                let ft = m.file_type();
                if excluded.contains(&m) {
                    continue;
                } else if ft.is_symlink() {
                    ChildKind::Symlink
                } else if ft.is_dir() {
                    ChildKind::Dir
                } else if ft.is_file() {
                    ChildKind::File { len: m.len() }
                } else {
                    continue;
                }
            }
        };
        out.push(Child { rel, kind });
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Collected {
    pub files: Vec<RelPath>,
    /// Entries that could not be read and were skipped.
    pub skipped: usize,
}

/// Recursive listing of regular files under `dir` with the same exclusions as
/// [`list_dir`]. The starting directory itself bypasses the ignore list (an
/// explicit target); everything beneath it does not. Symlinks are never
/// followed. Fails when more than `max_files` files are found.
pub fn collect_files(
    env: &Env,
    ignore: &IgnoreSet,
    tracked: &BTreeSet<RelPath>,
    dir: &RelPath,
    max_files: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Collected, WalkError> {
    let start = ensure_real_dir(env, dir)?;
    let excluded = Excluded::new(env);
    let mut out = Collected::default();
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut stack = vec![(start, dir.clone())];
    while let Some((abs, rel)) = stack.pop() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(WalkError::Cancelled);
        }
        match fs::symlink_metadata(&abs) {
            Ok(m) => {
                if excluded.contains(&m) || !seen.insert((m.dev(), m.ino())) {
                    continue;
                }
            }
            Err(_) => {
                out.skipped += 1;
                continue;
            }
        }
        let Ok(rd) = fs::read_dir(&abs) else {
            out.skipped += 1;
            continue;
        };
        for item in rd {
            let Ok(item) = item else {
                out.skipped += 1;
                continue;
            };
            let Ok(child_rel) = RelPath::new(rel.as_path().join(item.file_name())) else {
                continue;
            };
            if ignore.is_ignored_below(&child_rel, dir) {
                continue;
            }
            let Ok(m) = fs::symlink_metadata(item.path()) else {
                out.skipped += 1;
                continue;
            };
            let ft = m.file_type();
            if ft.is_dir() {
                stack.push((item.path(), child_rel));
            } else if ft.is_file()
                && !tracked.contains(&child_rel)
                && child_rel.file_name() != ".gitkeep"
            {
                out.files.push(child_rel);
                if out.files.len() > max_files {
                    return Err(WalkError::TooManyFiles { limit: max_files });
                }
            }
        }
    }
    out.files.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicBool;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    fn names(v: &[Child]) -> Vec<String> {
        v.iter().map(|c| c.rel.display()).collect()
    }

    fn no_tracked() -> BTreeSet<RelPath> {
        BTreeSet::new()
    }

    fn list(fx: &Fixture, dir: Option<&str>, all: bool) -> Vec<Child> {
        let d = dir.map(rp);
        list_dir(
            &fx.env(),
            &IgnoreSet::builtin(),
            &no_tracked(),
            d.as_ref(),
            all,
        )
        .unwrap()
    }

    #[test]
    fn builtin_patterns_all_compile_and_match_expectations() {
        let ig = IgnoreSet::builtin();
        for yes in [
            ".git",
            "a/b/.git",
            ".cache",
            ".cache/x/y",
            ".local/share/Trash/files",
            ".local/state/doti/repos",
            "proj/node_modules/x",
            "proj/sub/__pycache__/a.pyc",
            ".cargo/registry/index",
            ".mozilla/firefox/abc.default/cache2/entries",
            ".var/app/org.x.Y/cache/z",
            ".vscode/extensions/ext/a",
            ".vscode-oss/extensions",
            ".gradle/caches",
            ".m2/repository",
            ".local/share/flatpak/app",
            ".local/share/containers/storage",
        ] {
            assert!(ig.is_ignored(&rp(yes)), "{yes}");
        }
        for no in [
            ".config/git/config",
            ".bashrc",
            ".local/share/applications/x.desktop",
            ".mozilla/firefox/profiles.ini",
            ".cargo/config.toml",
            "gitignore",
            ".gitconfig",
            ".vscode/settings.json",
        ] {
            assert!(!ig.is_ignored(&rp(no)), "{no}");
        }
    }

    #[test]
    fn literal_separator_star_does_not_cross_directories() {
        let ig = IgnoreSet::new(&["*.log".to_string()]).unwrap();
        assert!(ig.is_ignored(&rp("a.log")));
        assert!(
            !ig.is_ignored(&rp("d/a.log")),
            "`*` must not match across `/`"
        );
        let ig = IgnoreSet::new(&["**/*.log".to_string()]).unwrap();
        assert!(ig.is_ignored(&rp("d/e/a.log")));
        assert!(IgnoreSet::new(&["[".to_string()]).is_err());
    }

    #[test]
    fn m5_top_level_home_dotfiles_are_listed_and_only_dot_entries_unless_show_all() {
        let fx = Fixture::new()
            .system(".bashrc", "x")
            .system("Documents/a", "x")
            .system(".config/a", "x");
        assert_eq!(names(&list(&fx, None, false)), [".bashrc", ".config"]);
        assert_eq!(
            names(&list(&fx, None, true)),
            [".bashrc", ".config", "Documents"]
        );
        // not restricted below the top level
        assert_eq!(names(&list(&fx, Some("Documents"), false)), ["Documents/a"]);
    }

    #[test]
    fn listing_is_one_level_sorted_and_typed() {
        let fx = Fixture::new()
            .system(".config/b", "12345")
            .system(".config/a/deep", "x")
            .system(".config/git-cliff/x", "x")
            .system(".config/git/x", "x");
        let got = list(&fx, Some(".config"), false);
        assert_eq!(
            names(&got),
            [".config/a", ".config/b", ".config/git", ".config/git-cliff"]
        );
        assert_eq!(got[0].kind, ChildKind::Dir);
        assert_eq!(got[1].kind, ChildKind::File { len: 5 });
    }

    #[test]
    fn tracked_and_ignored_entries_are_excluded() {
        let fx = Fixture::new()
            .system(".config/keep", "x")
            .system(".config/tracked", "x")
            .system(".cache/x", "x")
            .system(".git/HEAD", "x");
        let tracked: BTreeSet<_> = [rp(".config/tracked")].into_iter().collect();
        let got = list_dir(
            &fx.env(),
            &IgnoreSet::builtin(),
            &tracked,
            Some(&rp(".config")),
            false,
        )
        .unwrap();
        assert_eq!(names(&got), [".config/keep"]);
        let top = list(&fx, None, false);
        assert_eq!(names(&top), [".config"]);
    }

    #[test]
    fn user_ignore_patterns_are_appended() {
        let fx = Fixture::new()
            .system(".config/a.bak", "x")
            .system(".config/b", "x");
        let ig = IgnoreSet::new(&[".config/*.bak".to_string()]).unwrap();
        let got = list_dir(&fx.env(), &ig, &no_tracked(), Some(&rp(".config")), false).unwrap();
        assert_eq!(names(&got), [".config/b"]);
    }

    #[test]
    fn h6_symlinks_are_listed_but_never_descended() {
        let fx = Fixture::new()
            .system("real/f", "x")
            .symlink(".link", "real")
            .symlink(".self", ".");
        let got = list(&fx, None, false);
        assert_eq!(
            got.iter()
                .map(|c| (c.rel.display(), c.kind.clone()))
                .collect::<Vec<_>>(),
            [
                (".link".into(), ChildKind::Symlink),
                (".self".into(), ChildKind::Symlink)
            ]
        );
        let err = list_dir(
            &fx.env(),
            &IgnoreSet::builtin(),
            &no_tracked(),
            Some(&rp(".link")),
            false,
        );
        assert!(matches!(err, Err(WalkError::NotADirectory(_))));
        let err = list_dir(
            &fx.env(),
            &IgnoreSet::builtin(),
            &no_tracked(),
            Some(&rp(".self/real")),
            false,
        );
        assert!(
            matches!(err, Err(WalkError::NotADirectory(_))),
            "ancestor symlink must also be refused"
        );
    }

    #[test]
    fn h6_symlink_cycle_terminates_in_collect_files() {
        // Two `-> .` links in an otherwise empty directory hung the old walker.
        let fx = Fixture::new()
            .system("loop/real", "x")
            .symlink("loop/a", ".")
            .symlink("loop/b", "..");
        let env = fx.env();
        symlink(&env.home, env.home.join("loop/c")).unwrap();
        let got = collect_files(
            &env,
            &IgnoreSet::builtin(),
            &no_tracked(),
            &rp("loop"),
            100,
            None,
        )
        .unwrap();
        assert_eq!(names_of(&got.files), ["loop/real"]);
    }

    fn names_of(v: &[RelPath]) -> Vec<String> {
        v.iter().map(RelPath::display).collect()
    }

    #[test]
    fn h6_repo_inside_home_is_not_listed_or_collected() {
        let fx = Fixture::new_repo_in_home(".config/dotfiles")
            .system(".config/other", "x")
            .repo(".bashrc", "x");
        let env = fx.env();
        assert!(env.repo.starts_with(&env.home));
        let got = list_dir(
            &env,
            &IgnoreSet::builtin(),
            &no_tracked(),
            Some(&rp(".config")),
            false,
        )
        .unwrap();
        assert_eq!(names(&got), [".config/other"]);
        // collecting the parent never descends into the repo either
        let col = collect_files(
            &env,
            &IgnoreSet::builtin(),
            &no_tracked(),
            &rp(".config"),
            100,
            None,
        )
        .unwrap();
        assert_eq!(names_of(&col.files), [".config/other"]);
        // even when asked directly
        let direct = collect_files(
            &env,
            &IgnoreSet::builtin(),
            &no_tracked(),
            &rp(".config/dotfiles"),
            100,
            None,
        )
        .unwrap();
        assert!(direct.files.is_empty());
    }

    #[test]
    fn repo_exclusion_is_by_identity_not_path_spelling() {
        // `env.repo` is spelled through a symlink living outside $HOME, yet the
        // real directory inside $HOME is still recognised by (dev, ino).
        let fx = Fixture::new_repo_in_home(".config/dotfiles");
        let env = fx.env();
        let alias = env.home.parent().unwrap().join("repo-alias");
        symlink(&env.repo, &alias).unwrap();
        let mut env2 = env.clone();
        env2.repo = alias;
        let got = list_dir(
            &env2,
            &IgnoreSet::builtin(),
            &no_tracked(),
            Some(&rp(".config")),
            false,
        )
        .unwrap();
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn state_dir_is_excluded_by_identity() {
        let fx = Fixture::new();
        let env = fx.env();
        // state dir placed inside HOME under a name the builtin globs do not know
        let mut env2 = env.clone();
        env2.state_dir = env.home.join(".mystate/doti");
        fs::create_dir_all(&env2.state_dir).unwrap();
        fs::write(env.home.join(".mystate/other"), "x").unwrap();
        let got = list_dir(
            &env2,
            &IgnoreSet::builtin(),
            &no_tracked(),
            Some(&rp(".mystate")),
            false,
        )
        .unwrap();
        assert_eq!(names(&got), [".mystate/other"]);
    }

    #[test]
    fn fifo_is_excluded_and_never_opened() {
        let fx = Fixture::new().fifo(".fifo").system(".file", "x");
        assert_eq!(names(&list(&fx, None, false)), [".file"]);
        let col = collect_files(
            &fx.env(),
            &IgnoreSet::builtin(),
            &no_tracked(),
            &rp(".nothing"),
            10,
            None,
        );
        assert!(col.is_err());
    }

    #[test]
    fn collect_excludes_fifos_symlinks_tracked_gitkeep_and_ignored() {
        let fx = Fixture::new()
            .system("d/a", "x")
            .system("d/tracked", "x")
            .system("d/.gitkeep", "")
            .system("d/sub/node_modules/x", "x")
            .system("d/sub/ok", "x")
            .symlink("d/l", "a")
            .fifo("d/p");
        let tracked: BTreeSet<_> = [rp("d/tracked")].into_iter().collect();
        let got = collect_files(
            &fx.env(),
            &IgnoreSet::builtin(),
            &tracked,
            &rp("d"),
            100,
            None,
        )
        .unwrap();
        assert_eq!(names_of(&got.files), ["d/a", "d/sub/ok"]);
        assert_eq!(got.skipped, 0);
    }

    #[test]
    fn an_explicitly_named_ignored_directory_is_walked_but_deeper_patterns_still_apply() {
        let fx = Fixture::new()
            .system(".cache/app/data", "x")
            .system(".cache/app/node_modules/dep", "x")
            .system("proj/node_modules/a.js", "x");
        let ig = IgnoreSet::builtin();
        assert!(ig.is_ignored(&rp(".cache")) && ig.is_ignored(&rp("proj/node_modules")));
        let walk = |d: &str| {
            let got = collect_files(&fx.env(), &ig, &no_tracked(), &rp(d), 100, None).unwrap();
            names_of(&got.files)
        };
        assert_eq!(walk(".cache"), [".cache/app/data"]);
        assert_eq!(walk("proj/node_modules"), ["proj/node_modules/a.js"]);
        assert!(!ig.is_ignored_below(&rp("a/b"), &rp("a/b")));
        assert!(ig.is_ignored_below(&rp(".cache/x/node_modules"), &rp(".cache")));
    }

    #[test]
    fn collect_limit_errors_instead_of_truncating() {
        let mut fx = Fixture::new();
        for i in 0..4 {
            fx = fx.system(&format!("d/f{i}"), "x");
        }
        let env = fx.env();
        let r = collect_files(
            &env,
            &IgnoreSet::builtin(),
            &no_tracked(),
            &rp("d"),
            3,
            None,
        );
        assert!(matches!(r, Err(WalkError::TooManyFiles { limit: 3 })));
        assert!(r.unwrap_err().to_string().contains('3'));
        assert!(
            collect_files(
                &env,
                &IgnoreSet::builtin(),
                &no_tracked(),
                &rp("d"),
                4,
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn collect_honours_cancel() {
        let fx = Fixture::new().system("d/a", "x");
        let flag = AtomicBool::new(true);
        let r = collect_files(
            &fx.env(),
            &IgnoreSet::builtin(),
            &no_tracked(),
            &rp("d"),
            10,
            Some(&flag),
        );
        assert!(matches!(r, Err(WalkError::Cancelled)));
    }

    #[test]
    fn unreadable_directory_is_counted_and_skipped_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new()
            .system("d/ok", "x")
            .system("d/locked/inner", "x");
        let env = fx.env();
        fs::set_permissions(env.home.join("d/locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(env.home.join("d/locked")).is_ok(); // root can
        let col = collect_files(
            &env,
            &IgnoreSet::builtin(),
            &no_tracked(),
            &rp("d"),
            10,
            None,
        )
        .unwrap();
        let listing = list_dir(
            &env,
            &IgnoreSet::builtin(),
            &no_tracked(),
            Some(&rp("d")),
            false,
        )
        .unwrap();
        fs::set_permissions(env.home.join("d/locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(listing.len(), 2, "unreadable dir is still listed");
        if !readable {
            assert_eq!(col.skipped, 1);
            assert_eq!(names_of(&col.files), ["d/ok"]);
        }
    }

    #[test]
    fn non_utf8_names_are_listed() {
        use std::os::unix::ffi::OsStrExt;
        let fx = Fixture::new();
        let env = fx.env();
        let path = env.home.join(std::ffi::OsStr::from_bytes(b".caf\xe9"));
        if !crate::testsupport::write_non_utf8_or_skip(&path, b"x") {
            return;
        }
        let got = list(&fx, None, false);
        assert_eq!(got.len(), 1);
        assert!(got[0].rel.to_str().is_none());
    }

    #[test]
    fn listing_a_missing_directory_is_an_error() {
        let fx = Fixture::new();
        let r = list_dir(
            &fx.env(),
            &IgnoreSet::builtin(),
            &no_tracked(),
            Some(&rp("nope")),
            false,
        );
        assert!(matches!(r, Err(WalkError::Io { .. })));
    }
}
