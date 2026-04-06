mod input;
mod ops;
mod panel;
mod popup;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use anyhow::{bail, Result};
use ratatui::widgets::ListState;

use crate::link::Status;
use crate::scan::{self, Entry, UntrackedEntry};
use crate::tree::{self, TreeNode};

// ── Public types ─────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Tracked,
    Untracked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Apply,
    BackupApply,
    Pull,
    DeleteFromRepo,
    AddToRepo,
}

pub enum Mode {
    Normal,
    Popup(PopupState),
    Help,
}

pub struct PopupState {
    pub title: String,
    pub info_lines: Vec<String>,
    pub actions: Vec<(String, ActionKind, bool)>,
    pub selected: usize,
    pub(crate) entry_idx: usize,
    pub(crate) tab: Tab,
    pub(crate) is_dir: bool,
}

// ── Panel (diff / preview) ───────────────────────────────────────────

pub use panel::{DiffKind, DiffLine, PanelContent};

// ── App ──────────────────────────────────────────────────────────────

pub struct App {
    // Tracked
    pub entries: Vec<Entry>,
    pub tracked_tree: Vec<TreeNode>,
    pub(crate) tracked_set: HashSet<PathBuf>,

    // Untracked (lazy)
    pub untracked: Vec<UntrackedEntry>,
    pub untracked_tree: Vec<TreeNode>,
    pub(crate) ut_files: BTreeMap<String, PathBuf>,
    pub(crate) ut_dirs: BTreeSet<String>,
    pub(crate) ut_loaded: HashSet<String>,
    pub(crate) ut_expanded: HashSet<String>,

    // UI
    pub visible: Vec<usize>,
    pub cursor: usize,
    pub tab: Tab,
    pub mode: Mode,
    pub message: Option<(String, bool)>,
    pub list_state: ListState,
    pub panel: PanelContent,
    pub panel_scroll: usize,
    pub(crate) panel_key: Option<(Tab, usize)>,

    // Paths
    pub repo_root: PathBuf,
    pub home_dir: PathBuf,
}

impl App {
    pub fn new(repo_root: PathBuf) -> Result<Self> {
        let home_dir = match std::env::var("HOME") {
            Ok(h) => PathBuf::from(h),
            Err(_) => bail!("HOME not set"),
        };
        let mut app = Self {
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
            repo_root,
            home_dir,
        };
        app.refresh_tracked();
        app.init_untracked();
        Ok(app)
    }

    // ── Tracked scanning ─────────────────────────────────────────────

    pub(crate) fn refresh_tracked(&mut self) {
        let collapsed = self.save_tracked_collapsed();

        self.entries = scan::tracked(&self.repo_root, &self.home_dir);
        self.tracked_set = self.entries.iter().map(|e| e.system_path.clone()).collect();
        self.tracked_tree = tree::build(
            &self.entries.iter().enumerate()
                .map(|(i, e)| (e.display_name.clone(), i))
                .collect::<Vec<_>>(),
            &[],
        );

        self.restore_tracked_collapsed(&collapsed);
        if self.tab == Tab::Tracked {
            self.sync_visible();
        }
        self.panel_key = None;
    }

    fn save_tracked_collapsed(&self) -> HashSet<String> {
        self.tracked_tree.iter()
            .filter(|n| n.is_dir && !n.expanded)
            .map(|n| n.path.clone())
            .collect()
    }

    fn restore_tracked_collapsed(&mut self, collapsed: &HashSet<String>) {
        for n in &mut self.tracked_tree {
            if n.is_dir && collapsed.contains(&n.path) {
                n.expanded = false;
            }
        }
    }

    // ── Untracked (lazy) ─────────────────────────────────────────────

    pub(crate) fn init_untracked(&mut self) {
        self.ut_files.clear();
        self.ut_dirs.clear();
        self.ut_loaded.clear();

        for name in scan::top_level_dirs(&self.repo_root, &self.home_dir) {
            self.ut_dirs.insert(name);
        }

        let expanded: Vec<String> = self.ut_expanded.iter().cloned().collect();
        for dir in expanded {
            self.load_dir(&dir);
        }

        self.rebuild_untracked_tree();
    }

