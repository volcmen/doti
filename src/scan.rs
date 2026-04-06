use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::link;

/// Subdirectory inside the repo that mirrors $HOME.
pub const HOME_DIR_NAME: &str = "home";

pub struct Entry {
    pub display_name: String,
    pub repo_path: PathBuf,
    pub system_path: PathBuf,
    pub status: link::Status,
}

pub struct UntrackedEntry {
    pub system_path: PathBuf,
    pub display_name: String,
}

/// Scan `<repo>/home/` for config files. Fast — only walks the repo.
pub fn tracked(repo_root: &Path, home_dir: &Path) -> Vec<Entry> {
    let configs_root = repo_root.join(HOME_DIR_NAME);
    if !configs_root.is_dir() {
        return Vec::new();
    }

    let mut entries = Vec::new();
    for entry in WalkDir::new(&configs_root).sort_by_file_name() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }

        let repo_path = entry.path().to_path_buf();
        let rel = entry.path().strip_prefix(&configs_root).unwrap();
        let system_path = home_dir.join(rel);
        let display_name = rel.display().to_string();
        let status = link::check_status(&repo_path, &system_path);

        entries.push(Entry {
            display_name,
            repo_path,
            system_path,
            status,
        });
    }

    entries
}

/// Get top-level directories for the untracked browser: always `.config` + repo roots.
pub fn top_level_dirs(repo_root: &Path, home_dir: &Path) -> Vec<String> {
    let mut dirs = std::collections::BTreeSet::new();

    for seed in &[".config", ".local"] {
        if home_dir.join(seed).is_dir() {
            dirs.insert((*seed).into());
        }
    }

    let home = repo_root.join(HOME_DIR_NAME);
    if let Ok(entries) = fs::read_dir(&home) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let name = entry.file_name().to_string_lossy().to_string();
                if home_dir.join(&name).is_dir() {
                    dirs.insert(name);
                }
            }
        }
    }

    dirs.into_iter().collect()
}

/// Scan a single directory — one level only. Returns (files, subdirs) as display paths.
/// Files already tracked in the repo are excluded from the file list.
pub fn scan_dir(
    dir: &Path,
    home_dir: &Path,
    tracked: &HashSet<PathBuf>,
) -> (Vec<(String, PathBuf)>, Vec<String>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();

    let Ok(entries) = fs::read_dir(dir) else {
        return (files, dirs);
    };

    let mut sorted: Vec<_> = entries.flatten().collect();
    sorted.sort_by_key(|e| e.file_name());

    for entry in sorted {
        let path = entry.path();

        if path.is_dir() {
            if has_untracked_files(&path, tracked) {
                let display = path
                    .strip_prefix(home_dir)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                dirs.push(display);
            }
        } else if path.is_file() {
            if !tracked.contains(&path) {
                let display = path
                    .strip_prefix(home_dir)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                files.push((display, path));
            }
        }
    }

    (files, dirs)
}

