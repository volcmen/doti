use std::fs;
use std::path::Path;

use similar::{ChangeTag, TextDiff};

use crate::link::Status;

use super::{App, Tab};

// ── Panel types ──────────────────────────────────────────────────────

pub enum PanelContent {
    Diff { lines: Vec<DiffLine> },
    Preview { lines: Vec<String>, label: String },
    Info(Vec<String>),
    Empty,
}

pub struct DiffLine {
    pub text: String,
    pub kind: DiffKind,
}

#[derive(Clone, Copy)]
pub enum DiffKind {
    Context,
    Added,
    Removed,
    Header,
}

impl PanelContent {
    pub fn len(&self) -> usize {
        match self {
            Self::Diff { lines } => lines.len(),
            Self::Preview { lines, .. } => lines.len(),
            Self::Info(lines) => lines.len(),
            Self::Empty => 0,
        }
    }
}

// ── Panel computation ────────────────────────────────────────────────

impl App {
    pub(crate) fn compute_panel(&self) -> PanelContent {
        if self.visible.is_empty() { return PanelContent::Empty; }
        let node = &self.current_tree()[self.visible[self.cursor]];

        if node.is_dir {
            let prefix = format!("{}/", node.path);
            return match self.tab {
                Tab::Tracked => {
                    let children: Vec<_> = self.entries.iter()
                        .filter(|e| e.display_name.starts_with(&prefix)).collect();
                    let synced = children.iter().filter(|e| e.status == Status::Synced).count();
                    PanelContent::Info(vec![
                        format!(" {}/", node.path),
                        format!(" {synced}/{} synced", children.len()),
                    ])
                }
                Tab::Untracked => {
                    let loaded = self.ut_loaded.contains(&node.path);
                    let count = self.untracked.iter()
                        .filter(|e| e.display_name.starts_with(&prefix)).count();
                    let hint = if loaded { "scanned" } else { "expand to scan" };
                    PanelContent::Info(vec![
                        format!(" {}/", node.path),
                        format!(" {count} files ({hint})"),
                    ])
                }
            };
        }

        let Some(idx) = node.entry_idx else { return PanelContent::Empty; };

        match self.tab {
            Tab::Tracked => {
                let e = &self.entries[idx];
                match e.status {
                    Status::Differs => make_diff(&e.repo_path, &e.system_path),
                    Status::Synced => make_preview(&e.system_path, "Preview (synced)"),
                    Status::Absent => make_preview(&e.repo_path, "Preview (repo only)"),
                }
            }
            Tab::Untracked => {
                let e = &self.untracked[idx];
                make_preview(&e.system_path, "Preview")
            }
        }
    }
}

// ── Diff / Preview builders ──────────────────────────────────────────

fn make_diff(repo_path: &Path, system_path: &Path) -> PanelContent {
    let repo = fs::read_to_string(repo_path).unwrap_or_default();
    let system = fs::read_to_string(system_path).unwrap_or_default();

    if repo == system {
        return make_preview(repo_path, "Preview (identical)");
    }

    let diff = TextDiff::from_lines(&repo, &system);
    let mut lines = vec![
        DiffLine { text: "--- repo".into(), kind: DiffKind::Header },
        DiffLine { text: "+++ system".into(), kind: DiffKind::Header },
    ];

    for (i, group) in diff.grouped_ops(3).iter().enumerate() {
        if i > 0 {
            lines.push(DiffLine { text: " \u{2500}\u{2500}\u{2500}".into(), kind: DiffKind::Header });
        }
        for op in group {
            for change in diff.iter_changes(op) {
                let (kind, sign) = match change.tag() {
                    ChangeTag::Equal => (DiffKind::Context, ' '),
                    ChangeTag::Delete => (DiffKind::Removed, '-'),
                    ChangeTag::Insert => (DiffKind::Added, '+'),
                };
                lines.push(DiffLine {
                    text: format!("{sign} {}", change.value().trim_end_matches('\n')),
                    kind,
                });
            }
        }
    }

    PanelContent::Diff { lines }
}

