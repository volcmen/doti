//! Centered dialogs: action menu, confirmation, result list.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::util::{pad_right, truncate, truncate_left, width};
use crate::fsops::{Action, OpKind, Plan, PlannedOp, UndoKind, Warning};
use crate::tui::state::{
    ConfirmKind, ConfirmState, Focus, MenuItem, ResultState, State, Tone, rel_text, safe,
};
use crate::tui::theme::Theme;

/// Inner chrome rows of the confirm dialog besides the list:
/// summary, blank, blank, backups line, buttons.
const CONFIRM_CHROME: usize = 5;

fn dialog(term: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(term.width);
    let h = h.min(term.height);
    term.centered(Constraint::Length(w), Constraint::Length(h))
}

fn dialog_width(term: Rect, wanted: u16) -> u16 {
    wanted
        .min(term.width.saturating_sub(4))
        .max(36.min(term.width))
}

fn frame(f: &mut Frame, area: Rect, title: Line<'static>, th: &Theme) -> Rect {
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .border_set(th.border_set())
        .border_style(th.plain())
        .title_top(title);
    let inner = block.inner(area);
    f.render_widget(block, area);
    inner
}

// ---- action menu ---------------------------------------------------------------------

pub(super) fn menu(
    f: &mut Frame,
    term: Rect,
    s: &State,
    items: &[MenuItem],
    cursor: usize,
    th: &Theme,
) {
    let g = th.g();
    let marks = s.view().marked.len();
    let extra = usize::from(marks > 0);
    let w = dialog_width(term, 44);
    let area = dialog(term, w, (items.len() + extra + 2) as u16);
    let name = s.selected_row().map(|r| r.name.clone()).unwrap_or_default();
    let title = if marks > 0 {
        format!(" {marks} marked ")
    } else {
        format!(" {} ", truncate(&name, w as usize - 4, g.ellipsis))
    };
    let inner = frame(f, area, Line::styled(title, th.bold()), th);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if marks > 0 {
        lines.push(Line::styled(
            format!(" acts on all {marks} marked entries"),
            th.dim(),
        ));
    }
    for (i, item) in items.iter().enumerate() {
        let (name, desc) = match item {
            MenuItem::Apply => ("apply", format!("repo {} system", g.arrow)),
            MenuItem::Pull => ("pull", format!("system {} repo", g.arrow)),
            MenuItem::Add => ("add", format!("system {} repo", g.arrow)),
            MenuItem::Edit => ("edit", "in $EDITOR".to_string()),
            MenuItem::Untrack => ("untrack", "remove from repo".to_string()),
        };
        let text = pad_right(
            &format!(
                " {} {:<8}{}",
                if i == cursor { ">" } else { " " },
                name,
                desc
            ),
            inner.width as usize,
        );
        let style = if i == cursor {
            th.selected()
        } else {
            th.plain()
        };
        lines.push(Line::styled(text, style));
    }
    f.render_widget(Paragraph::new(Text::from(lines)), inner);
}

// ---- confirm -------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    ToSystem,
    ToRepo,
    Add,
    Remove,
    Warn,
    Skip,
    None,
}

pub(crate) struct DLine {
    pub tone: Tone,
    pub mark: Mark,
    pub left: String,
    pub right: String,
}

fn dline(tone: Tone, mark: Mark, left: impl Into<String>, right: impl Into<String>) -> DLine {
    DLine {
        tone,
        mark,
        left: left.into(),
        right: right.into(),
    }
}

fn op_line(op: &PlannedOp) -> DLine {
    let rel = rel_text(&op.rel);
    match op.kind {
        OpKind::Apply if op.overwrites => dline(Tone::Warn, Mark::ToSystem, rel, "overwrites"),
        OpKind::Apply => dline(Tone::Plain, Mark::ToSystem, rel, "new"),
        OpKind::Pull => dline(Tone::Warn, Mark::ToRepo, rel, "overwrites"),
        OpKind::Add => dline(Tone::Plain, Mark::Add, rel, "new"),
        OpKind::Untrack => dline(Tone::Bad, Mark::Remove, rel, "removes from repo"),
    }
}

fn warning_text(w: &Warning) -> (String, String) {
    let rel = rel_text(w.rel());
    let text = match w {
        Warning::Secret { rule, line, .. } => {
            format!("possible secret ({}), line {line}", safe(rule))
        }
        Warning::Large { bytes, .. } => {
            format!("large file ({})", crate::tui::state::human_size(*bytes))
        }
        Warning::Binary { .. } => "binary file".to_string(),
        Warning::NotScanned { .. } => "not scanned for secrets".to_string(),
        Warning::OverwritesSystemEdits { unknown: true, .. } => {
            "no sync history: the system file may have edits that would be lost".to_string()
        }
        Warning::OverwritesRepoEdits { unknown: true, .. } => {
            "no sync history: the repo file may have edits that would be lost".to_string()
        }
        Warning::OverwritesSystemEdits { .. } => {
            "the system file has edits that would be lost".to_string()
        }
        Warning::OverwritesRepoEdits { .. } => {
            "the repo file has edits that would be lost".to_string()
        }
        Warning::OnlyCopy { .. } => "the system file is missing: this is the only copy".to_string(),
        Warning::Skipped { reason, .. } => format!("skipped: {}", safe(reason)),
    };
    (rel, text)
}

