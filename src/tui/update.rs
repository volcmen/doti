//! `update(&mut State, Msg) -> Vec<Effect>`: every state transition, no I/O.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::keys::{self, Act, Ctx};
use super::state::*;
use super::view;
use crate::fsops::{Child, OpKind, Outcome, Plan, Report, UndoPlan, UndoReport};
use crate::model::{Entry, RelPath, Snapshot, Status};

pub(crate) enum Msg {
    Key(KeyEvent),
    Resize(u16, u16),
    FocusGained,
    /// Monotonic milliseconds since the UI started.
    Tick(u64),
    Scanned(Arc<Snapshot>),
    Listed {
        dir: Option<RelPath>,
        show_all: bool,
        result: Result<Vec<Child>, String>,
    },
    Previewed {
        key: PreviewKey,
        generation: u64,
        content: PreviewData,
    },
    Planned(Result<Plan, String>),
    Executed(Report),
    UndoPlanned(Result<UndoPlan, String>),
    Undone(UndoReport),
    EditorClosed(Option<String>),
    /// SIGTERM / SIGHUP / SIGINT: behaves exactly like the quit key.
    Terminate,
}

pub(crate) enum Effect {
    Scan,
    ListDir {
        dir: Option<RelPath>,
        show_all: bool,
    },
    Preview {
        key: PreviewKey,
        generation: u64,
        entry: Option<Box<Entry>>,
    },
    BuildPlan {
        kind: OpKind,
        targets: Vec<RelPath>,
        snapshot: Arc<Snapshot>,
    },
    Execute(Plan),
    PlanUndo,
    Undo(UndoPlan),
    OpenEditor(PathBuf),
    Quit,
}

/// Effects to run when the UI starts.
pub(crate) fn start(s: &mut State) -> Vec<Effect> {
    let mut fx = Vec::new();
    rescan(s, &mut fx);
    fx
}

pub(crate) fn update(s: &mut State, msg: Msg) -> Vec<Effect> {
    let mut fx = Vec::new();
    match msg {
        Msg::Tick(ms) => on_tick(s, ms),
        other => {
            s.dirty = true;
            match other {
                Msg::Key(ev) => on_key(s, ev, &mut fx),
                Msg::Resize(w, h) => {
                    s.term = (w, h);
                    clamp_preview(s);
                }
                Msg::FocusGained => {
                    if s.loaded {
                        rescan(s, &mut fx);
                    }
                }
                Msg::Scanned(snap) => on_scanned(s, snap, &mut fx),
                Msg::Listed {
                    dir,
                    show_all,
                    result,
                } => on_listed(s, dir, show_all, result, &mut fx),
                Msg::Previewed {
                    key,
                    generation,
                    content,
                } => {
                    if generation == s.preview.generation {
                        install_preview(s, key, content);
                    }
                }
                Msg::Planned(res) => on_planned(s, res, &mut fx),
                Msg::Executed(report) => on_executed(s, report, &mut fx),
                Msg::UndoPlanned(res) => on_undo_planned(s, res),
                Msg::Undone(report) => on_undone(s, report, &mut fx),
                Msg::EditorClosed(err) => {
                    if let Some(e) = err {
                        s.set_notice(Level::Error, e);
                    }
                    rescan(s, &mut fx);
                }
                Msg::Terminate => quit(s, &mut fx),
                Msg::Tick(_) => {}
            }
        }
    }
    fx
}

fn on_tick(s: &mut State, ms: u64) {
    let frame = s.now_ms / 80;
    s.now_ms = ms;
    if s.notice
        .as_ref()
        .and_then(|n| n.expires_at)
        .is_some_and(|t| ms >= t)
    {
        s.notice = None;
        s.dirty = true;
    }
    if (s.busy.is_some() || s.scanning || s.quitting) && ms / 80 != frame {
        s.dirty = true;
    }
}

// ---- scanning and listing -------------------------------------------------------

fn relist(s: &mut State, fx: &mut Vec<Effect>) {
    let show_all = s.un.show_all;
    let mut dirs: Vec<Option<RelPath>> = vec![None];
    dirs.extend(s.un.expanded.iter().cloned().map(Some));
    for dir in dirs {
        s.un.pending.insert(dir.clone());
        fx.push(Effect::ListDir { dir, show_all });
    }
}

