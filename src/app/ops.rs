use std::fs;
use std::path::{Path, PathBuf};

use crate::link::{self, Status};
use crate::scan;

use super::{ActionKind, App};

impl App {
    /// Copy repo -> system.
    pub(crate) fn do_apply(&mut self, idx: usize) {
        let e = &self.entries[idx];
        if e.status == Status::Synced {
            self.message = Some(("Already synced".into(), false));
            return;
        }
        match link::apply(&e.repo_path, &e.system_path) {
            Ok(()) => {
                self.message = Some(("Applied (repo \u{2192} system)".into(), false));
                self.refresh_tracked();
            }
            Err(e) => self.message = Some((format!("Error: {e}"), true)),
        }
    }

    /// Backup system file, then copy repo -> system.
    pub(crate) fn do_backup_apply(&mut self, idx: usize) {
        let e = &self.entries[idx];
        if e.status == Status::Synced {
            self.message = Some(("Already synced".into(), false));
            return;
        }
        if e.system_path.exists() {
            let bak = PathBuf::from(format!("{}.bak", e.system_path.display()));
            if let Err(err) = fs::copy(&e.system_path, &bak) {
                self.message = Some((format!("Backup failed: {err}"), true));
                return;
            }
        }
        match link::apply(&e.repo_path, &e.system_path) {
            Ok(()) => {
                self.message = Some(("Backed up & applied".into(), false));
                self.refresh_tracked();
            }
            Err(e) => self.message = Some((format!("Error: {e}"), true)),
        }
    }

    /// Copy system -> repo.
    pub(crate) fn do_pull(&mut self, idx: usize) {
        let e = &self.entries[idx];
        if e.status == Status::Synced {
            self.message = Some(("Already synced".into(), false));
            return;
        }
        if !e.system_path.exists() {
            self.message = Some(("System file doesn't exist".into(), true));
            return;
        }
        match link::pull(&e.system_path, &e.repo_path) {
            Ok(()) => {
                self.message = Some(("Pulled (system \u{2192} repo)".into(), false));
                self.refresh_tracked();
            }
            Err(e) => self.message = Some((format!("Error: {e}"), true)),
        }
    }

    /// Remove from repo. Never touches system files.
    pub(crate) fn do_delete(&mut self, idx: usize) {
        let repo_path = self.entries[idx].repo_path.clone();
        let display = self.entries[idx].display_name.clone();
        let system_path = self.entries[idx].system_path.clone();

        match fs::remove_file(&repo_path) {
            Ok(()) => {
                // Clean up empty parent dirs in repo
                let home_root = self.repo_root.join(scan::HOME_DIR_NAME);
                let mut dir = repo_path.parent().map(Path::to_path_buf);
                while let Some(ref parent) = dir {
                    if *parent <= home_root { break; }
                    let empty = fs::read_dir(parent)
                        .map(|mut d| d.next().is_none())
                        .unwrap_or(false);
                    if empty {
                        let _ = fs::remove_dir(parent);
                        dir = parent.parent().map(Path::to_path_buf);
                    } else {
                        break;
                    }
                }

                if system_path.exists() {
                    self.ut_files.insert(display, system_path);
                    self.rebuild_untracked_tree();
                }

                self.message = Some(("Removed from repo".into(), false));
                self.refresh_tracked();
            }
            Err(e) => self.message = Some((format!("Error: {e}"), true)),
        }
    }

