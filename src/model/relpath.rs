//! `RelPath`: a non-empty relative path made only of normal components.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::env::Env;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelPathError {
    Empty,
    Absolute,
    /// `.` or `..` (or a prefix) component.
    NotNormal,
    /// `from_user`: the path is neither under `$HOME` nor under `repo/home`.
    Outside(PathBuf),
    /// `from_user`: the argument names `$HOME` / `repo/home` itself.
    IsRoot,
    Io(String),
}

impl fmt::Display for RelPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RelPathError::Empty => write!(f, "path is empty"),
            RelPathError::Absolute => write!(f, "path must be relative"),
            RelPathError::NotNormal => write!(f, "path must not contain `.` or `..` components"),
            RelPathError::Outside(p) => write!(
                f,
                "{} is neither under $HOME nor under the repo's home/ directory",
                p.display()
            ),
            RelPathError::IsRoot => write!(f, "path names the root itself, not a file below it"),
            RelPathError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RelPathError {}

/// Relative path below `$HOME` (equivalently below `repo/home`).
///
/// `Ord` is component-wise, so `git`, `git/config`, `git-cliff` sort with all
/// descendants of `git` directly after `git` (audit H5).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RelPath(PathBuf);

impl RelPath {
    /// Validate and normalise (`a//b/` becomes `a/b`).
    pub fn new(path: impl AsRef<Path>) -> Result<RelPath, RelPathError> {
        let path = path.as_ref();
        if path.has_root() {
            return Err(RelPathError::Absolute);
        }
        let mut out = PathBuf::new();
        for c in path.components() {
            match c {
                Component::Normal(n) => out.push(n),
                _ => return Err(RelPathError::NotNormal),
            }
        }
        if out.as_os_str().is_empty() {
            return Err(RelPathError::Empty);
        }
        Ok(RelPath(out))
    }

    /// Resolve a command-line argument: `~`/`~/…` expand to `$HOME`, relative
    /// arguments are taken against `cwd`; the leaf is not resolved (a symlink
    /// stays a symlink) but its parent is canonicalised. The result must lie
    /// under `repo/home` or `$HOME` (checked in that order, so a repo that
    /// lives inside `$HOME` is read as its mirror).
    pub fn from_user(env: &Env, cwd: &Path, arg: &OsStr) -> Result<RelPath, RelPathError> {
        use std::os::unix::ffi::OsStrExt;
        let bytes = arg.as_bytes();
        let full = if bytes == b"~" {
            env.home.clone()
        } else if let Some(rest) = bytes.strip_prefix(b"~/") {
            env.home.join(OsStr::from_bytes(rest))
        } else {
            cwd.join(arg)
        };
        let resolved = resolve_leaf_unfollowed(&full)?;
        for root in [&env.repo_home, &env.home] {
            if let Ok(rest) = resolved.strip_prefix(root) {
                return if rest.as_os_str().is_empty() {
                    Err(RelPathError::IsRoot)
                } else {
                    RelPath::new(rest)
                };
            }
        }
        Err(RelPathError::Outside(resolved))
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }

    pub fn parent(&self) -> Option<RelPath> {
        match self.0.parent() {
            Some(p) if !p.as_os_str().is_empty() => Some(RelPath(p.to_path_buf())),
            _ => None,
        }
    }

    pub fn join(&self, child: impl AsRef<Path>) -> Result<RelPath, RelPathError> {
        let child = RelPath::new(child)?;
        Ok(RelPath(self.0.join(child.0)))
    }

    /// Component-wise prefix test (`a/b` starts with `a`, `ab` does not).
    pub fn starts_with(&self, base: &RelPath) -> bool {
        self.0.starts_with(&base.0)
    }

    /// `self` relative to `base` (`None` if `base` is not a proper ancestor).
    pub fn strip_prefix(&self, base: &RelPath) -> Option<RelPath> {
        self.0
            .strip_prefix(&base.0)
            .ok()
            .and_then(|p| RelPath::new(p).ok())
    }