fn rescan(s: &mut State, fx: &mut Vec<Effect>) {
    if s.scanning {
        s.rescan_again = true;
        return;
    }
    s.scanning = true;
    fx.push(Effect::Scan);
    relist(s, fx);
}

fn on_scanned(s: &mut State, snap: Arc<Snapshot>, fx: &mut Vec<Effect>) {
    s.scanning = false;
    s.loaded = true;
    let errors = snap.scan_errors.len();
    let first = snap
        .scan_errors
        .first()
        .map(|(p, e)| (p.clone(), e.clone()));
    s.snapshot = snap;
    let snapshot = s.snapshot.clone();
    s.tracked
        .marked
        .retain(|m| snapshot.entries_at_or_under(m).next().is_some());
    s.rebuild_tracked();
    if let Some((path, e)) = first.filter(|_| errors > 0) {
        let name = path
            .file_name()
            .map(|n| safe(&n.to_string_lossy()))
            .unwrap_or_default();
        s.set_notice(
            Level::Error,
            format!(
                "{errors} path(s) could not be scanned, e.g. {name}: {}",
                safe(&e)
            ),
        );
    }
    if s.rescan_again {
        s.rescan_again = false;
        rescan(s, fx);
    }
    sync_preview(s, true, fx);
}

fn on_listed(
    s: &mut State,
    dir: Option<RelPath>,
    show_all: bool,
    result: Result<Vec<Child>, String>,
    fx: &mut Vec<Effect>,
) {
    s.un.pending.remove(&dir);
    if dir.is_none() && show_all != s.un.show_all {
        return; // answer to a request made before the toggle
    }
    let listing = match result {
        Ok(children) => Listing::Loaded(children),
        Err(e) => Listing::Failed(e),
    };
    s.un.listings.insert(dir, listing);
    s.rebuild_untracked();
    if s.tab == Tab::Untracked {
        let force = s.selected_row().is_some_and(Row::is_dir);
        sync_preview(s, force, fx);
    }
}

// ---- preview ---------------------------------------------------------------------

/// Test hook: select `rel` as the user would by moving there.
#[cfg(test)]
pub(crate) fn select_for_test(s: &mut State, rel: &RelPath) -> Vec<Effect> {
    let mut fx = Vec::new();
    if s.view().rows.iter().any(|r| &r.rel == rel) {
        s.view_mut().selected = Some(rel.clone());
    }
    sync_preview(s, false, &mut fx);
    fx
}

fn sync_preview(s: &mut State, force: bool, fx: &mut Vec<Effect>) {
    let row = s.selected_row().cloned();
    let wanted = row.as_ref().map(|r| PreviewKey {
        tab: s.tab,
        rel: r.rel.clone(),
    });
    if !force && wanted == s.preview.wanted {
        return;
    }
    s.preview.wanted = wanted.clone();
    s.preview.generation += 1;
    let (Some(key), Some(row)) = (wanted, row) else {
        s.preview.shown = None;
        s.preview.scroll_x = 0;
        s.preview.scroll_y = 0;
        return;
    };
    if row.is_dir() {
        let data = dir_summary(s, &row);
        install_preview(s, key, data);
    } else {
        let entry = match s.tab {
            Tab::Tracked => s.snapshot.get(&key.rel).cloned().map(Box::new),
            Tab::Untracked => None,
        };
        fx.push(Effect::Preview {
            key,
            generation: s.preview.generation,
            entry,
        });
    }
}

