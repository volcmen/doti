use std::path::Path;

use crate::link::Status;

use super::{ActionKind, App, Mode, PopupState, Tab};

impl App {
    pub(crate) fn open_popup(&mut self) {
        if self.visible.is_empty() { return; }
        let ti = self.visible[self.cursor];
        let node = &self.current_tree()[ti];

        // Directory popup with bulk actions
        if node.is_dir {
            let dir_path = node.path.clone();
            let popup = match self.tab {
                Tab::Tracked => {
                    let prefix = format!("{}/", dir_path);
                    let children: Vec<_> = self.entries.iter()
                        .filter(|e| e.display_name.starts_with(&prefix)).collect();
                    let total = children.len();
                    let synced = children.iter().filter(|e| e.status == Status::Synced).count();
                    let differs = children.iter().filter(|e| e.status == Status::Differs).count();

                    PopupState {
                        title: format!("{}/", dir_path),
                        selected: 0,
                        entry_idx: ti,
                        tab: Tab::Tracked,
                        is_dir: true,
                        info_lines: vec![
                            format!("{total} files ({synced} synced, {differs} differs)"),
                        ],
                        actions: vec![
                            ("Apply all (repo \u{2192} system)".into(), ActionKind::Apply, total > synced),
                            ("Backup + Apply all".into(), ActionKind::BackupApply, differs > 0),
                            ("Pull all (system \u{2192} repo)".into(), ActionKind::Pull, differs > 0),
                            ("Delete all from repo".into(), ActionKind::DeleteFromRepo, true),
                        ],
                    }
                }
                Tab::Untracked => {
                    let prefix = format!("{}/", dir_path);
                    let count = self.ut_files.keys().filter(|f| f.starts_with(&prefix)).count();
                    let loaded = self.ut_loaded.contains(&dir_path);
                    PopupState {
                        title: format!("{}/", dir_path),
                        selected: 0,
                        entry_idx: ti,
                        tab: Tab::Untracked,
                        is_dir: true,
                        info_lines: vec![
                            format!("{count} files{}", if loaded { "" } else { " (expand to scan)" }),
                        ],
                        actions: vec![("Add all to repo".into(), ActionKind::AddToRepo, true)],
                    }
                }
            };
            self.mode = Mode::Popup(popup);
            return;
        }

        let Some(idx) = node.entry_idx else { return };

        let popup = match self.tab {
            Tab::Tracked => {
                let e = &self.entries[idx];
                let status_text = match e.status {
                    Status::Synced => "Status: synced",
                    Status::Differs => "Status: differs (system modified)",
                    Status::Absent => "Status: absent from system",
                };
                let title = Path::new(&e.display_name)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_default();

                let actions = vec![
                    ("Apply (repo \u{2192} system)".into(), ActionKind::Apply,
                     e.status != Status::Synced),
                    ("Backup + Apply".into(), ActionKind::BackupApply,
                     e.status == Status::Differs),
                    ("Pull (system \u{2192} repo)".into(), ActionKind::Pull,
                     e.status == Status::Differs),
                    ("Delete from repo".into(), ActionKind::DeleteFromRepo, true),
                ];
                let selected = actions.iter().position(|(_, _, ok)| *ok).unwrap_or(0);

                PopupState {
                    title, selected, entry_idx: idx, tab: Tab::Tracked,
                    is_dir: false,
                    info_lines: vec![
                        status_text.into(),
                        format!("repo:   {}", e.repo_path.display()),
                        format!("system: {}", e.system_path.display()),
                    ],
                    actions,
                }
            }
            Tab::Untracked => {
                let e = &self.untracked[idx];
                let title = Path::new(&e.display_name)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_default();

                PopupState {
                    title, selected: 0, entry_idx: idx, tab: Tab::Untracked,
                    is_dir: false,
                    info_lines: vec![format!("path: {}", e.system_path.display())],
                    actions: vec![("Add to repo".into(), ActionKind::AddToRepo, true)],
                }
            }
        };
        self.mode = Mode::Popup(popup);
    }