fn plan_lines(plan: &Plan) -> Vec<DLine> {
    let mut out: Vec<DLine> = plan.ops.iter().map(op_line).collect();
    if !plan.warnings.is_empty() {
        out.push(dline(Tone::Plain, Mark::None, "", ""));
        for w in &plan.warnings {
            let (rel, text) = warning_text(w);
            let (tone, mark) = if matches!(w, Warning::Skipped { .. }) {
                (Tone::Dim, Mark::Skip)
            } else {
                (Tone::Warn, Mark::Warn)
            };
            out.push(dline(tone, mark, rel, text));
        }
    }
    out
}

fn undo_lines(plan: &crate::fsops::UndoPlan) -> Vec<DLine> {
    plan.items
        .iter()
        .map(|i| {
            let path = format!("{}/{}", i.side.as_str(), rel_text(&i.rel));
            if let Some(why) = &i.skip {
                return dline(Tone::Dim, Mark::Skip, path, format!("skip: {}", safe(why)));
            }
            match (i.kind, i.action) {
                (UndoKind::Delete, _) => {
                    dline(Tone::Bad, Mark::Remove, path, "delete (created by doti)")
                }
                (UndoKind::Restore, Action::Removed) => {
                    dline(Tone::Plain, Mark::Add, path, "restore removed file")
                }
                (UndoKind::Restore, _) => {
                    dline(Tone::Warn, Mark::ToSystem, path, "restore previous content")
                }
            }
        })
        .collect()
}

pub(crate) fn confirm_lines(kind: &ConfirmKind) -> Vec<DLine> {
    match kind {
        ConfirmKind::Plan { plan, .. } => plan_lines(plan),
        ConfirmKind::Undo(plan) => undo_lines(plan),
    }
}

pub(crate) fn confirm_line_count(kind: &ConfirmKind) -> usize {
    confirm_lines(kind).len()
}

fn list_height(term: Rect, n: usize, chrome: usize) -> usize {
    let avail = (term.height as usize).saturating_sub(2 + 2 + chrome);
    n.min(avail).max(1)
}

pub(crate) fn confirm_list_height(term: (u16, u16), n: usize) -> usize {
    list_height(Rect::new(0, 0, term.0, term.1), n, CONFIRM_CHROME)
}

pub(crate) fn result_list_height(term: (u16, u16), n: usize) -> usize {
    list_height(Rect::new(0, 0, term.0, term.1), n, 1)
}

fn mark_glyph(th: &Theme, m: Mark) -> (&'static str, Style) {
    let g = th.g();
    match m {
        Mark::ToSystem => (g.to_system, th.plain()),
        Mark::ToRepo => (g.to_repo, th.plain()),
        Mark::Add => (g.add, th.success()),
        Mark::Remove => (g.remove, th.removed()),
        Mark::Warn => (g.blocked, th.warn()),
        Mark::Skip => (g.dot, th.dim()),
        Mark::None => (" ", th.plain()),
    }
}

fn tone_style(th: &Theme, t: Tone) -> Style {
    match t {
        Tone::Plain => th.plain(),
        Tone::Dim => th.dim(),
        Tone::Good => th.success(),
        Tone::Warn => th.warn(),
        Tone::Bad => th.error(),
    }
}

fn dlines_to_text(
    lines: &[DLine],
    scroll: usize,
    h: usize,
    w: usize,
    th: &Theme,
) -> Vec<Line<'static>> {
    let path_w = lines
        .iter()
        .map(|l| width(&l.left))
        .max()
        .unwrap_or(0)
        .min(w.saturating_sub(18))
        .min(w * 55 / 100)
        .max(8);
    lines
        .iter()
        .skip(scroll)
        .take(h)
        .map(|l| {
            let (glyph, gstyle) = mark_glyph(th, l.mark);
            let left_room = if l.right.is_empty() {
                w.saturating_sub(3)
            } else {
                path_w
            };
            let left = pad_right(&truncate(&l.left, left_room, th.g().ellipsis), left_room);
            let right_room = w.saturating_sub(3 + left_room + 2);
            let right = truncate(&l.right, right_room, th.g().ellipsis);
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(glyph.to_string(), gstyle),
                Span::raw(" "),
                Span::styled(
                    left,
                    if l.tone == Tone::Dim {
                        th.dim()
                    } else {
                        th.plain()
                    },
                ),
            ];
            if !right.is_empty() {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(right, tone_style(th, l.tone)));
            }
            Line::from(spans)
        })
        .collect()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