    pub(crate) fn load_dir(&mut self, display_path: &str) {
        if self.ut_loaded.contains(display_path) {
            return;
        }
        let system_path = self.home_dir.join(display_path);
        let (files, dirs) = scan::scan_dir(&system_path, &self.home_dir, &self.tracked_set);

        for (display, path) in files {
            self.ut_files.insert(display, path);
        }
        for display in dirs {
            self.ut_dirs.insert(display);
        }
        self.ut_loaded.insert(display_path.to_string());
    }

    pub(crate) fn rebuild_untracked_tree(&mut self) {
        self.untracked = self.ut_files.iter()
            .map(|(d, p)| UntrackedEntry { display_name: d.clone(), system_path: p.clone() })
            .collect();

        let files: Vec<(String, usize)> = self.untracked.iter()
            .enumerate()
            .map(|(i, e)| (e.display_name.clone(), i))
            .collect();
        let dirs: Vec<String> = self.ut_dirs.iter().cloned().collect();

        self.untracked_tree = tree::build(&files, &dirs);

        for node in &mut self.untracked_tree {
            if node.is_dir {
                node.expanded = self.ut_expanded.contains(&node.path);
            }
        }

        if self.tab == Tab::Untracked {
            self.sync_visible();
        }
        self.panel_key = None;
    }

    pub(crate) fn toggle_untracked_dir(&mut self, display_path: &str) {
        if self.ut_expanded.contains(display_path) {
            self.ut_expanded.remove(display_path);
        } else {
            self.load_dir(display_path);
            self.ut_expanded.insert(display_path.to_string());
        }
        self.rebuild_untracked_tree();
    }

    // ── Shared helpers ───────────────────────────────────────────────

    pub(crate) fn sync_visible(&mut self) {
        self.visible = tree::visible(self.current_tree());
        if self.visible.is_empty() {
            self.cursor = 0;
            self.list_state.select(None);
        } else {
            self.cursor = self.cursor.min(self.visible.len() - 1);
            self.list_state.select(Some(self.cursor));
        }
    }

    pub(crate) fn update_panel(&mut self) {
        let key = (self.tab, self.cursor);
        if self.panel_key == Some(key) { return; }
        self.panel_key = Some(key);
        self.panel_scroll = 0;
        self.panel = self.compute_panel();
    }

    // ── Accessors ────────────────────────────────────────────────────

    pub fn current_tree(&self) -> &[TreeNode] {
        match self.tab {
            Tab::Tracked => &self.tracked_tree,
            Tab::Untracked => &self.untracked_tree,
        }
    }

    pub(crate) fn selected_entry_idx(&self) -> Option<usize> {
        if self.visible.is_empty() { return None; }
        let node = &self.current_tree()[self.visible[self.cursor]];
        if node.is_dir { None } else { node.entry_idx }
    }

    pub(crate) fn selected_is_dir(&self) -> bool {
        if self.visible.is_empty() { return false; }
        self.current_tree()[self.visible[self.cursor]].is_dir
    }

