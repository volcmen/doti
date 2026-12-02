//! All UI state. Selection, marks, collapsed sets and scroll anchors are keyed
//! by `RelPath`, never by row index; rows are recomputed from the model.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::fsops::{Child, ChildKind, OpKind, Plan, UndoPlan};
use crate::model::{Entry, RelPath, Snapshot, Status};
use crate::text::{DiffLine, sanitize_line};

/// How long info and success notices stay on screen.
pub(crate) const NOTICE_MS: u64 = 6000;
/// After an operation finishes, action keys are ignored for this long so a
/// held key cannot chain one action after another.
pub(crate) const ACTION_LOCK_MS: u64 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Tab {
    Tracked,
    Untracked,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Tab::Tracked => "Tracked",
            Tab::Untracked => "Untracked",
        }
    }
}

/// Paths and labels the UI needs; resolved before the terminal is touched.
#[derive(Clone, Debug)]
pub(crate) struct Paths {
    pub home: PathBuf,
    pub repo_home: PathBuf,
    /// Repo path for the header (home collapsed to `~`).
    pub repo_label: String,
    /// Backup directory for the confirm dialog.
    pub backups_label: String,
}

/// Printable, single-line version of a name or path.
pub(crate) fn safe(s: &str) -> String {
    sanitize_line(s, 1)
}

pub(crate) fn rel_text(rel: &RelPath) -> String {
    safe(&rel.display())
}

// ---- rows ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Agg {
    pub files: usize,
    pub differs: usize,
    pub absent: usize,
    pub blocked: usize,
}

impl Agg {
    fn add(&mut self, e: &Entry) {
        self.files += 1;
        match e.status {
            Status::Synced => {}
            Status::Differs(_) => self.differs += 1,
            Status::Absent => self.absent += 1,
            Status::Blocked(_) => self.blocked += 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirNote {
    Loading,
    Empty,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Dir {
        open: bool,
        agg: Agg,
        note: Option<DirNote>,
    },
    File,
    Symlink,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub rel: RelPath,
    pub name: String,
    pub depth: usize,
    pub kind: RowKind,
    /// Size of an untracked file.
    pub size: Option<u64>,
}

impl Row {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, RowKind::Dir { .. })
    }

    pub fn is_markable_file(&self) -> bool {
        matches!(self.kind, RowKind::File)
    }
}

fn row_name(rel: &RelPath) -> String {
    safe(&rel.file_name().to_string_lossy())
}

#[derive(Default)]
pub(crate) struct TreeView {
    pub rows: Vec<Row>,
    pub selected: Option<RelPath>,
    pub marked: BTreeSet<RelPath>,
    pub filter: String,
    /// First visible row; adjusted by the renderer to keep the selection in view.
    pub offset: Cell<usize>,
}

impl TreeView {
    pub fn index(&self) -> Option<usize> {
        let sel = self.selected.as_ref()?;
        self.rows.iter().position(|r| &r.rel == sel)
    }

    pub fn selected_row(&self) -> Option<&Row> {
        self.index().and_then(|i| self.rows.get(i))
    }

    pub fn select_index(&mut self, i: usize) {
        if let Some(r) = self.rows.get(i.min(self.rows.len().saturating_sub(1))) {
            self.selected = Some(r.rel.clone());
        }
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let cur = self.index().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, self.rows.len() as isize - 1);
        self.select_index(next as usize);
    }

    /// Install new rows and restore the selection: same path if it survives,
    /// else the first surviving row after it in path order, else the last row.
    pub fn set_rows(&mut self, rows: Vec<Row>) {
        let prev = self.selected.take();
        self.rows = rows;
        self.selected = match prev {
            Some(p) => {
                if self.rows.iter().any(|r| r.rel == p) {
                    Some(p)
                } else {
                    self.rows
                        .iter()
                        .find(|r| r.rel > p)
                        .or_else(|| self.rows.last())
                        .map(|r| r.rel.clone())
                }
            }
            None => self.rows.first().map(|r| r.rel.clone()),
        };
    }

    pub fn filter_active(&self) -> bool {
        !self.filter.is_empty()
    }
}

// ---- untracked side -----------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) enum Listing {
    Loaded(Vec<Child>),
    Failed(String),
}