pub(super) fn confirm(f: &mut Frame, term: Rect, s: &State, c: &ConfirmState, th: &Theme) {
    let g = th.g();
    let lines = confirm_lines(&c.what);
    let n = lines.len();
    let list_h = confirm_list_height((term.width, term.height), n);
    let w = dialog_width(term, 78);
    let area = dialog(term, w, (list_h + CONFIRM_CHROME + 2) as u16);

    let (title, summary, note) = match &c.what {
        ConfirmKind::Plan { kind, plan } => {
            let title = match kind {
                OpKind::Apply => format!("Apply {} repo {} system", g.dot, g.arrow),
                OpKind::Pull => format!("Pull {} system {} repo", g.dot, g.arrow),
                OpKind::Add => format!("Add {} system {} repo", g.dot, g.arrow),
                OpKind::Untrack => format!("Untrack {} remove from repo", g.dot),
            };
            let overwrites = plan.ops.iter().filter(|o| o.overwrites).count();
            let skipped = plan
                .warnings
                .iter()
                .filter(|w| matches!(w, Warning::Skipped { .. }))
                .count();
            let others = plan.warnings.len() - skipped;
            let mut parts = vec![plural(plan.ops.len(), "file", "files")];
            if *kind == OpKind::Untrack {
                parts.push("removed from the repo, system copies stay".to_string());
            } else if overwrites > 0 {
                parts.push(format!("{overwrites} overwritten"));
            }
            if others > 0 {
                parts.push(plural(others, "warning", "warnings"));
            }
            if skipped > 0 {
                parts.push(format!("{skipped} skipped"));
            }
            let note = if plan.is_destructive() {
                (
                    "Backup first (undo with u): ".to_string(),
                    Some(s.paths.backups_label.clone()),
                )
            } else {
                ("Nothing is overwritten; undo with u.".to_string(), None)
            };
            (title, parts.join(&format!(" {} ", g.dot)), note)
        }
        ConfirmKind::Undo(plan) => {
            let skipped = plan.items.iter().filter(|i| i.skip.is_some()).count();
            let mut parts = vec![plural(plan.restorable(), "file", "files")];
            if skipped > 0 {
                parts.push(format!("{skipped} skipped"));
            }
            (
                format!("Undo {} batch {}", g.dot, plan.batch_id),
                parts.join(&format!(" {} ", g.dot)),
                ("Files changed since then are left alone.".to_string(), None),
            )
        }
    };

    let inner = frame(f, area, Line::styled(format!(" {title} "), th.bold()), th);
    let iw = inner.width as usize;
    let mut out: Vec<Line<'static>> = Vec::with_capacity(list_h + CONFIRM_CHROME);
    out.push(Line::styled(
        format!(" {}", truncate(&summary, iw.saturating_sub(2), g.ellipsis)),
        th.plain(),
    ));
    let room = iw.saturating_sub(2);
    let note_text = match &note.1 {
        Some(path) => format!(
            "{}{}",
            note.0,
            truncate_left(path, room.saturating_sub(width(&note.0)), g.ellipsis)
        ),
        None => truncate(&note.0, room, g.ellipsis),
    };
    out.push(Line::styled(format!(" {note_text}"), th.dim()));
    out.push(Line::raw(""));
    let mut body = dlines_to_text(&lines, c.scroll, list_h, iw, th);
    while body.len() < list_h {
        body.push(Line::raw(""));
    }
    out.extend(body);
    out.push(Line::raw(""));
    let btn = |label: &str, focused: bool| -> Span<'static> {
        let text = format!("[ {label} ]");
        if focused {
            Span::styled(
                text,
                th.selected().add_modifier(ratatui::style::Modifier::BOLD),
            )
        } else {
            Span::styled(text, th.plain())
        }
    };
    out.push(
        Line::from(vec![
            btn("Cancel", c.focus == Focus::Cancel),
            Span::raw("   "),
            btn("Confirm", c.focus == Focus::Confirm),
        ])
        .alignment(Alignment::Center),
    );
    f.render_widget(Paragraph::new(Text::from(out)), inner);
    super::scrollbar(f, area, n, list_h, c.scroll, th);
}

// ---- result --------------------------------------------------------------------------

pub(super) fn result(f: &mut Frame, term: Rect, r: &ResultState, th: &Theme) {
    let g = th.g();
    let n = r.lines.len();
    let list_h = result_list_height((term.width, term.height), n);
    let w = dialog_width(term, 84);
    let area = dialog(term, w, (list_h + 1 + 2) as u16);
    let inner = frame(
        f,
        area,
        Line::styled(
            format!(" {} ", truncate(&r.title, w as usize - 4, g.ellipsis)),
            th.bold(),
        ),
        th,
    );
    let dl: Vec<DLine> = r
        .lines
        .iter()
        .map(|(tone, path, why)| {
            dline(
                *tone,
                if *tone == Tone::Bad {
                    Mark::Warn
                } else {
                    Mark::Skip
                },
                path.clone(),
                why.clone(),
            )
        })
        .collect();
    let mut out = vec![Line::raw("")];
    out.extend(dlines_to_text(
        &dl,
        r.scroll,
        list_h,
        inner.width as usize,
        th,
    ));
    out.truncate(inner.height as usize);
    f.render_widget(Paragraph::new(Text::from(out)), inner);
    super::scrollbar(f, area, n, list_h, r.scroll, th);
}