    pub fn stats(&self) -> (usize, usize, usize) {
        let s = self.entries.iter().filter(|e| e.status == Status::Synced).count();
        let d = self.entries.iter().filter(|e| e.status == Status::Differs).count();
        let a = self.entries.iter().filter(|e| e.status == Status::Absent).count();
        (s, d, a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn test_app() -> (App, PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("doti_app_{}_{id}", std::process::id()));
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

    #[test]
    fn add_single_file_copies_to_repo() {
        let (mut app, repo, home) = test_app();
        let sys_file = home.join(".bashrc");
        fs::write(&sys_file, "# bash").unwrap();

        app.ut_files.insert(".bashrc".into(), sys_file);
        app.rebuild_untracked_tree();

        assert_eq!(app.untracked.len(), 1);
        app.do_add(0);

        assert!(repo.join("home/.bashrc").exists());
        assert_eq!(fs::read_to_string(repo.join("home/.bashrc")).unwrap(), "# bash");
        assert!(app.ut_files.is_empty());
        cleanup(&repo);
    }

    #[test]
    fn add_dir_adds_all_files() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(home.join(".config/foo")).unwrap();
        fs::write(home.join(".config/foo/a.conf"), "a").unwrap();
        fs::write(home.join(".config/foo/b.conf"), "b").unwrap();

        app.ut_dirs.insert(".config".into());
        app.ut_dirs.insert(".config/foo".into());
        app.ut_files.insert(".config/foo/a.conf".into(), home.join(".config/foo/a.conf"));
        app.ut_files.insert(".config/foo/b.conf".into(), home.join(".config/foo/b.conf"));
        app.ut_loaded.insert(".config".into());
        app.ut_loaded.insert(".config/foo".into());
        app.ut_expanded.insert(".config".into());
        app.ut_expanded.insert(".config/foo".into());
        app.rebuild_untracked_tree();

        app.tab = Tab::Untracked;
        app.sync_visible();
        let pos = app.visible.iter().position(|&i|
            app.untracked_tree[i].is_dir && app.untracked_tree[i].path == ".config/foo"
        ).unwrap();
        app.cursor = pos;
        app.list_state.select(Some(pos));

        app.do_add_dir();

        assert!(repo.join("home/.config/foo/a.conf").exists());
        assert!(repo.join("home/.config/foo/b.conf").exists());
        assert!(!app.ut_dirs.contains(".config/foo"));
        cleanup(&repo);
    }

    #[test]
    fn add_dir_cleans_folder_from_tree() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(home.join(".config/xsettingsd")).unwrap();
        fs::write(home.join(".config/xsettingsd/xsettingsd.conf"), "x").unwrap();

        app.ut_dirs.insert(".config".into());
        app.ut_dirs.insert(".config/xsettingsd".into());
        app.ut_dirs.insert(".config/fish".into());
        app.ut_dirs.insert(".config/kitty".into());
        app.ut_files.insert(".config/xsettingsd/xsettingsd.conf".into(),
            home.join(".config/xsettingsd/xsettingsd.conf"));
        app.ut_loaded.insert(".config".into());
        app.ut_loaded.insert(".config/xsettingsd".into());
        app.ut_expanded.insert(".config".into());
        app.ut_expanded.insert(".config/xsettingsd".into());
        app.rebuild_untracked_tree();

        app.tab = Tab::Untracked;
        app.sync_visible();
        let pos = app.visible.iter().position(|&i|
            app.untracked_tree[i].is_dir && app.untracked_tree[i].path == ".config/xsettingsd"
        ).unwrap();
        app.cursor = pos;
        app.list_state.select(Some(pos));
        app.do_add_dir();

        assert!(!app.ut_dirs.contains(".config/xsettingsd"));
        assert!(app.ut_dirs.contains(".config/fish"));
        assert!(app.ut_dirs.contains(".config/kitty"));
        cleanup(&repo);
    }

    #[test]
    fn add_dir_loads_deeply_nested_subdirs() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(home.join(".config/foo/bar/baz")).unwrap();
        fs::write(home.join(".config/foo/top.conf"), "top").unwrap();
        fs::write(home.join(".config/foo/bar/mid.conf"), "mid").unwrap();
        fs::write(home.join(".config/foo/bar/baz/deep.conf"), "deep").unwrap();

        app.ut_dirs.insert(".config".into());
        app.ut_dirs.insert(".config/foo".into());
        app.ut_loaded.insert(".config".into());
        app.ut_expanded.insert(".config".into());
        app.rebuild_untracked_tree();

        app.tab = Tab::Untracked;
        app.sync_visible();
        let pos = app.visible.iter().position(|&i|
            app.untracked_tree[i].is_dir && app.untracked_tree[i].path == ".config/foo"
        ).unwrap();
        app.cursor = pos;
        app.list_state.select(Some(pos));
        app.do_add_dir();