/// Returns true if a directory (recursively) contains at least one file not in the tracked set.
fn has_untracked_files(dir: &Path, tracked: &HashSet<PathBuf>) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return false };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && !tracked.contains(&path) {
            return true;
        }
        if path.is_dir() && has_untracked_files(&path, tracked) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Create an isolated temp directory with repo/ and home/ subdirs.
    fn setup() -> (PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("doti_scan_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let home = base.join("fakehome");
        fs::create_dir_all(repo.join(HOME_DIR_NAME)).unwrap();
        fs::create_dir_all(&home).unwrap();
        (repo, home)
    }

    fn cleanup(repo: &Path) {
        let base = repo.parent().unwrap();
        let _ = fs::remove_dir_all(base);
    }

    // ── tracked() ───────────────────────────────────────────────────

    #[test]
    fn tracked_empty_repo() {
        let (repo, home) = setup();
        let entries = tracked(&repo, &home);
        assert!(entries.is_empty());
        cleanup(&repo);
    }

    #[test]
    fn tracked_finds_files() {
        let (repo, home) = setup();
        let repo_file = repo.join("home/.config/foo.conf");
        fs::create_dir_all(repo_file.parent().unwrap()).unwrap();
        fs::write(&repo_file, "content").unwrap();

        let entries = tracked(&repo, &home);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display_name, ".config/foo.conf");
        assert_eq!(entries[0].status, link::Status::Absent);
        cleanup(&repo);
    }

    #[test]
    fn tracked_detects_synced() {
        let (repo, home) = setup();
        let repo_file = repo.join("home/.bashrc");
        let sys_file = home.join(".bashrc");
        fs::write(&repo_file, "same").unwrap();
        fs::write(&sys_file, "same").unwrap();

        let entries = tracked(&repo, &home);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, link::Status::Synced);
        cleanup(&repo);
    }

    #[test]
    fn tracked_detects_differs() {
        let (repo, home) = setup();
        let repo_file = repo.join("home/.bashrc");
        let sys_file = home.join(".bashrc");
        fs::write(&repo_file, "repo version").unwrap();
        fs::write(&sys_file, "system version").unwrap();

        let entries = tracked(&repo, &home);
        assert_eq!(entries[0].status, link::Status::Differs);
        cleanup(&repo);
    }

    #[test]
    fn tracked_skips_directories() {
        let (repo, home) = setup();
        fs::create_dir_all(repo.join("home/.config/empty_dir")).unwrap();
        let entries = tracked(&repo, &home);
        assert!(entries.is_empty()); // dirs are not entries
        cleanup(&repo);
    }

    // ── top_level_dirs() ────────────────────────────────────────────

    #[test]
    fn top_level_dirs_includes_config() {
        let (repo, home) = setup();
        fs::create_dir_all(home.join(".config")).unwrap();
        let dirs = top_level_dirs(&repo, &home);
        assert!(dirs.contains(&".config".to_string()));
        cleanup(&repo);
    }

    #[test]
    fn top_level_dirs_includes_local() {
        let (repo, home) = setup();
        fs::create_dir_all(home.join(".local")).unwrap();
        let dirs = top_level_dirs(&repo, &home);
        assert!(dirs.contains(&".local".to_string()));
        cleanup(&repo);
    }

    #[test]
    fn top_level_dirs_includes_repo_dirs_present_in_home() {
        let (repo, home) = setup();
        // Dir exists in both repo/home/ and fakehome/
        fs::create_dir_all(repo.join("home/.ssh")).unwrap();
        fs::create_dir_all(home.join(".ssh")).unwrap();
        let dirs = top_level_dirs(&repo, &home);
        assert!(dirs.contains(&".ssh".to_string()));
        cleanup(&repo);
    }

    #[test]
    fn top_level_dirs_excludes_repo_dirs_missing_from_home() {
        let (repo, home) = setup();
        // Dir in repo but NOT in home
        fs::create_dir_all(repo.join("home/.nonexistent")).unwrap();
        let dirs = top_level_dirs(&repo, &home);
        assert!(!dirs.contains(&".nonexistent".to_string()));
        cleanup(&repo);
    }

    // ── scan_dir() ──────────────────────────────────────────────────

    #[test]
    fn scan_dir_finds_files_and_dirs() {
        let (repo, home) = setup();
        fs::create_dir_all(home.join(".config/fish")).unwrap();
        fs::write(home.join(".config/fish/config.fish"), "# fish").unwrap();
        fs::write(home.join(".config/a.conf"), "x").unwrap();
        fs::write(home.join(".config/b.conf"), "y").unwrap();

        let tracked_set = HashSet::new();
        let (files, dirs) = scan_dir(&home.join(".config"), &home, &tracked_set);

        assert_eq!(files.len(), 2);
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0], ".config/fish");
        cleanup(&repo);
    }

    #[test]
    fn scan_dir_excludes_tracked_files() {
        let (repo, home) = setup();
        let sys_file = home.join(".config/tracked.conf");
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(&sys_file, "x").unwrap();
        fs::write(home.join(".config/untracked.conf"), "y").unwrap();

        let mut tracked_set = HashSet::new();
        tracked_set.insert(sys_file);

        let (files, _) = scan_dir(&home.join(".config"), &home, &tracked_set);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, ".config/untracked.conf");
        cleanup(&repo);
    }

    #[test]
    fn scan_dir_returns_sorted() {
        let (repo, home) = setup();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(home.join(".config/z.conf"), "").unwrap();
        fs::write(home.join(".config/a.conf"), "").unwrap();
        fs::write(home.join(".config/m.conf"), "").unwrap();

        let (files, _) = scan_dir(&home.join(".config"), &home, &HashSet::new());
        let names: Vec<&str> = files.iter().map(|(d, _)| d.as_str()).collect();
        assert_eq!(names, vec![".config/a.conf", ".config/m.conf", ".config/z.conf"]);
        cleanup(&repo);
    }

    #[test]
    fn scan_dir_nonexistent_returns_empty() {
        let (repo, home) = setup();
        let (files, dirs) = scan_dir(&home.join("nope"), &home, &HashSet::new());
        assert!(files.is_empty());
        assert!(dirs.is_empty());
        cleanup(&repo);
    }

    #[test]
    fn scan_dir_excludes_empty_subdirs() {
        let (repo, home) = setup();
        fs::create_dir_all(home.join(".config/empty_dir")).unwrap();
        fs::write(home.join(".config/a.conf"), "x").unwrap();

        let (files, dirs) = scan_dir(&home.join(".config"), &home, &HashSet::new());
        assert_eq!(files.len(), 1);
        assert!(dirs.is_empty(), "empty dir should be excluded");
        cleanup(&repo);
    }

    #[test]
    fn scan_dir_excludes_fully_tracked_subdirs() {
        let (repo, home) = setup();
        fs::create_dir_all(home.join(".config/foo")).unwrap();
        fs::write(home.join(".config/foo/bar.conf"), "x").unwrap();

        // All files in foo/ are tracked
        let mut tracked_set = HashSet::new();
        tracked_set.insert(home.join(".config/foo/bar.conf"));

        let (_, dirs) = scan_dir(&home.join(".config"), &home, &tracked_set);
        assert!(dirs.is_empty(), "fully tracked dir should be excluded");
        cleanup(&repo);
    }

    #[test]
    fn scan_dir_includes_partially_tracked_subdirs() {
        let (repo, home) = setup();
        fs::create_dir_all(home.join(".config/foo")).unwrap();
        fs::write(home.join(".config/foo/tracked.conf"), "x").unwrap();
        fs::write(home.join(".config/foo/untracked.conf"), "y").unwrap();

        let mut tracked_set = HashSet::new();
        tracked_set.insert(home.join(".config/foo/tracked.conf"));

        let (_, dirs) = scan_dir(&home.join(".config"), &home, &tracked_set);
        assert_eq!(dirs.len(), 1, "partially tracked dir should be included");
        assert_eq!(dirs[0], ".config/foo");
        cleanup(&repo);
    }
}
