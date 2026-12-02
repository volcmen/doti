//! Scan of every tracked file (everything below `repo/home`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use blake3::Hash;
use walkdir::WalkDir;

use super::relpath::RelPath;
use super::status::{Blocked, Fingerprint, Status, compare};
use super::synced::SyncState;
use crate::env::Env;

/// One tracked file with the fingerprints taken at scan time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub rel: RelPath,
    pub status: Status,
    pub repo: Fingerprint,
    pub system: Fingerprint,
    pub repo_hash: Option<Hash>,
    pub system_hash: Option<Hash>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub synced: usize,
    pub differs: usize,
    pub absent: usize,
    pub blocked: usize,
}

impl Counts {
    pub fn total(&self) -> usize {
        self.synced + self.differs + self.absent + self.blocked
    }
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub entries: BTreeMap<RelPath, Entry>,
    /// Directories or entries that could not be read during the walk.
    pub scan_errors: Vec<(PathBuf, String)>,
}

impl Snapshot {
    pub fn get(&self, rel: &RelPath) -> Option<&Entry> {
        self.entries.get(rel)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn counts(&self) -> Counts {
        let mut c = Counts::default();
        for e in self.entries.values() {
            match e.status {
                Status::Synced => c.synced += 1,
                Status::Differs(_) => c.differs += 1,
                Status::Absent => c.absent += 1,
                Status::Blocked(_) => c.blocked += 1,
            }
        }
        c
    }

    /// `rel` itself (when tracked) and every tracked entry beneath it, in order.
    /// Because `RelPath` orders component-wise the range is contiguous.
    pub fn entries_at_or_under(&self, rel: &RelPath) -> impl Iterator<Item = &Entry> + '_ {
        let rel = rel.clone();
        self.entries
            .range(rel.clone()..)
            .take_while(move |(k, _)| k.starts_with(&rel))
            .map(|(_, e)| e)
    }

    /// Union (deduplicated, ordered) of the entries selected by `targets`,
    /// where each target is a tracked file or a directory.
    pub fn select<'a>(&'a self, targets: &'a [RelPath]) -> BTreeMap<&'a RelPath, &'a Entry> {
        let mut out = BTreeMap::new();
        for t in targets {
            for e in self.entries_at_or_under(t) {
                out.insert(&e.rel, e);
            }
        }
        out
    }
}

/// Scan `repo/home` and compare every file with its system counterpart.
///
/// `.git` components (submodule `.git` files included) and `.gitkeep` files
/// are skipped; `.git` directories are not entered. Symlinks inside the repo
/// are reported `Blocked(RepoNotRegular)` and never followed. `sync` is
/// refreshed for Synced entries whose recorded hash is missing or stale;
/// persist it when `sync.is_dirty()`.
pub fn scan_tracked(env: &Env, sync: &mut SyncState) -> Snapshot {
    let mut snap = Snapshot::default();
    if !env.repo_home.is_dir() {
        return snap;
    }
    let walker = WalkDir::new(&env.repo_home)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".git");
    for item in walker {
        let dent = match item {
            Ok(d) => d,
            Err(e) => {
                let path = e.path().map(PathBuf::from).unwrap_or_default();
                snap.scan_errors.push((path, e.to_string()));
                continue;
            }
        };
        if dent.depth() == 0 || dent.file_type().is_dir() || dent.file_name() == ".gitkeep" {
            continue;
        }
        let Ok(rest) = dent.path().strip_prefix(&env.repo_home) else {
            continue;
        };
        let Ok(rel) = RelPath::new(rest) else {
            continue;
        };
        let cmp = compare(dent.path(), &env.home.join(&rel), sync.get(&rel));
        if cmp.status == Status::Synced
            && let Some(h) = cmp.repo_hash
        {
            sync.record(&rel, h);
        }
        snap.entries.insert(
            rel.clone(),
            Entry {
                rel,
                status: cmp.status,
                repo: cmp.repo,
                system: cmp.system,
                repo_hash: cmp.repo_hash,
                system_hash: cmp.system_hash,
            },
        );
    }
    snap
}