    /// Number of components (`.bashrc` is 1).
    pub fn depth(&self) -> usize {
        self.0.components().count()
    }

    pub fn file_name(&self) -> &OsStr {
        // Non-empty and normal-only, so a final component always exists.
        self.0.file_name().unwrap_or_else(|| self.0.as_os_str())
    }

    /// Proper ancestors, nearest first (`a/b/c` yields `a/b`, `a`).
    pub fn ancestors(&self) -> impl Iterator<Item = RelPath> + '_ {
        self.0
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| RelPath(p.to_path_buf()))
    }

    /// `true` if any component equals `name`.
    pub fn has_component(&self, name: &str) -> bool {
        self.0.components().any(|c| c.as_os_str() == name)
    }

    /// UTF-8 view, `None` for non-UTF-8 names.
    pub fn to_str(&self) -> Option<&str> {
        self.0.to_str()
    }

    /// Lossy rendering for the UI only; never use it to build paths.
    pub fn display(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

/// Canonicalise the parent of `path` (or its nearest existing ancestor) and
/// re-append the remainder, leaving the final component unresolved.
fn resolve_leaf_unfollowed(path: &Path) -> Result<PathBuf, RelPathError> {
    let io = |e: std::io::Error| RelPathError::Io(e.to_string());
    let Some(name) = path.file_name() else {
        // ends in `..` or is the root: resolve completely
        return std::fs::canonicalize(path).map_err(io);
    };
    let mut tail = vec![name.to_os_string()];
    let mut dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let base = loop {
        match std::fs::canonicalize(&dir) {
            Ok(c) => break c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match dir.file_name() {
                    Some(n) => tail.push(n.to_os_string()),
                    None => return Err(RelPathError::NotNormal),
                }
                if !dir.pop() {
                    return Err(RelPathError::NotNormal);
                }
            }
            Err(e) => return Err(io(e)),
        }
    };
    let mut out = base;
    for part in tail.iter().rev() {
        out.push(part);
    }
    Ok(out)
}

impl Ord for RelPath {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.components().cmp(other.0.components())
    }
}

impl PartialOrd for RelPath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl AsRef<Path> for RelPath {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RelPath({:?})", self.0)
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;
    use std::collections::BTreeSet;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    #[test]
    fn constructor_validates() {
        assert_eq!(RelPath::new(""), Err(RelPathError::Empty));
        assert_eq!(RelPath::new("/a"), Err(RelPathError::Absolute));
        assert_eq!(RelPath::new("../a"), Err(RelPathError::NotNormal));
        assert_eq!(RelPath::new("a/../b"), Err(RelPathError::NotNormal));
        assert_eq!(RelPath::new("./a"), Err(RelPathError::NotNormal));
        assert_eq!(RelPath::new("a//b/").unwrap().as_path(), Path::new("a/b"));
    }

    #[test]
    fn h5_sibling_order_is_component_wise() {
        let set: BTreeSet<RelPath> = [
            ".config/git-cliff/cliff.toml",
            ".config/git/config",
            ".config/git",
            ".config/git-cliff",
            ".config/git.bak",
            ".config/git b",
            ".config/nvim",
            ".config/nvim-old",
            ".config/nvim/init.lua",
        ]
        .iter()
        .map(|s| rp(s))
        .collect();
        let got: Vec<String> = set.iter().map(RelPath::display).collect();
        assert_eq!(
            got,
            [
                ".config/git",
                ".config/git/config",
                ".config/git b",
                ".config/git-cliff",
                ".config/git-cliff/cliff.toml",
                ".config/git.bak",
                ".config/nvim",
                ".config/nvim/init.lua",
                ".config/nvim-old",
            ]
        );
    }