fn install_preview(s: &mut State, key: PreviewKey, data: PreviewData) {
    let same = s.preview.shown.as_ref().is_some_and(|(k, _)| *k == key);
    if !same {
        s.preview.scroll_x = 0;
        s.preview.scroll_y = 0;
    }
    s.preview.shown = Some((key, Arc::new(data)));
    clamp_preview(s);
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn dir_summary(s: &State, row: &Row) -> PreviewData {
    let mut lines = Vec::new();
    let detail;
    match s.tab {
        Tab::Tracked => {
            let (mut synced, mut differs, mut absent, mut blocked) = (0, 0, 0, 0);
            for e in s.snapshot.entries_at_or_under(&row.rel) {
                match e.status {
                    Status::Synced => synced += 1,
                    Status::Differs(_) => differs += 1,
                    Status::Absent => absent += 1,
                    Status::Blocked(_) => blocked += 1,
                }
            }
            let total = synced + differs + absent + blocked;
            detail = Some(plural(total, "tracked file", "tracked files"));
            if differs + absent + blocked == 0 {
                lines.push((Tone::Good, "everything here is in sync".to_string()));
            } else {
                lines.push((Tone::Plain, format!("{synced} in sync")));
                if differs > 0 {
                    lines.push((Tone::Warn, format!("{differs} differ")));
                }
                if absent > 0 {
                    lines.push((Tone::Bad, format!("{absent} missing on the system")));
                }
                if blocked > 0 {
                    lines.push((Tone::Bad, format!("{blocked} blocked")));
                }
            }
            lines.push((Tone::Plain, String::new()));
            lines.push((
                Tone::Dim,
                "a, p and d act on every file in this directory".to_string(),
            ));
        }
        Tab::Untracked => {
            match s.un.listings.get(&Some(row.rel.clone())) {
                Some(Listing::Loaded(children)) => {
                    let dirs = children
                        .iter()
                        .filter(|c| matches!(c.kind, crate::fsops::ChildKind::Dir))
                        .count();
                    let files = children.len() - dirs;
                    detail = Some(format!(
                        "{}, {}",
                        plural(dirs, "directory", "directories"),
                        plural(files, "file", "files")
                    ));
                }
                Some(Listing::Failed(e)) => {
                    detail = None;
                    lines.push((Tone::Bad, format!("cannot read: {}", safe(e))));
                }
                None => {
                    detail = None;
                    lines.push((Tone::Dim, "press l to look inside".to_string()));
                }
            }
            lines.push((Tone::Plain, String::new()));
            lines.push((Tone::Dim, "a adds every file in this directory".to_string()));
        }
    }
    PreviewData {
        label: "Directory",
        detail,
        body: PreviewBody::Notice(lines),
    }
}

fn clamp_preview(s: &mut State) {
    let Some((_, data)) = &s.preview.shown else {
        return;
    };
    let inner = view::preview_inner(s.term, s.preview.zoom);
    let m = view::preview::metrics(inner, data);
    let max_y = data.line_count().saturating_sub(m.height);
    let max_x = data.text_width().saturating_sub(m.text_w);
    s.preview.scroll_y = s.preview.scroll_y.min(max_y);
    s.preview.scroll_x = s.preview.scroll_x.min(max_x);
}

fn scroll_preview(s: &mut State, dy: isize, dx: isize) {
    s.preview.scroll_y = s.preview.scroll_y.saturating_add_signed(dy);
    s.preview.scroll_x = s.preview.scroll_x.saturating_add_signed(dx);
    clamp_preview(s);
}

fn preview_page(s: &State) -> isize {
    let inner = view::preview_inner(s.term, s.preview.zoom);
    isize::from(inner.height.saturating_sub(1).max(1) as i16)
}

// ---- keys --------------------------------------------------------------------------

fn on_key(s: &mut State, ev: KeyEvent, fx: &mut Vec<Effect>) {
    // C2: only presses count; a release or repeat must never act twice.
    if ev.kind != KeyEventKind::Press {
        return;
    }
    if s.notice.as_ref().is_some_and(|n| n.level == Level::Error) {
        s.notice = None;
    }
    if s.quitting {
        return;
    }
    let ctx = keys::ctx_of(&s.mode);
    let lookup = keys::lookup(ctx, s.tab, &ev);
    if ctx == Ctx::Normal && lookup.is_some_and(is_action_key) && action_locked(s) {
        // a swallowed press renews the lock: while the key keeps repeating
        // nothing runs, a real pause of 400 ms ends it
        lock_actions(s);
        return;
    }
    let Some(act) = lookup else {
        if ctx == Ctx::Filter
            && let KeyCode::Char(c) = ev.code
            && !ev
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            s.view_mut().filter.push(c);
            filter_changed(s, fx);
        }
        return;
    };
    if act == Act::Quit {
        quit(s, fx);
        return;
    }
    match ctx {
        Ctx::Normal => normal(s, act, fx),
        Ctx::Filter => filter_mode(s, act, fx),
        Ctx::Menu => menu(s, act, fx),
        Ctx::Confirm => confirm(s, act, fx),
        Ctx::Result | Ctx::Help => scroll_dialog(s, act),
    }
}

