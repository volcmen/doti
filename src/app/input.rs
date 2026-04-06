use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{ActionKind, App, Mode, Tab};

impl App {
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        match self.mode {
            Mode::Normal => self.handle_normal(key),
            Mode::Popup(_) => { self.handle_popup(key); false }
            Mode::Help => {
                self.mode = Mode::Normal;
                false
            }
        }
    }

    fn handle_normal(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
            _ => {}
        }
        self.message = None;
        let vlen = self.visible.len();

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.list_state.select(Some(self.cursor));
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.cursor < vlen.saturating_sub(1) {
                    self.cursor += 1;
                    self.list_state.select(Some(self.cursor));
                }
            }
            KeyCode::Home | KeyCode::Char('g') => {
                if vlen > 0 { self.cursor = 0; self.list_state.select(Some(0)); }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if vlen > 0 { self.cursor = vlen - 1; self.list_state.select(Some(self.cursor)); }
            }
            // Tree
            KeyCode::Left | KeyCode::Char('h') => {
                if vlen > 0 {
                    if self.selected_is_dir() { self.collapse_or_parent(); }
                    else { self.go_to_parent(); }
                }
            }
            KeyCode::Right => {
                if vlen > 0 && self.selected_is_dir() { self.expand_dir(); }
            }
            KeyCode::Char(' ') if vlen > 0 && self.selected_is_dir() => {
                self.toggle_dir();
            }
            KeyCode::Enter if vlen > 0 => self.open_popup(),
            // Panel scroll
            KeyCode::Char('J') | KeyCode::PageDown => {
                let max = self.panel.len().saturating_sub(1);
                self.panel_scroll = self.panel_scroll.saturating_add(3).min(max);
            }
            KeyCode::Char('K') | KeyCode::PageUp => {
                self.panel_scroll = self.panel_scroll.saturating_sub(3);
            }
            // Tabs
            KeyCode::Tab | KeyCode::BackTab => {
                self.tab = match self.tab {
                    Tab::Tracked => Tab::Untracked,
                    Tab::Untracked => Tab::Tracked,
                };
                self.cursor = 0;
                self.sync_visible();
            }
            // Quick actions — tracked
            KeyCode::Char('l') if self.tab == Tab::Tracked => {
                if self.selected_is_dir() { self.do_bulk_tracked(ActionKind::Apply); }
                else if let Some(i) = self.selected_entry_idx() { self.do_apply(i); }
            }
            KeyCode::Char('b') if self.tab == Tab::Tracked => {
                if self.selected_is_dir() { self.do_bulk_tracked(ActionKind::BackupApply); }
                else if let Some(i) = self.selected_entry_idx() { self.do_backup_apply(i); }
            }
            KeyCode::Char('p') if self.tab == Tab::Tracked => {
                if self.selected_is_dir() { self.do_bulk_tracked(ActionKind::Pull); }
                else if let Some(i) = self.selected_entry_idx() { self.do_pull(i); }
            }
            KeyCode::Char('d') if self.tab == Tab::Tracked => {
                if self.selected_is_dir() { self.do_bulk_tracked(ActionKind::DeleteFromRepo); }
                else if let Some(i) = self.selected_entry_idx() { self.do_delete(i); }
            }
            // Quick actions — untracked
            KeyCode::Char('a') if self.tab == Tab::Untracked => {
                if self.selected_is_dir() { self.do_add_dir(); }
                else if let Some(i) = self.selected_entry_idx() { self.do_add(i); }
            }
            KeyCode::Char('r') => {
                self.refresh_tracked();
                self.init_untracked();
            }
            KeyCode::Char('?') => {
                self.mode = Mode::Help;
            }
            _ => {}
        }

        self.update_panel();
        false
    }

    fn handle_popup(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.mode = Mode::Normal,
            KeyCode::Up | KeyCode::Char('k') => self.popup_move(-1),
            KeyCode::Down | KeyCode::Char('j') => self.popup_move(1),
            KeyCode::Enter => self.execute_popup(),
            _ => {}
        }
    }

    // ── Tree ops ─────────────────────────────────────────────────────

    fn toggle_dir(&mut self) {
        if self.visible.is_empty() { return; }
        let ti = self.visible[self.cursor];
        if !self.current_tree()[ti].is_dir { return; }
        let path = self.current_tree()[ti].path.clone();

        match self.tab {
            Tab::Untracked => self.toggle_untracked_dir(&path),
            Tab::Tracked => {
                self.tracked_tree[ti].expanded = !self.tracked_tree[ti].expanded;
                self.sync_visible();
            }
        }
    }

    fn expand_dir(&mut self) {
        if self.visible.is_empty() { return; }
        let ti = self.visible[self.cursor];
        if !self.current_tree()[ti].is_dir { return; }

        match self.tab {
            Tab::Untracked => {
                let path = self.untracked_tree[ti].path.clone();
                if !self.ut_expanded.contains(&path) {
                    self.toggle_untracked_dir(&path);
                }
            }
            Tab::Tracked => {
                self.tracked_tree[ti].expanded = true;
                self.sync_visible();
            }
        }
    }

    fn collapse_or_parent(&mut self) {
        if self.visible.is_empty() { return; }
        let ti = self.visible[self.cursor];
        let t = self.current_tree();
        let is_expanded = t[ti].is_dir && t[ti].expanded;

        if is_expanded {
            let path = t[ti].path.clone();
            match self.tab {
                Tab::Untracked => self.toggle_untracked_dir(&path),
                Tab::Tracked => {
                    self.tracked_tree[ti].expanded = false;
                    self.sync_visible();
                }
            }
        } else {
            self.go_to_parent();
        }
    }

    fn go_to_parent(&mut self) {
        if self.visible.is_empty() { return; }
        let ti = self.visible[self.cursor];
        let depth = self.current_tree()[ti].depth;
        if depth == 0 { return; }

        let target = {
            let tree = self.current_tree();
            (0..self.cursor).rev().find(|&i| {
                let n = &tree[self.visible[i]];
                n.is_dir && n.depth < depth
            })
        };
        if let Some(idx) = target {
            self.cursor = idx;
            self.list_state.select(Some(idx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::fs;
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::widgets::ListState;

    use crate::app::{Mode, PanelContent};
    use crate::scan;

    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn test_app() -> (App, PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("doti_input_{}_{id}", std::process::id()));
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

    fn cleanup(repo: &std::path::Path) {
        let base = repo.parent().unwrap();
        let _ = fs::remove_dir_all(base);
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn key_ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    // ── Quit keys ───────────────────────────────────────────────────

    #[test]
    fn q_quits() {
        let (mut app, repo, _) = test_app();
        assert!(app.handle_key(key(KeyCode::Char('q'))));
        cleanup(&repo);
    }

    #[test]
    fn esc_quits() {
        let (mut app, repo, _) = test_app();
        assert!(app.handle_key(key(KeyCode::Esc)));
        cleanup(&repo);
    }

    #[test]
    fn ctrl_c_quits() {
        let (mut app, repo, _) = test_app();
        assert!(app.handle_key(key_ctrl(KeyCode::Char('c'))));
        cleanup(&repo);
    }

    // ── Navigation ──────────────────────────────────────────────────

    #[test]
    fn j_moves_down() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "b").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.cursor, 1);

        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.cursor, 2);
        cleanup(&repo);
    }

    #[test]
    fn k_moves_up() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "b").unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 2;
        app.list_state.select(Some(2));

        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.cursor, 1);

        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.cursor, 0);
        cleanup(&repo);
    }

    #[test]
    fn cursor_doesnt_go_below_zero() {
        let (mut app, repo, _) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();
        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.cursor, 0);
        cleanup(&repo);
    }

    #[test]
    fn cursor_doesnt_exceed_visible() {
        let (mut app, repo, _) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();
        app.refresh_tracked();
        app.sync_visible();
        let max = app.visible.len() - 1;
        app.cursor = max;
        app.list_state.select(Some(max));

        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.cursor, max);
        cleanup(&repo);
    }

    #[test]
    fn g_goes_home() {
        let (mut app, repo, _) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "b").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 2;
        app.list_state.select(Some(2));

        app.handle_key(key(KeyCode::Char('g')));
        assert_eq!(app.cursor, 0);
        cleanup(&repo);
    }

    #[test]
    fn shift_g_goes_end() {
        let (mut app, repo, _) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "b").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.handle_key(key(KeyCode::Char('G')));
        assert_eq!(app.cursor, app.visible.len() - 1);
        cleanup(&repo);
    }

    // ── Tab switching ───────────────────────────────────────────────

    #[test]
    fn tab_switches_to_untracked() {
        let (mut app, repo, _) = test_app();
        assert_eq!(app.tab, Tab::Tracked);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.tab, Tab::Untracked);
        cleanup(&repo);
    }

    #[test]
    fn tab_toggles_back() {
        let (mut app, repo, _) = test_app();
        app.handle_key(key(KeyCode::Tab));
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.tab, Tab::Tracked);
        cleanup(&repo);
    }

    #[test]
    fn tab_resets_cursor() {
        let (mut app, repo, _) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "a").unwrap();
        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 1;
        app.list_state.select(Some(1));

        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.cursor, 0);
        cleanup(&repo);
    }

    // ── Help mode ───────────────────────────────────────────────────

    #[test]
    fn question_mark_opens_help() {
        let (mut app, repo, _) = test_app();
        app.handle_key(key(KeyCode::Char('?')));
        assert!(matches!(app.mode, Mode::Help));
        cleanup(&repo);
    }

    #[test]
    fn any_key_closes_help() {
        let (mut app, repo, _) = test_app();
        app.mode = Mode::Help;
        let quit = app.handle_key(key(KeyCode::Char('x')));
        assert!(!quit);
        assert!(matches!(app.mode, Mode::Normal));
        cleanup(&repo);
    }

    // ── Panel scroll ────────────────────────────────────────────────

    #[test]
    fn shift_j_scrolls_panel_down() {
        let (mut app, repo, home) = test_app();
        // Need a file so update_panel produces content with enough lines
        let content: String = (0..50).map(|i| format!("line {i}\n")).collect();
        fs::write(repo.join("home/.bashrc"), &content).unwrap();
        fs::write(home.join(".bashrc"), &content).unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.update_panel(); // sets panel_key, panel_scroll=0
        assert_eq!(app.panel_scroll, 0);

        // Now J should scroll without resetting (panel_key unchanged)
        app.handle_key(key(KeyCode::Char('J')));
        assert_eq!(app.panel_scroll, 3);

        app.handle_key(key(KeyCode::Char('J')));
        assert_eq!(app.panel_scroll, 6);
        cleanup(&repo);
    }

    #[test]
    fn shift_k_scrolls_panel_up() {
        let (mut app, repo, home) = test_app();
        let content: String = (0..50).map(|i| format!("line {i}\n")).collect();
        fs::write(repo.join("home/.bashrc"), &content).unwrap();
        fs::write(home.join(".bashrc"), &content).unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.update_panel();

        // Scroll down first, then up
        app.panel_scroll = 10;
        app.handle_key(key(KeyCode::Char('K')));
        assert_eq!(app.panel_scroll, 7);
        cleanup(&repo);
    }

    #[test]
    fn shift_k_doesnt_go_negative() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();
        fs::write(home.join(".bashrc"), "x").unwrap();

        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.update_panel();

        app.panel_scroll = 1;
        app.handle_key(key(KeyCode::Char('K')));
        assert_eq!(app.panel_scroll, 0);
        cleanup(&repo);
    }

    // ── Popup handling ──────────────────────────────────────────────

    #[test]
    fn enter_opens_popup() {
        let (mut app, repo, _) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();
        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::Popup(_)));
        cleanup(&repo);
    }

    #[test]
    fn esc_closes_popup() {
        let (mut app, repo, _) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();
        app.refresh_tracked();
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::Popup(_)));

        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(app.mode, Mode::Normal));
        cleanup(&repo);
    }

    // ── Message cleared on navigation ───────────────────────────────

    #[test]
    fn navigation_clears_message() {
        let (mut app, repo, _) = test_app();
        fs::write(repo.join("home/.bashrc"), "x").unwrap();
        app.refresh_tracked();
        app.sync_visible();
        app.message = Some(("test".into(), false));

        app.handle_key(key(KeyCode::Char('j')));
        assert!(app.message.is_none());
        cleanup(&repo);
    }

    // ── Refresh ─────────────────────────────────────────────────────

    #[test]
    fn r_refreshes() {
        let (mut app, repo, _) = test_app();
        app.handle_key(key(KeyCode::Char('r')));
        // Just verifying it doesn't panic
        assert!(matches!(app.mode, Mode::Normal));
        cleanup(&repo);
    }
}