        assert!(repo.join("home/.config/foo/top.conf").exists());
        assert!(repo.join("home/.config/foo/bar/mid.conf").exists());
        assert!(repo.join("home/.config/foo/bar/baz/deep.conf").exists());
        cleanup(&repo);
    }

    #[test]
    fn add_dir_loads_subdirs_even_when_dir_already_expanded() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(home.join(".config/foo/bar")).unwrap();
        fs::write(home.join(".config/foo/a.conf"), "a").unwrap();
        fs::write(home.join(".config/foo/bar/b.conf"), "b").unwrap();

        app.ut_dirs.insert(".config".into());
        app.ut_dirs.insert(".config/foo".into());
        app.ut_dirs.insert(".config/foo/bar".into());
        app.ut_files.insert(".config/foo/a.conf".into(), home.join(".config/foo/a.conf"));
        app.ut_loaded.insert(".config".into());
        app.ut_loaded.insert(".config/foo".into());
        app.ut_expanded.insert(".config".into());
        app.ut_expanded.insert(".config/foo".into());
        app.rebuild_untracked_tree();

        app.tab = Tab::Untracked;
        app.sync_visible();
        let pos = app.visible.iter().position(|&i|
            app.untracked_tree[i].is_dir && app.untracked_tree[i].path == ".config/foo"
        ).unwrap();
        app.cursor = pos;
        app.list_state.select(Some(pos));
        app.do_add_dir();

        assert!(repo.join("home/.config/foo/a.conf").exists());
        assert!(repo.join("home/.config/foo/bar/b.conf").exists());
        cleanup(&repo);
    }

    #[test]
    fn execute_popup_file_not_treated_as_dir() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "repo_a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "repo_b").unwrap();
        fs::write(home.join(".config/a.conf"), "sys_a_different").unwrap();
        fs::write(home.join(".config/b.conf"), "sys_b_different").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();
        app.cursor = 1;
        app.list_state.select(Some(1));

        app.open_popup();
        if let Mode::Popup(ref p) = app.mode {
            assert!(!p.is_dir, "file popup should have is_dir=false");
        }
        app.execute_popup();

        let msg = app.message.as_ref().unwrap().0.clone();
        assert!(msg.contains("Applied"), "should apply single file: {msg}");
        assert_eq!(fs::read_to_string(home.join(".config/a.conf")).unwrap(), "repo_a");
        assert_eq!(fs::read_to_string(home.join(".config/b.conf")).unwrap(), "sys_b_different");
        cleanup(&repo);
    }

    #[test]
    fn cleanup_preserves_unloaded_dirs() {
        let (mut app, repo, _home) = test_app();
        app.ut_dirs.insert(".config".into());
        app.ut_dirs.insert(".config/fish".into());
        app.ut_dirs.insert(".config/kitty".into());
        app.cleanup_empty_dirs();

        assert!(app.ut_dirs.contains(".config"));
        assert!(app.ut_dirs.contains(".config/fish"));
        assert!(app.ut_dirs.contains(".config/kitty"));
        cleanup(&repo);
    }

    #[test]
    fn cleanup_removes_loaded_empty_dir() {
        let (mut app, repo, _home) = test_app();
        app.ut_dirs.insert(".config".into());
        app.ut_dirs.insert(".config/empty".into());
        app.ut_dirs.insert(".config/fish".into());
        app.ut_loaded.insert(".config/empty".into());
        app.cleanup_empty_dirs();

        assert!(!app.ut_dirs.contains(".config/empty"));
        assert!(app.ut_dirs.contains(".config"));
        assert!(app.ut_dirs.contains(".config/fish"));
        cleanup(&repo);
    }

    #[test]
    fn delete_cleans_empty_repo_parents() {
        let (mut app, repo, _home) = test_app();
        let repo_file = repo.join("home/.config/foo/only.conf");
        fs::create_dir_all(repo_file.parent().unwrap()).unwrap();
        fs::write(&repo_file, "x").unwrap();

        app.refresh_tracked();
        assert_eq!(app.entries.len(), 1);
        app.do_delete(0);

        assert!(!repo_file.exists());
        assert!(!repo.join("home/.config/foo").exists());
        assert!(!repo.join("home/.config").exists());
        cleanup(&repo);
    }

    #[test]
    fn bulk_apply_applies_all_differs() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "repo_a").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "repo_b").unwrap();
        fs::write(home.join(".config/a.conf"), "old_a").unwrap();
        fs::write(home.join(".config/b.conf"), "old_b").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));

        app.do_bulk_tracked(ActionKind::Apply);

        assert_eq!(fs::read_to_string(home.join(".config/a.conf")).unwrap(), "repo_a");
        assert_eq!(fs::read_to_string(home.join(".config/b.conf")).unwrap(), "repo_b");
        cleanup(&repo);
    }

    #[test]
    fn bulk_apply_skips_synced() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "same").unwrap();
        fs::write(home.join(".config/a.conf"), "same").unwrap();
        fs::write(repo.join("home/.config/b.conf"), "repo_b").unwrap();
        fs::write(home.join(".config/b.conf"), "old_b").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();
        app.cursor = 0;
        app.list_state.select(Some(0));
        app.do_bulk_tracked(ActionKind::Apply);

        let msg = app.message.as_ref().unwrap().0.clone();
        assert!(msg.contains("skipped"), "should report skipped: {msg}");
        cleanup(&repo);
    }
}