/// Keys that start an operation (everything else, navigation included, stays live).
fn is_action_key(act: Act) -> bool {
    matches!(
        act,
        Act::Apply | Act::Pull | Act::Untrack | Act::Add | Act::Undo
    )
}

/// True shortly after an operation finished, and while an action key keeps
/// being pressed faster than every 400 ms (clock: the last `Msg::Tick`).
fn action_locked(s: &State) -> bool {
    s.now_ms < s.action_lock_until
}

fn lock_actions(s: &mut State) {
    s.action_lock_until = s.now_ms.saturating_add(ACTION_LOCK_MS);
}

fn quit(s: &mut State, fx: &mut Vec<Effect>) {
    s.cancel.store(true, Ordering::Relaxed);
    let running = s
        .busy
        .as_ref()
        .is_some_and(|b| matches!(b.phase, Phase::Executing | Phase::Undoing));
    if running {
        s.quitting = true; // the worker finishes the current operation first
    } else {
        fx.push(Effect::Quit);
    }
}

fn filter_changed(s: &mut State, fx: &mut Vec<Effect>) {
    match s.tab {
        Tab::Tracked => s.rebuild_tracked(),
        Tab::Untracked => s.rebuild_untracked(),
    }
    sync_preview(s, false, fx);
}

fn filter_mode(s: &mut State, act: Act, fx: &mut Vec<Effect>) {
    match act {
        Act::Commit => s.mode = Mode::Normal,
        Act::Escape => {
            s.view_mut().filter.clear();
            s.mode = Mode::Normal;
            filter_changed(s, fx);
        }
        Act::Backspace => {
            s.view_mut().filter.pop();
            filter_changed(s, fx);
        }
        Act::ClearLine => {
            s.view_mut().filter.clear();
            filter_changed(s, fx);
        }
        _ => {}
    }
}

fn tree_height(s: &State) -> usize {
    view::tree_height(s.term).max(1)
}

fn normal(s: &mut State, act: Act, fx: &mut Vec<Effect>) {
    match act {
        Act::Down => move_sel(s, 1, fx),
        Act::Up => move_sel(s, -1, fx),
        Act::Top => move_sel(s, isize::MIN / 2, fx),
        Act::Bottom => move_sel(s, isize::MAX / 2, fx),
        Act::HalfDown => {
            let n = (tree_height(s) / 2).max(1) as isize;
            move_sel(s, n, fx);
        }
        Act::HalfUp => {
            let n = (tree_height(s) / 2).max(1) as isize;
            move_sel(s, -n, fx);
        }
        Act::Collapse => collapse(s, fx),
        Act::Expand => expand(s, fx),
        Act::Enter => enter(s, fx),
        Act::NextTab => {
            let t = if s.tab == Tab::Tracked {
                Tab::Untracked
            } else {
                Tab::Tracked
            };
            switch_tab(s, t, fx);
        }
        Act::PrevTab => {
            let t = if s.tab == Tab::Tracked {
                Tab::Untracked
            } else {
                Tab::Tracked
            };
            switch_tab(s, t, fx);
        }
        Act::GoTracked => switch_tab(s, Tab::Tracked, fx),
        Act::GoUntracked => switch_tab(s, Tab::Untracked, fx),
        Act::Mark => {
            if let Some(sel) = s.view().selected.clone() {
                let marked = &mut s.view_mut().marked;
                if !marked.remove(&sel) {
                    marked.insert(sel);
                }
                move_sel(s, 1, fx);
            }
        }
        Act::MarkAll => {
            let v = s.view_mut();
            let files: Vec<RelPath> = v
                .rows
                .iter()
                .filter(|r| r.is_markable_file())
                .map(|r| r.rel.clone())
                .collect();
            if files.iter().all(|f| v.marked.contains(f)) {
                for f in &files {
                    v.marked.remove(f);
                }
            } else {
                v.marked.extend(files);
            }
        }
        Act::Filter => s.mode = Mode::Filter,
        Act::Changed => {
            s.changed_only = !s.changed_only;
            s.rebuild_tracked();
            sync_preview(s, false, fx);
        }
        Act::Dotfiles => {
            s.un.show_all = !s.un.show_all;
            s.un.pending.insert(None);
            fx.push(Effect::ListDir {
                dir: None,
                show_all: s.un.show_all,
            });
        }
        Act::Apply => start_action(s, OpKind::Apply, fx),
        Act::Pull => start_action(s, OpKind::Pull, fx),
        Act::Untrack => start_action(s, OpKind::Untrack, fx),
        Act::Add => start_action(s, OpKind::Add, fx),
        Act::Edit => edit(s, fx),
        Act::Undo => {
            if s.busy.is_none() {
                s.busy = Some(Busy {
                    phase: Phase::Planning,
                    label: "reading backups".into(),
                });
                fx.push(Effect::PlanUndo);
            }
        }
        Act::Rescan => {
            if s.busy.is_none() {
                rescan(s, fx);
            }
        }
        Act::PvDown => scroll_preview(s, 1, 0),
        Act::PvUp => scroll_preview(s, -1, 0),
        Act::PvPageDown => {
            let n = preview_page(s);
            scroll_preview(s, n, 0);
        }
        Act::PvPageUp => {
            let n = preview_page(s);
            scroll_preview(s, -n, 0);
        }
        Act::PvLeft => scroll_preview(s, 0, -8),
        Act::PvRight => scroll_preview(s, 0, 8),
        Act::Zoom => {
            s.preview.zoom = !s.preview.zoom;
            clamp_preview(s);
        }
        Act::Help => s.mode = Mode::Help { scroll: 0 },
        Act::Escape => {
            if s.preview.zoom {
                s.preview.zoom = false;
                clamp_preview(s);
            } else if s.view().filter_active() {
                s.view_mut().filter.clear();
                filter_changed(s, fx);
            } else {
                s.view_mut().marked.clear();
            }
        }
        _ => {}
    }
}