    #[test]
    fn h5_descendants_are_contiguous_after_their_dir() {
        let set: BTreeSet<RelPath> = ["a", "a/b", "a/b/c", "a-b", "a b", "a.c", "ab/x"]
            .iter()
            .map(|s| rp(s))
            .collect();
        let dir = rp("a");
        let under: Vec<_> = set
            .range(dir.clone()..)
            .take_while(|p| p.starts_with(&dir))
            .map(RelPath::display)
            .collect();
        assert_eq!(under, ["a", "a/b", "a/b/c"]);
    }

    #[test]
    fn starts_with_is_by_component() {
        assert!(rp("a/b").starts_with(&rp("a")));
        assert!(!rp("ab").starts_with(&rp("a")));
    }

    #[test]
    fn parent_join_depth_file_name_ancestors() {
        let p = rp("a/b/c");
        assert_eq!(p.parent(), Some(rp("a/b")));
        assert_eq!(rp("a").parent(), None);
        assert_eq!(p.depth(), 3);
        assert_eq!(p.file_name(), OsStr::new("c"));
        assert_eq!(p.join("d/e").unwrap(), rp("a/b/c/d/e"));
        assert!(p.join("../x").is_err());
        assert_eq!(p.ancestors().collect::<Vec<_>>(), [rp("a/b"), rp("a")]);
        assert_eq!(p.strip_prefix(&rp("a")), Some(rp("b/c")));
        assert_eq!(p.strip_prefix(&p), None);
        assert!(p.has_component("b"));
    }

    #[test]
    fn non_utf8_names_are_supported() {
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"dir/\xff.conf");
        let p = RelPath::new(name).unwrap();
        assert!(p.to_str().is_none());
        assert!(p.display().contains('\u{fffd}'));
    }

    #[test]
    fn from_user_forms() {
        let fx = Fixture::new().system(".config/app/x.conf", "x");
        let env = fx.env();
        let cwd = env.home.join(".config");
        let f = |s: &str| RelPath::from_user(&env, &cwd, OsStr::new(s));
        let want = rp(".config/app/x.conf");
        assert_eq!(f("app/x.conf").unwrap(), want, "relative to cwd");
        assert_eq!(f("~/.config/app/x.conf").unwrap(), want, "tilde");
        assert_eq!(
            f(env.home.join(".config/app/x.conf").to_str().unwrap()).unwrap(),
            want
        );
        assert_eq!(
            f(env.repo_home.join(".config/app/x.conf").to_str().unwrap()).unwrap(),
            want,
            "repo mirror"
        );
        assert_eq!(f("../.config/./app/x.conf").unwrap(), want, "dots resolved");
        // a path that does not exist yet (apply to Absent)
        assert_eq!(f("~/.config/new/dir/f").unwrap(), rp(".config/new/dir/f"));
    }

    #[test]
    fn from_user_rejects_outside_and_roots_and_has_no_home_relative_reading() {
        let fx = Fixture::new();
        let env = fx.env();
        let cwd = env.home.clone();
        let f = |s: &str| RelPath::from_user(&env, &cwd, OsStr::new(s));
        assert!(matches!(f("/etc/passwd"), Err(RelPathError::Outside(_))));
        assert!(matches!(f("~"), Err(RelPathError::IsRoot)));
        assert!(matches!(f("~/.."), Err(RelPathError::Outside(_))));
        // cwd outside home: a bare name is NOT reinterpreted as home-relative
        let outside = env.home.parent().unwrap().to_path_buf();
        assert!(matches!(
            RelPath::from_user(&env, &outside, OsStr::new(".bashrc")),
            Err(RelPathError::Outside(_))
        ));
    }

    #[test]
    fn from_user_keeps_leaf_symlink_but_resolves_parent_symlink() {
        let fx = Fixture::new()
            .system("real/f", "x")
            .symlink(".link", "real/f")
            .symlink("alias", "real");
        let env = fx.env();
        let f = |s: &str| RelPath::from_user(&env, &env.home, OsStr::new(s));
        assert_eq!(f(".link").unwrap(), rp(".link"));
        assert_eq!(f("alias/f").unwrap(), rp("real/f"));
    }
}