impl Entry {
    pub fn is_blocked(&self) -> Option<&Blocked> {
        match &self.status {
            Status::Blocked(b) => Some(b),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::status::Drift;
    use crate::testsupport::Fixture;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    #[test]
    fn scan_classifies_every_status() {
        let fx = Fixture::new()
            .repo("synced", "a")
            .system("synced", "a")
            .repo("differs", "a")
            .system("differs", "b")
            .repo("absent", "a")
            .repo("blocked", "a")
            .symlink("blocked", "synced");
        let snap = fx.snapshot();
        let c = snap.counts();
        assert_eq!((c.synced, c.differs, c.absent, c.blocked), (1, 1, 1, 1));
        assert_eq!(c.total(), 4);
        assert!(snap.get(&rp("differs")).unwrap().system.kind.is_file());
        assert!(snap.get(&rp("absent")).unwrap().system.is_missing());
        assert!(snap.get(&rp("blocked")).unwrap().is_blocked().is_some());
    }

    #[test]
    fn h5_entries_under_a_directory_are_exactly_its_descendants() {
        let fx = Fixture::new()
            .repo(".config/git/config", "1")
            .repo(".config/git/ignore", "1")
            .repo(".config/git-cliff/cliff.toml", "1")
            .repo(".config/git.bak", "1")
            .repo(".config/git b/x", "1");
        let snap = fx.snapshot();
        let dir = rp(".config/git");
        let got: Vec<String> = snap
            .entries_at_or_under(&dir)
            .map(|e| e.rel.display())
            .collect();
        assert_eq!(got, [".config/git/config", ".config/git/ignore"]);
        let all: Vec<String> = snap.iter().map(|e| e.rel.display()).collect();
        assert_eq!(
            all,
            [
                ".config/git/config",
                ".config/git/ignore",
                ".config/git b/x",
                ".config/git-cliff/cliff.toml",
                ".config/git.bak"
            ]
        );
    }

    #[test]
    fn select_dedups_overlapping_targets() {
        let fx = Fixture::new()
            .repo("d/a", "1")
            .repo("d/b", "1")
            .repo("e", "1");
        let snap = fx.snapshot();
        let t = [rp("d"), rp("d/a"), rp("e"), rp("d")];
        assert_eq!(snap.select(&t).len(), 3);
    }

    #[test]
    fn git_dirs_git_files_and_gitkeep_are_skipped() {
        let fx = Fixture::new()
            .repo("keep/.gitkeep", "")
            .repo(".git/config", "x")
            .repo("sub/.git", "gitdir: ../x")
            .repo("sub/real", "1")
            .repo("deep/.git/objects/ab", "1");
        let snap = fx.snapshot();
        let names: Vec<String> = snap.iter().map(|e| e.rel.display()).collect();
        assert_eq!(names, ["sub/real"]);
    }

    #[test]
    fn git_file_submodule_marker_is_skipped_alone() {
        // submodule checkouts have a `.git` *file*
        let fx = Fixture::new()
            .repo("plugin/.git", "gitdir: ../../.git/modules/p")
            .repo("plugin/a", "1");
        let names: Vec<String> = fx.snapshot().iter().map(|e| e.rel.display()).collect();
        assert_eq!(names, ["plugin/a"]);
    }

    #[test]
    fn repo_symlinks_are_blocked_and_never_followed() {
        let fx = Fixture::new()
            .system("target/x", "1")
            .repo_symlink("link", "/etc")
            .repo_symlink("dirlink", "../home");
        let snap = fx.snapshot();
        assert_eq!(snap.len(), 2);
        assert!(
            snap.iter()
                .all(|e| e.status == Status::Blocked(Blocked::RepoNotRegular))
        );
    }

    #[test]
    fn scan_records_synced_hashes_and_drift_follows_the_record() {
        let fx = Fixture::new().repo("f", "v1").system("f", "v1");
        let env = fx.env();
        let mut sync = SyncState::new();
        let snap = scan_tracked(&env, &mut sync);
        assert_eq!(snap.get(&rp("f")).unwrap().status, Status::Synced);
        assert_eq!(sync.get(&rp("f")), Some(&blake3::hash(b"v1")));
        assert!(sync.is_dirty());

        // system edited afterwards -> SystemChanged
        std::fs::write(env.home.join("f"), "v2").unwrap();
        let snap = scan_tracked(&env, &mut sync);
        assert_eq!(
            snap.get(&rp("f")).unwrap().status,
            Status::Differs(Drift::SystemChanged)
        );
        // repo edited instead -> RepoChanged
        std::fs::write(env.home.join("f"), "v1").unwrap();
        std::fs::write(env.repo_home.join("f"), "v3").unwrap();
        let snap = scan_tracked(&env, &mut sync);
        assert_eq!(
            snap.get(&rp("f")).unwrap().status,
            Status::Differs(Drift::RepoChanged)
        );
        // both edited
        std::fs::write(env.home.join("f"), "v4").unwrap();
        let snap = scan_tracked(&env, &mut sync);
        assert_eq!(
            snap.get(&rp("f")).unwrap().status,
            Status::Differs(Drift::Both)
        );
    }

    #[test]
    fn rescan_of_unchanged_tree_does_not_dirty_the_state() {
        let fx = Fixture::new().repo("f", "v1").system("f", "v1");
        let env = fx.env();
        let mut sync = SyncState::new();
        scan_tracked(&env, &mut sync);
        sync.save(&env).unwrap();
        let mut sync = SyncState::load(&env);
        scan_tracked(&env, &mut sync);
        assert!(!sync.is_dirty());
    }

    #[test]
    fn missing_repo_home_is_an_empty_snapshot() {
        let fx = Fixture::new();
        std::fs::remove_dir_all(&fx.env().repo_home).unwrap();
        assert!(fx.snapshot().is_empty());
    }

    #[test]
    fn non_utf8_repo_names_are_scanned_but_not_recorded() {
        use std::os::unix::ffi::OsStrExt;
        let fx = Fixture::new();
        let env = fx.env();
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9.conf");
        if !crate::testsupport::write_non_utf8_or_skip(&env.repo_home.join(name), b"x") {
            return;
        }
        std::fs::write(env.home.join(name), "x").unwrap();
        let mut sync = SyncState::new();
        let snap = scan_tracked(&env, &mut sync);
        assert_eq!(snap.counts().synced, 1);
        assert!(sync.is_empty());
    }
}
