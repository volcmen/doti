//! Last-synced content hashes, used to tell which side changed.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use blake3::Hash;

use super::relpath::RelPath;
use crate::env::Env;

const VERSION: i64 = 1;

/// For each tracked path, the blake3 of the content at the last moment both
/// sides were known to be identical. Lives in `repo_state_dir/synced.toml`.
///
/// Only UTF-8 paths are recorded. A missing or corrupt file loads as empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncState {
    map: BTreeMap<RelPath, Hash>,
    dirty: bool,
    corrupt: bool,
}

impl SyncState {
    pub fn new() -> SyncState {
        SyncState::default()
    }

    pub fn load(env: &Env) -> SyncState {
        SyncState::load_from(&env.synced_path())
    }

    /// Never fails: unreadable or corrupt content yields an empty state.
    pub fn load_from(path: &Path) -> SyncState {
        let Ok(text) = fs::read_to_string(path) else {
            return SyncState::default();
        };
        let Ok(table) = text.parse::<toml::Table>() else {
            return SyncState {
                corrupt: true,
                ..SyncState::default()
            };
        };
        let mut map = BTreeMap::new();
        if let Some(files) = table.get("files").and_then(|v| v.as_table()) {
            for (k, v) in files {
                let (Some(h), Ok(rel)) = (v.as_str(), RelPath::new(k)) else {
                    continue;
                };
                if let Ok(hash) = Hash::from_hex(h) {
                    map.insert(rel, hash);
                }
            }
        }
        SyncState {
            map,
            dirty: false,
            corrupt: false,
        }
    }

    pub fn get(&self, rel: &RelPath) -> Option<&Hash> {
        self.map.get(rel)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// The file on disk was unparsable when loaded.
    pub fn was_corrupt(&self) -> bool {
        self.corrupt
    }

    /// Something changed since load/last save.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Record `hash` for `rel`. Non-UTF-8 paths are silently not recorded.
    /// Returns `true` if the stored value changed.
    pub fn record(&mut self, rel: &RelPath, hash: Hash) -> bool {
        if rel.to_str().is_none() || self.map.get(rel) == Some(&hash) {
            return false;
        }
        self.map.insert(rel.clone(), hash);
        self.dirty = true;
        true
    }

    pub fn remove(&mut self, rel: &RelPath) -> bool {
        let had = self.map.remove(rel).is_some();
        self.dirty |= had;
        had
    }

    pub fn save(&mut self, env: &Env) -> io::Result<()> {
        env.ensure_state_dir()?;
        self.save_to(&env.synced_path())
    }

    pub fn save_to(&mut self, path: &Path) -> io::Result<()> {
        let mut files = toml::Table::new();
        for (rel, hash) in &self.map {
            if let Some(k) = rel.to_str() {
                files.insert(
                    k.to_string(),
                    toml::Value::String(hash.to_hex().to_string()),
                );
            }
        }
        let mut root = toml::Table::new();
        root.insert("version".into(), toml::Value::Integer(VERSION));
        root.insert("files".into(), toml::Value::Table(files));
        let text = toml::to_string_pretty(&root)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        crate::fsops::replace::write_atomic(path, text.as_bytes(), 0o600)?;
        self.dirty = false;
        self.corrupt = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    #[test]
    fn roundtrip_with_awkward_keys() {
        let fx = Fixture::new();
        let env = fx.env();
        let mut s = SyncState::new();
        let h = blake3::hash(b"x");
        for k in [
            ".bashrc",
            "dir with space/\"quoted\"",
            "uni/é.conf",
            "a.b/c=d",
        ] {
            assert!(s.record(&rp(k), h));
        }
        assert!(s.is_dirty());
        s.save(&env).unwrap();
        assert!(!s.is_dirty());
        let loaded = SyncState::load(&env);
        assert_eq!(loaded.len(), 4);
        assert_eq!(loaded.get(&rp("uni/é.conf")), Some(&h));
        assert!(!loaded.is_dirty());
    }

    #[test]
    fn record_same_value_is_not_dirty_and_remove_works() {
        let mut s = SyncState::new();
        let h = blake3::hash(b"x");
        assert!(s.record(&rp("a"), h));
        s.dirty = false;
        assert!(!s.record(&rp("a"), h));
        assert!(!s.is_dirty());
        assert!(s.record(&rp("a"), blake3::hash(b"y")));
        s.dirty = false;
        assert!(s.remove(&rp("a")));
        assert!(s.is_dirty());
        assert!(!s.remove(&rp("a")));
    }

    #[test]
    fn non_utf8_paths_are_not_recorded() {
        use std::os::unix::ffi::OsStrExt;
        let p = RelPath::new(std::ffi::OsStr::from_bytes(b"x\xff")).unwrap();
        let mut s = SyncState::new();
        assert!(!s.record(&p, blake3::hash(b"x")));
        assert!(s.is_empty());
        assert!(!s.is_dirty());
    }

    #[test]
    fn corrupt_or_missing_file_is_empty_never_fatal() {
        let fx = Fixture::new();
        let env = fx.env();
        assert!(SyncState::load(&env).is_empty());
        env.ensure_state_dir().unwrap();
        std::fs::write(env.synced_path(), "[[[ not toml").unwrap();
        let s = SyncState::load(&env);
        assert!(s.is_empty());
        assert!(s.was_corrupt());
        std::fs::write(
            env.synced_path(),
            "version = 1\n[files]\nok = \"zz\"\n\"../bad\" = \"00\"\n",
        )
        .unwrap();
        assert!(SyncState::load(&env).is_empty());
    }

    #[test]
    fn per_repo_state_is_isolated() {
        // Per-repo state: two repos under the same state dir never share records.
        let a = Fixture::new();
        let b = Fixture::new_sharing_state_with(&a);
        let (ea, eb) = (a.env(), b.env());
        assert_eq!(ea.state_dir, eb.state_dir);
        assert_ne!(ea.repo_state_dir, eb.repo_state_dir);
        let mut sa = SyncState::new();
        sa.record(&rp(".bashrc"), blake3::hash(b"a"));
        sa.save(&ea).unwrap();
        assert!(SyncState::load(&eb).is_empty());
        assert_eq!(SyncState::load(&ea).len(), 1);
    }
}