fn make_preview(path: &Path, label: &str) -> PanelContent {
    match fs::read(path) {
        Ok(bytes) => {
            let check = bytes.len().min(8192);
            if bytes[..check].contains(&0) {
                return PanelContent::Info(vec![
                    format!(" {}", path.file_name().unwrap_or_default().to_string_lossy()),
                    format!(" (binary file, {} bytes)", bytes.len()),
                ]);
            }
            let content = String::from_utf8_lossy(&bytes);
            PanelContent::Preview {
                lines: content.lines().take(1000).map(String::from).collect(),
                label: label.into(),
            }
        }
        Err(_) => PanelContent::Info(vec![format!(" (cannot read {})", path.display())]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::path::PathBuf;

    use ratatui::widgets::ListState;

    use crate::app::Mode;
    use crate::scan;

    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn test_app() -> (App, PathBuf, PathBuf) {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("doti_panel_{}_{id}", std::process::id()));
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

    // ── PanelContent::len ───────────────────────────────────────────

    #[test]
    fn len_empty() {
        assert_eq!(PanelContent::Empty.len(), 0);
    }

    #[test]
    fn len_info() {
        let p = PanelContent::Info(vec!["a".into(), "b".into()]);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn len_preview() {
        let p = PanelContent::Preview {
            lines: vec!["line1".into(), "line2".into(), "line3".into()],
            label: "test".into(),
        };
        assert_eq!(p.len(), 3);
    }

    #[test]
    fn len_diff() {
        let p = PanelContent::Diff {
            lines: vec![
                DiffLine { text: "--- repo".into(), kind: DiffKind::Header },
                DiffLine { text: "+++ system".into(), kind: DiffKind::Header },
            ],
        };
        assert_eq!(p.len(), 2);
    }

    // ── make_preview ────────────────────────────────────────────────

    #[test]
    fn preview_text_file() {
        let (_, repo, _home) = test_app();
        let f = repo.join("test.txt");
        fs::write(&f, "line1\nline2\nline3").unwrap();

        let panel = make_preview(&f, "Test");
        match panel {
            PanelContent::Preview { lines, label } => {
                assert_eq!(label, "Test");
                assert_eq!(lines, vec!["line1", "line2", "line3"]);
            }
            _ => panic!("expected Preview"),
        }
        cleanup(&repo);
    }

    #[test]
    fn preview_binary_file() {
        let (_, repo, _home) = test_app();
        let f = repo.join("binary.bin");
        let mut data = vec![0u8; 100];
        data[0] = 0; // null byte makes it binary
        fs::write(&f, &data).unwrap();

        let panel = make_preview(&f, "Test");
        match panel {
            PanelContent::Info(lines) => {
                assert!(lines[1].contains("binary file"));
                assert!(lines[1].contains("100 bytes"));
            }
            _ => panic!("expected Info for binary"),
        }
        cleanup(&repo);
    }

    #[test]
    fn preview_nonexistent_file() {
        let panel = make_preview(Path::new("/tmp/doti_nonexistent_file_xyz"), "Test");
        match panel {
            PanelContent::Info(lines) => {
                assert!(lines[0].contains("cannot read"));
            }
            _ => panic!("expected Info for missing file"),
        }
    }

    #[test]
    fn preview_empty_file() {
        let (_, repo, _home) = test_app();
        let f = repo.join("empty.txt");
        fs::write(&f, "").unwrap();

        let panel = make_preview(&f, "Empty");
        match panel {
            PanelContent::Preview { lines, .. } => {
                assert!(lines.is_empty());
            }
            _ => panic!("expected Preview"),
        }
        cleanup(&repo);
    }

    // ── make_diff ───────────────────────────────────────────────────

    #[test]
    fn diff_identical_files_returns_preview() {
        let (_, repo, _home) = test_app();
        let a = repo.join("a.txt");
        let b = repo.join("b.txt");
        fs::write(&a, "same content").unwrap();
        fs::write(&b, "same content").unwrap();

        let panel = make_diff(&a, &b);
        match panel {
            PanelContent::Preview { label, .. } => {
                assert!(label.contains("identical"));
            }
            _ => panic!("expected Preview for identical files"),
        }
        cleanup(&repo);
    }

    #[test]
    fn diff_different_files_returns_diff() {
        let (_, repo, _home) = test_app();
        let a = repo.join("a.txt");
        let b = repo.join("b.txt");
        fs::write(&a, "repo line\n").unwrap();
        fs::write(&b, "system line\n").unwrap();

        let panel = make_diff(&a, &b);
        match panel {
            PanelContent::Diff { lines } => {
                assert!(lines.len() >= 2); // at least headers
                assert_eq!(lines[0].text, "--- repo");
                assert_eq!(lines[1].text, "+++ system");
                // Should have removed and added lines
                let has_removed = lines.iter().any(|l| matches!(l.kind, DiffKind::Removed));
                let has_added = lines.iter().any(|l| matches!(l.kind, DiffKind::Added));
                assert!(has_removed);
                assert!(has_added);
            }
            _ => panic!("expected Diff"),
        }
        cleanup(&repo);
    }

    // ── compute_panel ───────────────────────────────────────────────

    #[test]
    fn compute_panel_empty_visible() {
        let (app, repo, _home) = test_app();
        let panel = app.compute_panel();
        assert_eq!(panel.len(), 0);
        cleanup(&repo);
    }

    #[test]
    fn compute_panel_tracked_synced_file() {
        let (mut app, repo, home) = test_app();
        fs::write(repo.join("home/.bashrc"), "content").unwrap();
        fs::write(home.join(".bashrc"), "content").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();

        // Move cursor to the file (not the dir if any)
        for (i, &vi) in app.visible.iter().enumerate() {
            if !app.tracked_tree[vi].is_dir {
                app.cursor = i;
                break;
            }
        }

        let panel = app.compute_panel();
        match panel {
            PanelContent::Preview { label, .. } => {
                assert!(label.contains("synced"));
            }
            _ => panic!("expected Preview for synced file"),
        }
        cleanup(&repo);
    }

    #[test]
    fn compute_panel_tracked_dir_shows_info() {
        let (mut app, repo, home) = test_app();
        fs::create_dir_all(repo.join("home/.config")).unwrap();
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::write(repo.join("home/.config/a.conf"), "x").unwrap();
        fs::write(home.join(".config/a.conf"), "x").unwrap();

        app.refresh_tracked();
        app.tab = Tab::Tracked;
        app.sync_visible();
        // First visible should be the .config dir
        app.cursor = 0;

        let panel = app.compute_panel();
        match panel {
            PanelContent::Info(lines) => {
                assert!(lines[0].contains(".config/"));
                assert!(lines[1].contains("synced"));
            }
            _ => panic!("expected Info for directory"),
        }
        cleanup(&repo);
    }
}