fn move_sel(s: &mut State, delta: isize, fx: &mut Vec<Effect>) {
    s.view_mut().move_by(delta);
    sync_preview(s, false, fx);
}

fn switch_tab(s: &mut State, tab: Tab, fx: &mut Vec<Effect>) {
    if s.tab == tab {
        return;
    }
    s.tab = tab;
    if tab == Tab::Untracked && !s.un.listings.contains_key(&None) && !s.un.pending.contains(&None)
    {
        s.un.pending.insert(None);
        fx.push(Effect::ListDir {
            dir: None,
            show_all: s.un.show_all,
        });
    }
    sync_preview(s, false, fx);
}

fn set_open(s: &mut State, rel: &RelPath, open: bool, fx: &mut Vec<Effect>) {
    match s.tab {
        Tab::Tracked => {
            if open {
                s.collapsed.remove(rel);
            } else {
                s.collapsed.insert(rel.clone());
            }
            s.rebuild_tracked();
        }
        Tab::Untracked => {
            if open {
                s.un.expanded.insert(rel.clone());
                let key = Some(rel.clone());
                if !s.un.listings.contains_key(&key) && s.un.pending.insert(key.clone()) {
                    fx.push(Effect::ListDir {
                        dir: key,
                        show_all: s.un.show_all,
                    });
                }
            } else {
                s.un.expanded.remove(rel);
            }
            s.rebuild_untracked();
        }
    }
    sync_preview(s, true, fx);
}

fn collapse(s: &mut State, fx: &mut Vec<Effect>) {
    let Some(row) = s.selected_row().cloned() else {
        return;
    };
    if matches!(row.kind, RowKind::Dir { open: true, .. }) && !s.view().filter_active() {
        set_open(s, &row.rel, false, fx);
        return;
    }
    if let Some(parent) = row.rel.parent()
        && s.view().rows.iter().any(|r| r.rel == parent)
    {
        s.view_mut().selected = Some(parent);
        sync_preview(s, false, fx);
    }
}