#[derive(Default)]
pub(crate) struct UntrackedData {
    pub show_all: bool,
    pub expanded: BTreeSet<RelPath>,
    pub listings: BTreeMap<Option<RelPath>, Listing>,
    pub pending: BTreeSet<Option<RelPath>>,
}

// ---- preview ------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewKey {
    pub tab: Tab,
    pub rel: RelPath,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Plain,
    Dim,
    Good,
    Warn,
    Bad,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewBody {
    Diff(Vec<DiffLine>),
    Text {
        lines: Vec<String>,
        note: Option<String>,
    },
    Notice(Vec<(Tone, String)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewData {
    /// `Diff`, `Preview`, `Repo file`, ...
    pub label: &'static str,
    /// Right-hand part of the title (`system changed`, `3.2 KiB`, ...).
    pub detail: Option<String>,
    pub body: PreviewBody,
}

/// Width of a line-number column: at least three so short files do not look cramped.
fn num_width(n: usize) -> usize {
    n.max(1).to_string().len().max(3)
}

impl PreviewData {
    pub fn notice(label: &'static str, lines: Vec<(Tone, String)>) -> PreviewData {
        PreviewData {
            label,
            detail: None,
            body: PreviewBody::Notice(lines),
        }
    }

    pub fn line_count(&self) -> usize {
        match &self.body {
            PreviewBody::Diff(l) => l.len(),
            PreviewBody::Text { lines, note } => lines.len() + usize::from(note.is_some()),
            PreviewBody::Notice(l) => l.len(),
        }
    }

    /// Width of the line-number gutter (kept fixed while scrolling sideways).
    pub fn gutter_width(&self) -> usize {
        match &self.body {
            PreviewBody::Diff(lines) => {
                let max = lines
                    .iter()
                    .flat_map(|l| [l.old_no, l.new_no])
                    .flatten()
                    .max()
                    .unwrap_or(0);
                // " old new sign " (space, old, space, new, space, sign, space)
                2 * num_width(max) + 5
            }
            PreviewBody::Text { lines, .. } => num_width(lines.len()) + 4,
            PreviewBody::Notice(_) => 0,
        }
    }

    /// Display width of the widest text line (without the gutter).
    pub fn text_width(&self) -> usize {
        use unicode_width::UnicodeWidthStr;
        match &self.body {
            PreviewBody::Diff(l) => l.iter().map(|l| l.text.width()).max().unwrap_or(0),
            PreviewBody::Text { lines, .. } => lines.iter().map(|l| l.width()).max().unwrap_or(0),
            PreviewBody::Notice(l) => l.iter().map(|(_, t)| t.width()).max().unwrap_or(0),
        }
    }
}

pub(crate) struct PreviewPane {
    /// The key last asked for (what the selection currently wants).
    pub wanted: Option<PreviewKey>,
    pub generation: u64,
    pub shown: Option<(PreviewKey, Arc<PreviewData>)>,
    pub scroll_y: usize,
    pub scroll_x: usize,
    pub zoom: bool,
}

// ---- modes --------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Focus {
    Cancel,
    Confirm,
}

#[derive(Clone, Debug)]
pub(crate) enum ConfirmKind {
    Plan { kind: OpKind, plan: Plan },
    Undo(UndoPlan),
}

#[derive(Clone, Debug)]
pub(crate) struct ConfirmState {
    pub what: ConfirmKind,
    pub focus: Focus,
    pub scroll: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct ResultState {
    pub title: String,
    pub lines: Vec<(Tone, String, String)>,
    pub scroll: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuItem {
    Apply,
    Add,
    Pull,
    Edit,
    Untrack,
}

#[derive(Clone, Debug)]
pub(crate) enum Mode {
    Normal,
    Filter,
    Menu { items: Vec<MenuItem>, cursor: usize },
    Confirm(Box<ConfirmState>),
    Result(ResultState),
    Help { scroll: usize },
}

impl Mode {
    pub fn is_normal(&self) -> bool {
        matches!(self, Mode::Normal)
    }
}

// ---- notices and busy ---------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    pub text: String,
    pub level: Level,
    /// `None`: stays until the next key press (errors).
    pub expires_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Planning,
    Executing,
    Undoing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Busy {
    pub phase: Phase,
    pub label: String,
}

// ---- the state ----------------------------------------------------------------

pub(crate) struct State {
    pub paths: Paths,
    pub tab: Tab,
    pub snapshot: Arc<Snapshot>,
    pub loaded: bool,
    pub scanning: bool,
    pub rescan_again: bool,
    pub tracked: TreeView,
    pub collapsed: BTreeSet<RelPath>,
    pub changed_only: bool,
    pub untracked: TreeView,
    pub un: UntrackedData,
    pub mode: Mode,
    pub preview: PreviewPane,
    pub notice: Option<Notice>,
    pub busy: Option<Busy>,
    /// Kind of the plan being built / executed.
    pub pending_kind: Option<OpKind>,
    pub term: (u16, u16),
    pub now_ms: u64,
    /// Action keys are ignored while `now_ms` is below this.
    pub action_lock_until: u64,
    pub dirty: bool,
    pub quitting: bool,
    pub cancel: Arc<AtomicBool>,
}

impl State {
    pub fn new(paths: Paths, cancel: Arc<AtomicBool>) -> State {
        State {
            paths,
            tab: Tab::Tracked,
            snapshot: Arc::new(Snapshot::default()),
            loaded: false,
            scanning: false,
            rescan_again: false,
            tracked: TreeView::default(),
            collapsed: BTreeSet::new(),
            changed_only: false,
            untracked: TreeView::default(),
            un: UntrackedData::default(),
            mode: Mode::Normal,
            preview: PreviewPane {
                wanted: None,
                generation: 0,
                shown: None,
                scroll_y: 0,
                scroll_x: 0,
                zoom: false,
            },
            notice: None,
            busy: None,
            pending_kind: None,
            term: (120, 30),
            now_ms: 0,
            action_lock_until: 0,
            dirty: true,
            quitting: false,
            cancel,
        }
    }

    #[cfg(test)]
    pub fn mode_is_filter(&self) -> bool {
        matches!(self.mode, Mode::Filter)
    }

    pub fn view(&self) -> &TreeView {
        match self.tab {
            Tab::Tracked => &self.tracked,
            Tab::Untracked => &self.untracked,
        }
    }

    pub fn view_mut(&mut self) -> &mut TreeView {
        match self.tab {
            Tab::Tracked => &mut self.tracked,
            Tab::Untracked => &mut self.untracked,
        }
    }

    pub fn selected_row(&self) -> Option<&Row> {
        self.view().selected_row()
    }

    /// Marked paths, or the selected row when nothing is marked.
    pub fn targets(&self) -> Vec<RelPath> {
        let v = self.view();
        if !v.marked.is_empty() {
            return v.marked.iter().cloned().collect();
        }
        v.selected.iter().cloned().collect()
    }

    pub fn set_notice(&mut self, level: Level, text: impl Into<String>) {
        let expires_at = match level {
            Level::Error => None,
            _ => Some(self.now_ms + NOTICE_MS),
        };
        self.notice = Some(Notice {
            text: text.into(),
            level,
            expires_at,
        });
    }

    // ---- rebuilding rows -------------------------------------------------------

    pub fn rebuild_tracked(&mut self) {
        let rows = self.build_tracked_rows();
        self.tracked.set_rows(rows);
    }

    pub fn rebuild_untracked(&mut self) {
        let rows = self.build_untracked_rows();
        self.untracked.set_rows(rows);
    }

    fn build_tracked_rows(&self) -> Vec<Row> {
        let needle = self.tracked.filter.to_lowercase();
        let filtering = !needle.is_empty();
        let included: Vec<&Entry> = self
            .snapshot
            .iter()
            .filter(|e| !self.changed_only || e.status != Status::Synced)
            .filter(|e| !filtering || e.rel.display().to_lowercase().contains(&needle))
            .collect();

        let mut agg: BTreeMap<RelPath, Agg> = BTreeMap::new();
        for e in &included {
            for dir in e.rel.ancestors() {
                agg.entry(dir).or_default().add(e);
            }
        }

        let mut rows = Vec::new();
        let mut emitted: BTreeSet<RelPath> = BTreeSet::new();
        let mut hidden_under: Option<RelPath> = None;
        'entries: for e in included {
            if let Some(h) = &hidden_under {
                if e.rel.starts_with(h) {
                    continue;
                }
                hidden_under = None;
            }
            let mut chain: Vec<RelPath> = e.rel.ancestors().collect();
            chain.reverse();
            for dir in chain {
                if emitted.insert(dir.clone()) {
                    let open = filtering || !self.collapsed.contains(&dir);
                    rows.push(Row {
                        name: row_name(&dir),
                        depth: dir.depth() - 1,
                        kind: RowKind::Dir {
                            open,
                            agg: agg.get(&dir).copied().unwrap_or_default(),
                            note: None,
                        },
                        size: None,
                        rel: dir.clone(),
                    });
                    if !open {
                        hidden_under = Some(dir);
                        continue 'entries;
                    }
                }
            }
            rows.push(Row {
                name: row_name(&e.rel),
                depth: e.rel.depth() - 1,
                kind: RowKind::File,
                size: None,
                rel: e.rel.clone(),
            });
        }
        rows
    }

    fn build_untracked_rows(&self) -> Vec<Row> {
        let needle = self.untracked.filter.to_lowercase();
        let mut rows = Vec::new();
        self.walk_untracked(None, 0, !needle.is_empty(), &mut rows);
        if needle.is_empty() {
            return rows;
        }
        let mut keep_dirs: BTreeSet<RelPath> = BTreeSet::new();
        let matches: Vec<bool> = rows
            .iter()
            .map(|r| {
                let m = r.rel.display().to_lowercase().contains(&needle);
                if m {
                    keep_dirs.extend(r.rel.ancestors());
                }
                m
            })
            .collect();
        rows.into_iter()
            .zip(matches)
            .filter(|(r, m)| *m || keep_dirs.contains(&r.rel))
            .map(|(r, _)| r)
            .collect()
    }

    fn walk_untracked(
        &self,
        dir: Option<&RelPath>,
        depth: usize,
        filtering: bool,
        out: &mut Vec<Row>,
    ) {
        let key = dir.cloned();
        let Some(Listing::Loaded(children)) = self.un.listings.get(&key) else {
            return;
        };
        for c in children {
            let mut row = Row {
                rel: c.rel.clone(),
                name: row_name(&c.rel),
                depth,
                kind: RowKind::File,
                size: None,
            };
            match &c.kind {
                ChildKind::Dir => {
                    let open = self.un.expanded.contains(&c.rel)
                        || (filtering && self.un.listings.contains_key(&Some(c.rel.clone())));
                    let listing = self.un.listings.get(&Some(c.rel.clone()));
                    let note = if !open {
                        None
                    } else {
                        match listing {
                            None => Some(DirNote::Loading),
                            Some(Listing::Failed(_)) => Some(DirNote::Unreadable),
                            Some(Listing::Loaded(l)) if l.is_empty() => Some(DirNote::Empty),
                            Some(Listing::Loaded(_)) => None,
                        }
                    };
                    // `files` doubles as "tracked files live below this directory".
                    let tracked_inside = self.snapshot.entries_at_or_under(&c.rel).count();
                    row.kind = RowKind::Dir {
                        open,
                        agg: Agg {
                            files: tracked_inside,
                            ..Agg::default()
                        },
                        note,
                    };
                    out.push(row);
                    if open {
                        self.walk_untracked(Some(&c.rel), depth + 1, filtering, out);
                    }
                    continue;
                }
                ChildKind::File { len } => row.size = Some(*len),
                ChildKind::Symlink => row.kind = RowKind::Symlink,
                ChildKind::Unreadable => row.kind = RowKind::Unreadable,
            }
            out.push(row);
        }
    }
}

/// `1.2 KiB`-style size for the UI.
pub(crate) fn human_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    fn row(s: &str) -> Row {
        Row {
            rel: rp(s),
            name: s.into(),
            depth: 0,
            kind: RowKind::File,
            size: None,
        }
    }

    #[test]
    fn selection_restore_prefers_same_path_then_next_then_last() {
        let mut v = TreeView::default();
        v.set_rows(vec![row("a"), row("b"), row("d")]);
        v.selected = Some(rp("b"));
        v.set_rows(vec![row("a"), row("b"), row("d")]);
        assert_eq!(v.selected, Some(rp("b")));
        v.set_rows(vec![row("a"), row("c"), row("d")]);
        assert_eq!(
            v.selected,
            Some(rp("c")),
            "first survivor after the vanished path"
        );
        v.selected = Some(rp("z"));
        v.set_rows(vec![row("a"), row("c")]);
        assert_eq!(v.selected, Some(rp("c")), "falls back to the last row");
        v.set_rows(vec![]);
        assert_eq!(v.selected, None);
    }
}
