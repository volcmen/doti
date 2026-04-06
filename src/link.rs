use std::fs;
use std::path::Path;

use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Repo and system files are identical.
    Synced,
    /// Both exist but content differs.
    Differs,
    /// Exists in repo but not on system.
    Absent,
}

/// Compare repo file against system file.
pub fn check_status(repo_path: &Path, system_path: &Path) -> Status {
    let Ok(s_meta) = fs::metadata(system_path) else {
        return Status::Absent;
    };
    let Ok(r_meta) = fs::metadata(repo_path) else {
        return Status::Differs;
    };

    // Fast path: different sizes means different content
    if r_meta.len() != s_meta.len() {
        return Status::Differs;
    }

    match (fs::read(repo_path), fs::read(system_path)) {
        (Ok(a), Ok(b)) if a == b => Status::Synced,
        _ => Status::Differs,
    }
}

/// Copy repo file → system (apply).
pub fn apply(repo_path: &Path, system_path: &Path) -> Result<()> {
    if let Some(parent) = system_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(repo_path, system_path)?;
    Ok(())
}

/// Copy system file → repo (pull).
pub fn pull(system_path: &Path, repo_path: &Path) -> Result<()> {
    if let Some(parent) = repo_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(system_path, repo_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn tmp() -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("doti_link_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn check_status_synced() {
        let dir = tmp();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, "hello").unwrap();
        fs::write(&b, "hello").unwrap();
        assert_eq!(check_status(&a, &b), Status::Synced);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_status_differs_content() {
        let dir = tmp();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, "hello").unwrap();
        fs::write(&b, "world").unwrap();
        assert_eq!(check_status(&a, &b), Status::Differs);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_status_differs_size() {
        let dir = tmp();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, "short").unwrap();
        fs::write(&b, "much longer content").unwrap();
        assert_eq!(check_status(&a, &b), Status::Differs);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_status_absent() {
        let dir = tmp();
        let a = dir.join("a.txt");
        let b = dir.join("nonexistent.txt");
        fs::write(&a, "hello").unwrap();
        assert_eq!(check_status(&a, &b), Status::Absent);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_creates_parent_dirs() {
        let dir = tmp();
        let src = dir.join("src.txt");
        let dst = dir.join("deep/nested/dst.txt");
        fs::write(&src, "data").unwrap();
        apply(&src, &dst).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "data");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_overwrites_existing() {
        let dir = tmp();
        let src = dir.join("src.txt");
        let dst = dir.join("dst.txt");
        fs::write(&src, "new").unwrap();
        fs::write(&dst, "old").unwrap();
        apply(&src, &dst).unwrap();
        assert_eq!(fs::read_to_string(&dst).unwrap(), "new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pull_copies_system_to_repo() {
        let dir = tmp();
        let sys = dir.join("system.txt");
        let repo = dir.join("repo/sub/file.txt");
        fs::write(&sys, "sys content").unwrap();
        pull(&sys, &repo).unwrap();
        assert_eq!(fs::read_to_string(&repo).unwrap(), "sys content");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_apply_then_check_synced() {
        let dir = tmp();
        let repo = dir.join("repo.txt");
        let sys = dir.join("sys.txt");
        fs::write(&repo, "content").unwrap();
        apply(&repo, &sys).unwrap();
        assert_eq!(check_status(&repo, &sys), Status::Synced);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_files_are_synced() {
        let dir = tmp();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, "").unwrap();
        fs::write(&b, "").unwrap();
        assert_eq!(check_status(&a, &b), Status::Synced);
        let _ = fs::remove_dir_all(&dir);
    }
}