fn expand(s: &mut State, fx: &mut Vec<Effect>) {
    let Some(row) = s.selected_row().cloned() else {
        return;
    };
    match row.kind {
        RowKind::Dir { open: false, .. } => set_open(s, &row.rel, true, fx),
        RowKind::Dir { open: true, .. } => {
            // Already open: step into the first child.
            let v = s.view();
            if let Some(i) = v.index()
                && v.rows.get(i + 1).is_some_and(|c| c.depth > row.depth)
            {
                move_sel(s, 1, fx);
            }
        }
        _ => {} // never acts on files
    }
}

fn enter(s: &mut State, fx: &mut Vec<Effect>) {
    let Some(row) = s.selected_row().cloned() else {
        return;
    };
    match row.kind {
        RowKind::Dir { open, .. } => set_open(s, &row.rel, !open, fx),
        _ => {
            let items = match s.tab {
                Tab::Tracked => vec![
                    MenuItem::Apply,
                    MenuItem::Pull,
                    MenuItem::Edit,
                    MenuItem::Untrack,
                ],
                Tab::Untracked => vec![MenuItem::Add, MenuItem::Edit],
            };
            s.mode = Mode::Menu { items, cursor: 0 };
        }
    }
}

// ---- menu --------------------------------------------------------------------------

fn menu(s: &mut State, act: Act, fx: &mut Vec<Effect>) {
    let Mode::Menu { items, cursor } = &mut s.mode else {
        return;
    };
    match act {
        Act::Down => *cursor = (*cursor + 1).min(items.len() - 1),
        Act::Up => *cursor = cursor.saturating_sub(1),
        Act::Close => s.mode = Mode::Normal,
        Act::Choose => {
            let item = items[*cursor];
            s.mode = Mode::Normal;
            if item != MenuItem::Edit && action_locked(s) {
                lock_actions(s);
                return;
            }
            // Exactly the code path of the corresponding key.
            match item {
                MenuItem::Apply => start_action(s, OpKind::Apply, fx),
                MenuItem::Pull => start_action(s, OpKind::Pull, fx),
                MenuItem::Untrack => start_action(s, OpKind::Untrack, fx),
                MenuItem::Add => start_action(s, OpKind::Add, fx),
                MenuItem::Edit => edit(s, fx),
            }
        }
        _ => {}
    }
}

// ---- actions -----------------------------------------------------------------------

fn start_action(s: &mut State, kind: OpKind, fx: &mut Vec<Effect>) {
    if s.busy.is_some() {
        return; // C1: repeated keys while a plan or run is in flight are dropped
    }
    let targets = s.targets();
    if targets.is_empty() {
        s.set_notice(Level::Info, "nothing selected");
        return;
    }
    s.cancel.store(false, Ordering::Relaxed);
    s.busy = Some(Busy {
        phase: Phase::Planning,
        label: "planning".into(),
    });
    s.pending_kind = Some(kind);
    fx.push(Effect::BuildPlan {
        kind,
        targets,
        snapshot: s.snapshot.clone(),
    });
}

fn edit(s: &mut State, fx: &mut Vec<Effect>) {
    if s.busy.is_some() {
        return;
    }
    let Some(row) = s.selected_row().cloned() else {
        return;
    };
    if !matches!(row.kind, RowKind::File) {
        s.set_notice(Level::Info, "only regular files can be edited");
        return;
    }
    let path = match s.tab {
        Tab::Tracked => {
            if !s
                .snapshot
                .get(&row.rel)
                .is_some_and(|e| e.repo.kind.is_file())
            {
                s.set_notice(Level::Error, "the repo entry is not a regular file");
                return;
            }
            s.paths.repo_home.join(&row.rel)
        }
        Tab::Untracked => s.paths.home.join(&row.rel),
    };
    fx.push(Effect::OpenEditor(path));
}

fn verb(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Apply => "Applied",
        OpKind::Pull => "Pulled",
        OpKind::Add => "Added",
        OpKind::Untrack => "Untracked",
    }
}

fn progressive(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Apply => "applying",
        OpKind::Pull => "pulling",
        OpKind::Add => "adding",
        OpKind::Untrack => "untracking",
    }
}