    pub(crate) fn popup_move(&mut self, dir: i32) {
        let Mode::Popup(ref mut p) = self.mode else { return };
        let len = p.actions.len() as i32;
        let mut i = p.selected as i32;
        loop {
            i += dir;
            if i < 0 || i >= len { return; }
            if p.actions[i as usize].2 { p.selected = i as usize; return; }
        }
    }

    pub(crate) fn execute_popup(&mut self) {
        let (kind, idx, tab, is_dir) = match &self.mode {
            Mode::Popup(p) => {
                let (_, k, ok) = &p.actions[p.selected];
                if !ok { return; }
                (*k, p.entry_idx, p.tab, p.is_dir)
            }
            _ => return,
        };
        self.mode = Mode::Normal;

        if is_dir {
            if let Some(cursor_pos) = self.visible.iter().position(|&v| v == idx) {
                self.cursor = cursor_pos;
                self.list_state.select(Some(cursor_pos));
            }
            match (tab, kind) {
                (Tab::Tracked, k) => self.do_bulk_tracked(k),
                (Tab::Untracked, ActionKind::AddToRepo) => self.do_add_dir(),
                _ => {}
            }
        } else {
            match (tab, kind) {
                (Tab::Tracked, ActionKind::Apply) => self.do_apply(idx),
                (Tab::Tracked, ActionKind::BackupApply) => self.do_backup_apply(idx),
                (Tab::Tracked, ActionKind::Pull) => self.do_pull(idx),
                (Tab::Tracked, ActionKind::DeleteFromRepo) => self.do_delete(idx),
                (Tab::Untracked, ActionKind::AddToRepo) => self.do_add(idx),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::fs;
    use std::path::PathBuf;

    use ratatui::widgets::ListState;

    use crate::app::PanelContent;
    use crate::scan;

    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn test_app() -> (App, PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("doti_popup_{}_{id}", std::process::id()));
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

    // ── open_popup ──────────────────────────────────────────────────

    #[test]
    fn open_popup_empty_visible_does_nothing() {
        let (mut app, repo, _) = test_app();
        app.open_popup();
        assert!(matches!(app.mode, Mode::Normal));
        cleanup(&repo);
    }

    #[test]
    fn open_popup_tracked_file_differs() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "repo").unwrap();
        fs::write(home.join(".bashrc"), "system").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        match &app.mode {
            Mode::Popup(p) => {
                assert!(!p.is_dir);
                assert_eq!(p.tab, Tab::Tracked);
                assert!(p.info_lines[0].contains("differs"));
                assert_eq!(p.actions.len(), 4);
                // Apply should be enabled
                assert!(p.actions[0].2);
            }
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    #[test]
    fn open_popup_tracked_file_synced() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "same").unwrap();
        fs::write(home.join(".bashrc"), "same").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        match &app.mode {
            Mode::Popup(p) => {
                assert!(p.info_lines[0].contains("synced"));
                // Apply and Pull should be disabled for synced
                assert!(!p.actions[0].2); // Apply disabled
            }
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    #[test]
    fn open_popup_tracked_file_absent() {
        let (mut app, repo, _home) = test_app();
        fs::write(repo.join("home/.bashrc"), "content").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        match &app.mode {
            Mode::Popup(p) => {
                assert!(p.info_lines[0].contains("absent"));
                assert!(p.actions[0].2); // Apply enabled
                assert!(!p.actions[1].2); // Backup+Apply disabled (no system file)
                assert!(!p.actions[2].2); // Pull disabled
            }
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    #[test]
    fn open_popup_tracked_dir() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "repo").unwrap();
        fs::write(home.join(".config/a.conf"), "system").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        // First visible should be .config dir
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        match &app.mode {
            Mode::Popup(p) => {
                assert!(p.is_dir);
                assert!(p.title.contains(".config/"));
                assert_eq!(p.actions.len(), 4);
                assert!(p.info_lines[0].contains("1 files"));
            }
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    #[test]
    fn open_popup_untracked_file() {
        let (mut app, repo, home) = test_app();
        fs::write(home.join(".bashrc"), "content").unwrap();

        app.ut_files.insert(".bashrc".into(), home.join(".bashrc"));
        app.rebuild_untracked_tree();
        app.tab = Tab::Untracked;
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        match &app.mode {
            Mode::Popup(p) => {
                assert!(!p.is_dir);
                assert_eq!(p.tab, Tab::Untracked);
                assert_eq!(p.actions.len(), 1);
                assert!(p.actions[0].0.contains("Add to repo"));
            }
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    #[test]
    fn open_popup_untracked_dir() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(home.join(".config/foo")).unwrap();
        fs::write(home.join(".config/foo/a.conf"), "x").unwrap();

        app.ut_dirs.insert(".config".into());
        app.ut_dirs.insert(".config/foo".into());
        app.ut_files.insert(".config/foo/a.conf".into(), home.join(".config/foo/a.conf"));
        app.ut_loaded.insert(".config".into());
        app.ut_expanded.insert(".config".into());
        app.rebuild_untracked_tree();
        app.tab = Tab::Untracked;
        app.sync_visible();
        // First visible = .config dir
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        match &app.mode {
            Mode::Popup(p) => {
                assert!(p.is_dir);
                assert_eq!(p.tab, Tab::Untracked);
                assert_eq!(p.actions.len(), 1);
                assert!(p.actions[0].0.contains("Add all"));
            }
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    // ── popup_move ──────────────────────────────────────────────────

    #[test]
    fn popup_move_skips_disabled() {
        let (mut app, repo, _home) = test_app();
        // File absent: Apply enabled, Backup disabled, Pull disabled, Delete enabled
        fs::write(repo.join("home/.bashrc"), "content").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        // Should start at Apply (idx 0)
        match &app.mode {
            Mode::Popup(p) => assert_eq!(p.selected, 0),
            _ => panic!("expected Popup"),
        }

        // Move down should skip disabled items to Delete (idx 3)
        app.popup_move(1);
        match &app.mode {
            Mode::Popup(p) => assert_eq!(p.selected, 3),
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    #[test]
    fn popup_move_stops_at_boundary() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "repo").unwrap();
        fs::write(home.join(".bashrc"), "system").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();

        // Try to go above first
        app.popup_move(-1);
        match &app.mode {
            Mode::Popup(p) => assert_eq!(p.selected, 0),
            _ => panic!("expected Popup"),
        }
        cleanup(&repo);
    }

    // ── execute_popup ───────────────────────────────────────────────

    #[test]
    fn execute_popup_apply_works() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "new").unwrap();
        fs::write(home.join(".bashrc"), "old").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();
        app.execute_popup();

        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(fs::read_to_string(home.join(".bashrc")).unwrap(), "new");
        cleanup(&repo);
    }

    #[test]
    fn execute_popup_add_untracked() {
        let (mut app, repo, home) = test_app();
        fs::write(home.join(".bashrc"), "content").unwrap();

        app.ut_files.insert(".bashrc".into(), home.join(".bashrc"));
        app.rebuild_untracked_tree();
        app.tab = Tab::Untracked;
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.open_popup();
        app.execute_popup();

        assert!(repo.join("home/.bashrc").exists());
        assert!(matches!(app.mode, Mode::Normal));
        cleanup(&repo);
    }

    #[test]
    fn execute_popup_not_in_popup_mode_noop() {
        let (mut app, repo, _) = test_app();
        app.mode = Mode::Normal;
        app.execute_popup(); // should not panic
        assert!(matches!(app.mode, Mode::Normal));
        cleanup(&repo);
    }
}