    /// Copy system file -> repo (add to tracking). System file untouched.
    pub(crate) fn do_add(&mut self, idx: usize) {
        let system_path = self.untracked[idx].system_path.clone();
        let display_name = self.untracked[idx].display_name.clone();
        let rel = system_path.strip_prefix(&self.home_dir).unwrap();
        let repo_dest = self.repo_root.join(scan::HOME_DIR_NAME).join(rel);

        if let Some(parent) = repo_dest.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                self.message = Some((format!("Error: {e}"), true));
                return;
            }
        }
        match fs::copy(&system_path, &repo_dest) {
            Ok(_) => {
                self.ut_files.remove(&display_name);
                self.cleanup_empty_dirs();
                self.rebuild_untracked_tree();
                self.refresh_tracked();
                self.message = Some(("Added to repo".into(), false));
            }
            Err(e) => self.message = Some((format!("Copy failed: {e}"), true)),
        }
    }

    /// Add all files under the selected untracked directory to the repo.
    pub(crate) fn do_add_dir(&mut self) {
        if self.visible.is_empty() { return; }
        let ti = self.visible[self.cursor];
        let node = &self.untracked_tree[ti];
        if !node.is_dir { return; }

        let prefix = format!("{}/", node.path);
        let dir_path = node.path.clone();

        // Recursively load this dir and all subdirs until no new dirs appear
        self.load_dir(&dir_path);
        loop {
            let unloaded: Vec<String> = self.ut_dirs.iter()
                .filter(|d| d.starts_with(&prefix) && !self.ut_loaded.contains(*d))
                .cloned()
                .collect();
            if unloaded.is_empty() { break; }
            for d in unloaded {
                self.load_dir(&d);
            }
        }

        let files: Vec<(String, PathBuf)> = self.ut_files.iter()
            .filter(|(d, _)| d.starts_with(&prefix) || *d == &dir_path)
            .map(|(d, p)| (d.clone(), p.clone()))
            .collect();

        if files.is_empty() {
            self.message = Some(("No files to add in this directory".into(), false));
            return;
        }

        let mut added = 0usize;
        let mut errors = 0usize;

        for (display, system_path) in &files {
            let rel = system_path.strip_prefix(&self.home_dir).unwrap();
            let repo_dest = self.repo_root.join(scan::HOME_DIR_NAME).join(rel);

            if let Some(parent) = repo_dest.parent() {
                if fs::create_dir_all(parent).is_err() {
                    errors += 1;
                    continue;
                }
            }
            match fs::copy(system_path, &repo_dest) {
                Ok(_) => {
                    self.ut_files.remove(display);
                    added += 1;
                }
                Err(_) => errors += 1,
            }
        }

        self.cleanup_empty_dirs();
        self.rebuild_untracked_tree();
        self.refresh_tracked();

        if errors == 0 {
            self.message = Some((format!("Added {added} files to repo"), false));
        } else {
            self.message = Some((format!("Added {added}, {errors} failed"), true));
        }
    }

    /// Bulk operation on all files under the selected tracked directory.
    pub(crate) fn do_bulk_tracked(&mut self, kind: ActionKind) {
        if self.visible.is_empty() { return; }
        let ti = self.visible[self.cursor];
        let node = &self.tracked_tree[ti];
        if !node.is_dir { return; }

        let prefix = format!("{}/", node.path);

        let indices: Vec<usize> = self.entries.iter().enumerate()
            .filter(|(_, e)| e.display_name.starts_with(&prefix))
            .map(|(i, _)| i)
            .collect();

        if indices.is_empty() { return; }

        let label = match kind {
            ActionKind::Apply => "applied",
            ActionKind::BackupApply => "backed up & applied",
            ActionKind::Pull => "pulled",
            ActionKind::DeleteFromRepo => "deleted",
            _ => return,
        };

        let mut ok = 0usize;
        let mut skipped = 0usize;
        let mut errors = 0usize;

        for &idx in &indices {
            let e = &self.entries[idx];
            match kind {
                ActionKind::Apply => {
                    if e.status == Status::Synced { skipped += 1; continue; }
                    match link::apply(&e.repo_path, &e.system_path) {
                        Ok(()) => ok += 1,
                        Err(_) => errors += 1,
                    }
                }
                ActionKind::BackupApply => {
                    if e.status == Status::Synced { skipped += 1; continue; }
                    if e.system_path.exists() {
                        let bak = PathBuf::from(format!("{}.bak", e.system_path.display()));
                        if fs::copy(&e.system_path, &bak).is_err() {
                            errors += 1;
                            continue;
                        }
                    }
                    match link::apply(&e.repo_path, &e.system_path) {
                        Ok(()) => ok += 1,
                        Err(_) => errors += 1,
                    }
                }
                ActionKind::Pull => {
                    if e.status == Status::Synced { skipped += 1; continue; }
                    if !e.system_path.exists() { skipped += 1; continue; }
                    match link::pull(&e.system_path, &e.repo_path) {
                        Ok(()) => ok += 1,
                        Err(_) => errors += 1,
                    }
                }
                ActionKind::DeleteFromRepo => {
                    let repo_path = e.repo_path.clone();
                    let display = e.display_name.clone();
                    let system_path = e.system_path.clone();
                    match fs::remove_file(&repo_path) {
                        Ok(()) => {
                            if system_path.exists() {
                                self.ut_files.insert(display, system_path);
                            }
                            ok += 1;
                        }
                        Err(_) => errors += 1,
                    }
                }
                _ => {}
            }
        }

        if kind == ActionKind::DeleteFromRepo {
            let home_root = self.repo_root.join(scan::HOME_DIR_NAME);
            Self::cleanup_repo_dirs(&home_root);
            self.rebuild_untracked_tree();
        }

        self.refresh_tracked();

        let mut msg = format!("{ok} {label}");
        if skipped > 0 { msg.push_str(&format!(", {skipped} skipped")); }
        if errors > 0 { msg.push_str(&format!(", {errors} failed")); }
        self.message = Some((msg, errors > 0));
    }

    /// Remove directories from ut_dirs that have been loaded but now have no files or subdirs.
    pub(crate) fn cleanup_empty_dirs(&mut self) {
        let mut dirs_to_check: Vec<String> = self.ut_loaded.iter().cloned().collect();
        dirs_to_check.sort_by(|a, b| b.len().cmp(&a.len()));

        for dir in dirs_to_check {
            let prefix = format!("{}/", dir);
            let has_files = self.ut_files.keys().any(|f| f.starts_with(&prefix));
            let has_subdirs = self.ut_dirs.iter().any(|d| d != &dir && d.starts_with(&prefix));
            if !has_files && !has_subdirs {
                self.ut_dirs.remove(&dir);
                self.ut_expanded.remove(&dir);
                self.ut_loaded.remove(&dir);
            }
        }
    }

    fn cleanup_repo_dirs(home_root: &Path) {
        Self::remove_empty_dirs_recursive(home_root, home_root);
    }

    fn remove_empty_dirs_recursive(dir: &Path, stop_at: &Path) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                Self::remove_empty_dirs_recursive(&path, stop_at);
            }
        }
        if dir != stop_at {
            let empty = fs::read_dir(dir)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
            if empty {
                let _ = fs::remove_dir(dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::path::PathBuf;

    use ratatui::widgets::ListState;

    use crate::app::{Mode, PanelContent, Tab};
    use crate::scan;

    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn test_app() -> (App, PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("doti_ops_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let home = base.join("home_fake");
        fs::create_dir_all(repo.join(scan::HOME_DIR_NAME)).unwrap();
        fs::create_dir_all(&home).unwrap();

        let app = App {
            entries: Vec::new(),
            tracked_tree: Vec::new(),
            tracked_set: HashSet::new(),
            untracked: Vec::new(),
            untracked_tree: Vec::new(),
            ut_files: BTreeMap::new(),
            ut_dirs: BTreeSet::new(),
            ut_loaded: HashSet::new(),
            ut_expanded: HashSet::new(),
            visible: Vec::new(),
            cursor: 0,
            tab: Tab::Tracked,
            mode: Mode::Normal,
            message: None,
            list_state: ListState::default(),
            panel: PanelContent::Empty,
            panel_scroll: 0,
            panel_key: None,
            repo_root: repo.clone(),
            home_dir: home.clone(),
        };
        (app, repo, home)
    }

    fn cleanup(repo: &Path) {
        let base = repo.parent().unwrap();
        let _ = fs::remove_dir_all(base);
    }

    // ── do_apply ────────────────────────────────────────────────────

    #[test]
    fn apply_copies_repo_to_system() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "repo_content").unwrap();
        fs::write(home.join(".config/a.conf"), "old_content").unwrap();

        app.refresh_tracked();
        app.do_apply(0);

        assert_eq!(fs::read_to_string(home.join(".config/a.conf")).unwrap(), "repo_content");
        assert!(app.message.as_ref().unwrap().0.contains("Applied"));
        cleanup(&repo);
    }

    #[test]
    fn apply_skips_synced() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "same").unwrap();
        fs::write(home.join(".bashrc"), "same").unwrap();

        app.refresh_tracked();
        app.do_apply(0);

        assert!(app.message.as_ref().unwrap().0.contains("Already synced"));
        cleanup(&repo);
    }

    #[test]
    fn apply_creates_absent_system_file() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "content").unwrap();

        app.refresh_tracked();
        app.do_apply(0);

        assert!(home.join(".bashrc").exists());
        assert_eq!(fs::read_to_string(home.join(".bashrc")).unwrap(), "content");
        cleanup(&repo);
    }

    // ── do_backup_apply ─────────────────────────────────────────────

    #[test]
    fn backup_apply_creates_bak_file() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "new").unwrap();
        fs::write(home.join(".bashrc"), "old").unwrap();

        app.refresh_tracked();
        app.do_backup_apply(0);

        assert!(home.join(".bashrc.bak").exists());
        assert_eq!(fs::read_to_string(home.join(".bashrc.bak")).unwrap(), "old");
        assert_eq!(fs::read_to_string(home.join(".bashrc")).unwrap(), "new");
        assert!(app.message.as_ref().unwrap().0.contains("Backed up"));
        cleanup(&repo);
    }

    #[test]
    fn backup_apply_skips_synced() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "same").unwrap();
        fs::write(home.join(".bashrc"), "same").unwrap();

        app.refresh_tracked();
        app.do_backup_apply(0);

        assert!(!home.join(".bashrc.bak").exists());
        assert!(app.message.as_ref().unwrap().0.contains("Already synced"));
        cleanup(&repo);
    }

    #[test]
    fn backup_apply_absent_file_no_bak() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "content").unwrap();

        app.refresh_tracked();
        app.do_backup_apply(0);

        assert!(!home.join(".bashrc.bak").exists());
        assert!(home.join(".bashrc").exists());
        cleanup(&repo);
    }

    // ── do_pull ─────────────────────────────────────────────────────

    #[test]
    fn pull_copies_system_to_repo() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "old_repo").unwrap();
        fs::write(home.join(".bashrc"), "new_system").unwrap();

        app.refresh_tracked();
        app.do_pull(0);

        assert_eq!(fs::read_to_string(repo.join("home/.bashrc")).unwrap(), "new_system");
        assert!(app.message.as_ref().unwrap().0.contains("Pulled"));
        cleanup(&repo);
    }

    #[test]
    fn pull_skips_synced() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "same").unwrap();
        fs::write(home.join(".bashrc"), "same").unwrap();

        app.refresh_tracked();
        app.do_pull(0);

        assert!(app.message.as_ref().unwrap().0.contains("Already synced"));
        cleanup(&repo);
    }

    #[test]
    fn pull_absent_system_file_shows_error() {
        let (mut app, repo, _home) = test_app();
        fs::write(repo.join("home/.bashrc"), "content").unwrap();

        app.refresh_tracked();
        app.do_pull(0);

        assert!(app.message.as_ref().unwrap().0.contains("doesn't exist"));
        cleanup(&repo);
    }

    // ── do_delete ───────────────────────────────────────────────────

    #[test]
    fn delete_removes_repo_file() {
        let (mut app, repo, _home) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();

        app.refresh_tracked();
        assert_eq!(app.entries.len(), 1);
        app.do_delete(0);

        assert!(!repo.join("home/.bashrc").exists());
        assert!(app.message.as_ref().unwrap().0.contains("Removed"));
        cleanup(&repo);
    }

    #[test]
    fn delete_moves_to_untracked_if_system_exists() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();
        fs::write(home.join(".bashrc"), "x").unwrap();

        app.refresh_tracked();
        app.do_delete(0);

        assert!(app.ut_files.contains_key(".bashrc"));
        cleanup(&repo);
    }

    // ── cleanup_repo_dirs ───────────────────────────────────────────

    #[test]
    fn cleanup_repo_dirs_removes_nested_empty() {
        let (_, repo, _home) = test_app();
        let deep = repo.join("home/.config/foo/bar");
        fs::create_dir_all(&deep).unwrap();

        App::cleanup_repo_dirs(&repo.join("home"));

        assert!(!repo.join("home/.config").exists());
        // home/ itself should remain (it's stop_at)
        assert!(repo.join("home").exists());
        cleanup(&repo);
    }

    #[test]
    fn cleanup_repo_dirs_preserves_nonempty() {
        let (_, repo, _home) = test_app();
        fs::create_dir_all(repo.join("home/.config/foo")).unwrap();
        fs::write(repo.join("home/.config/foo/keep.conf"), "x").unwrap();
        fs::create_dir_all(repo.join("home/.config/empty")).unwrap();

        App::cleanup_repo_dirs(&repo.join("home"));

        assert!(repo.join("home/.config/foo/keep.conf").exists());
        assert!(!repo.join("home/.config/empty").exists());
        cleanup(&repo);
    }

    // ── do_bulk_tracked ─────────────────────────────────────────────

    #[test]
    fn bulk_pull_copies_all_differs() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "old_a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "old_b").unwrap();
        fs::write(home.join(".config/a.conf"), "new_a").unwrap();
        fs::write(home.join(".config/b.conf"), "new_b").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.do_bulk_tracked(ActionKind::Pull);

        assert_eq!(fs::read_to_string(repo.join("home/.config/a.conf")).unwrap(), "new_a");
        assert_eq!(fs::read_to_string(repo.join("home/.config/b.conf")).unwrap(), "new_b");
        cleanup(&repo);
    }

    #[test]
    fn bulk_delete_removes_all_and_cleans_dirs() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "b").unwrap();
        fs::write(home.join(".config/a.conf"), "a").unwrap();
        fs::write(home.join(".config/b.conf"), "b").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.do_bulk_tracked(ActionKind::DeleteFromRepo);

        assert!(!repo.join("home/.config/a.conf").exists());
        assert!(!repo.join("home/.config/b.conf").exists());
        // Files should move to untracked
        assert!(app.ut_files.contains_key(".config/a.conf"));
        assert!(app.ut_files.contains_key(".config/b.conf"));
        cleanup(&repo);
    }

    #[test]
    fn bulk_backup_apply_creates_bak_files() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "new_a").unwrap();
        fs::write(home.join(".config/a.conf"), "old_a").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.do_bulk_tracked(ActionKind::BackupApply);

        assert!(home.join(".config/a.conf.bak").exists());
        assert_eq!(fs::read_to_string(home.join(".config/a.conf.bak")).unwrap(), "old_a");
        assert_eq!(fs::read_to_string(home.join(".config/a.conf")).unwrap(), "new_a");
        cleanup(&repo);
    }
}