fn on_planned(s: &mut State, res: Result<Plan, String>, fx: &mut Vec<Effect>) {
    s.busy = None;
    let Some(kind) = s.pending_kind else {
        return;
    };
    let plan = match res {
        Ok(p) => p,
        Err(e) => {
            s.set_notice(Level::Error, e);
            return;
        }
    };
    if !s.mode.is_normal() {
        // The user moved on (menu, filter, help ...): never pop a dialog under
        // their fingers.
        s.set_notice(Level::Info, "plan discarded: another dialog was open");
        return;
    }
    if plan.is_empty() {
        let reason = plan
            .warnings
            .iter()
            .find_map(|w| match w {
                crate::fsops::Warning::Skipped { rel, reason } => {
                    Some(format!("skipped {}: {}", rel_text(rel), safe(reason)))
                }
                _ => None,
            })
            .unwrap_or_else(|| {
                match kind {
                    OpKind::Apply => "nothing to apply: already in sync",
                    OpKind::Pull => "nothing to pull: already in sync",
                    OpKind::Add => "nothing to add",
                    OpKind::Untrack => "nothing to untrack",
                }
                .to_string()
            });
        s.set_notice(Level::Info, reason);
        return;
    }
    if plan.needs_confirm() {
        s.mode = Mode::Confirm(Box::new(ConfirmState {
            what: ConfirmKind::Plan { kind, plan },
            focus: Focus::Cancel,
            scroll: 0,
        }));
    } else {
        run_plan(s, kind, plan, fx);
    }
}

fn run_plan(s: &mut State, kind: OpKind, plan: Plan, fx: &mut Vec<Effect>) {
    s.cancel.store(false, Ordering::Relaxed);
    s.busy = Some(Busy {
        phase: Phase::Executing,
        label: progressive(kind).into(),
    });
    s.pending_kind = Some(kind);
    fx.push(Effect::Execute(plan));
}

fn on_undo_planned(s: &mut State, res: Result<UndoPlan, String>) {
    s.busy = None;
    match res {
        Err(e) => {
            let level = if e.contains("nothing to undo") {
                Level::Info
            } else {
                Level::Error
            };
            s.set_notice(level, e);
        }
        Ok(plan) => {
            if !s.mode.is_normal() {
                s.set_notice(Level::Info, "undo discarded: another dialog was open");
                return;
            }
            s.mode = Mode::Confirm(Box::new(ConfirmState {
                what: ConfirmKind::Undo(plan),
                focus: Focus::Cancel,
                scroll: 0,
            }));
        }
    }
}

fn on_executed(s: &mut State, report: Report, fx: &mut Vec<Effect>) {
    s.busy = None;
    lock_actions(s);
    let kind = s.pending_kind.unwrap_or(OpKind::Apply);
    if s.quitting {
        fx.push(Effect::Quit);
        return;
    }
    let (done, skipped, failed) = (report.done(), report.skipped(), report.failed());
    let mut text = format!("{} {}", verb(kind), plural(done, "file", "files"));
    if skipped > 0 {
        text.push_str(&format!(", {skipped} skipped"));
    }
    if failed > 0 {
        text.push_str(&format!(", {failed} failed"));
    }
    if report.cancelled {
        text.push_str(" (cancelled)");
    }
    let level = if failed > 0 || !report.errors.is_empty() {
        Level::Error
    } else if done == 0 {
        Level::Info
    } else {
        Level::Success
    };
    s.set_notice(level, text.clone());
    if failed == 0 && !report.cancelled {
        let marks = if kind == OpKind::Add {
            &mut s.untracked.marked
        } else {
            &mut s.tracked.marked
        };
        marks.clear();
    }
    if skipped > 0 || failed > 0 || !report.errors.is_empty() {
        let mut lines = Vec::new();
        for (rel, k, outcome) in &report.results {
            let (tone, why) = match outcome {
                Outcome::Done => continue,
                Outcome::Skipped(r) => (Tone::Warn, format!("skipped: {}", safe(r))),
                Outcome::Failed(e) => (Tone::Bad, format!("failed: {}", safe(e))),
            };
            let path = if *k == OpKind::Untrack {
                format!("repo/{}", rel_text(rel))
            } else {
                rel_text(rel)
            };
            lines.push((tone, path, why));
        }
        for e in &report.errors {
            lines.push((Tone::Bad, "error".to_string(), safe(e)));
        }
        s.mode = Mode::Result(ResultState {
            title: text,
            lines,
            scroll: 0,
        });
    }
    rescan(s, fx);
}

fn on_undone(s: &mut State, report: UndoReport, fx: &mut Vec<Effect>) {
    s.busy = None;
    lock_actions(s);
    if s.quitting {
        fx.push(Effect::Quit);
        return;
    }
    let (done, skipped, failed) = (report.done(), report.skipped(), report.failed());
    let mut text = if done == 0 {
        "Nothing was reverted".to_string()
    } else {
        format!("Undid {}", plural(done, "file", "files"))
    };
    if skipped > 0 {
        text.push_str(&format!(", {skipped} skipped"));
    }
    if failed > 0 {
        text.push_str(&format!(", {failed} failed"));
    }
    if !report.marked_undone {
        text.push_str(" (batch kept, u to retry)");
    }
    let level = if failed > 0 || !report.errors.is_empty() || done == 0 {
        Level::Error
    } else {
        Level::Success
    };
    s.set_notice(level, text.clone());
    if skipped > 0 || failed > 0 || !report.errors.is_empty() {
        let mut lines = Vec::new();
        for r in &report.results {
            let (tone, why) = match &r.outcome {
                Outcome::Done => continue,
                Outcome::Skipped(x) => (Tone::Warn, format!("skipped: {}", safe(x))),
                Outcome::Failed(e) => (Tone::Bad, format!("failed: {}", safe(e))),
            };
            lines.push((
                tone,
                format!("{}/{}", r.side.as_str(), rel_text(&r.rel)),
                why,
            ));
        }
        for e in &report.errors {
            lines.push((Tone::Bad, "error".to_string(), safe(e)));
        }
        s.mode = Mode::Result(ResultState {
            title: text,
            lines,
            scroll: 0,
        });
    }
    rescan(s, fx);
}

// ---- dialogs -----------------------------------------------------------------------

fn confirm(s: &mut State, act: Act, fx: &mut Vec<Effect>) {
    let Mode::Confirm(c) = &mut s.mode else {
        return;
    };
    match act {
        Act::FocusNext => {
            c.focus = match c.focus {
                Focus::Cancel => Focus::Confirm,
                Focus::Confirm => Focus::Cancel,
            };
        }
        Act::Cancel => s.mode = Mode::Normal,
        Act::Activate => {
            if c.focus == Focus::Confirm {
                accept(s, fx);
            } else {
                s.mode = Mode::Normal;
            }
        }
        Act::Confirm => accept(s, fx),
        Act::Down | Act::Up | Act::PageDown | Act::PageUp => scroll_dialog(s, act),
        _ => {}
    }
}

fn accept(s: &mut State, fx: &mut Vec<Effect>) {
    let Mode::Confirm(c) = std::mem::replace(&mut s.mode, Mode::Normal) else {
        return;
    };
    match c.what {
        ConfirmKind::Plan { kind, plan } => run_plan(s, kind, plan, fx),
        ConfirmKind::Undo(plan) => {
            s.cancel.store(false, Ordering::Relaxed);
            s.busy = Some(Busy {
                phase: Phase::Undoing,
                label: "undoing".into(),
            });
            fx.push(Effect::Undo(plan));
        }
    }
}

fn scroll_dialog(s: &mut State, act: Act) {
    let term = s.term;
    let (scroll, total, height) = match &mut s.mode {
        Mode::Confirm(c) => {
            let n = view::modal::confirm_line_count(&c.what);
            (&mut c.scroll, n, view::modal::confirm_list_height(term, n))
        }
        Mode::Result(r) => {
            let n = r.lines.len();
            (&mut r.scroll, n, view::modal::result_list_height(term, n))
        }
        Mode::Help { scroll } => {
            let n = view::help::line_count();
            (scroll, n, view::help::list_height(term))
        }
        _ => return,
    };
    let max = total.saturating_sub(height);
    let page = height.saturating_sub(1).max(1);
    let target = match act {
        Act::Down => scroll.saturating_add(1),
        Act::Up => scroll.saturating_sub(1),
        Act::PageDown => scroll.saturating_add(page),
        Act::PageUp => scroll.saturating_sub(page),
        Act::Top => 0,
        Act::Bottom => max,
        Act::Close => {
            s.mode = Mode::Normal;
            return;
        }
        _ => *scroll,
    };
    *scroll = target.min(max);
}
