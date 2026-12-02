use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Paragraph};

use super::util::{pad_right, truncate, width};
use crate::model::{Drift, Status};
use crate::tui::state::{DirNote, Row, RowKind, State, Tab, human_size};
use crate::tui::theme::Theme;

pub(super) fn render(f: &mut Frame, area: Rect, s: &State, th: &Theme) {
    let g = th.g();
    let v = s.view();

    let mut flags: Vec<String> = Vec::new();
    if !v.marked.is_empty() {
        flags.push(format!("{} marked", v.marked.len()));
    }
    if v.filter_active() {
        flags.push(format!("/{}", super::super::state::safe(&v.filter)));
    }
    if s.tab == Tab::Tracked && s.changed_only {
        flags.push("changed only".into());
    }
    if s.tab == Tab::Untracked && s.un.show_all {
        flags.push("all entries".into());
    }
    let mut block = Block::bordered()
        .border_set(th.border_set())
        .border_style(th.border())
        .title_top(Line::styled(format!(" {} ", s.tab.title()), th.bold()));
    if !flags.is_empty() {
        let max = (area.width as usize).saturating_sub(14);
        let text = truncate(&flags.join(&format!(" {} ", g.dot)), max, g.ellipsis);
        block = block.title_top(Line::styled(format!(" {text} "), th.accent()).right_aligned());
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width < 4 || inner.height == 0 {
        return;
    }

    if v.rows.is_empty() {
        f.render_widget(Paragraph::new(Text::from(empty_state(s, th))), inner);
        return;
    }

    let h = inner.height as usize;
    let sel = v.index().unwrap_or(0);
    let mut offset = v.offset.get().min(v.rows.len().saturating_sub(1));
    if sel < offset {
        offset = sel;
    } else if sel >= offset + h {
        offset = sel + 1 - h;
    }
    // Keep the last page full when the list shrinks.
    offset = offset.min(v.rows.len().saturating_sub(h));
    v.offset.set(offset);

    let w = inner.width as usize;
    let lines: Vec<Line<'static>> = v
        .rows
        .iter()
        .enumerate()
        .skip(offset)
        .take(h)
        .map(|(i, row)| row_line(s, row, w, i == sel, th))
        .collect();
    f.render_widget(Paragraph::new(Text::from(lines)), inner);
    super::scrollbar(f, area, v.rows.len(), h, offset, th);
}

fn empty_state(s: &State, th: &Theme) -> Vec<Line<'static>> {
    let dim = |t: &str| Line::styled(format!(" {t}"), th.dim());
    let v = s.view();
    match s.tab {
        Tab::Tracked => {
            if !s.loaded {
                vec![dim("scanning...")]
            } else if s.snapshot.is_empty() {
                vec![
                    dim("No tracked files yet."),
                    Line::raw(""),
                    dim("Press 2 for Untracked, select"),
                    dim("a file or directory, press a."),
                ]
            } else if v.filter_active() {
                vec![dim("no matches")]
            } else if s.changed_only {
                vec![
                    Line::styled(" everything is in sync".to_string(), th.success()),
                    Line::raw(""),
                    dim("c shows all files again."),
                ]
            } else {
                vec![dim("nothing to show")]
            }
        }
        Tab::Untracked => {
            if !s.un.listings.contains_key(&None) {
                vec![dim("loading...")]
            } else if v.filter_active() {
                vec![dim("no matches (only expanded directories are searched)")]
            } else {
                vec![dim("nothing to add here"), dim(". shows non-dot entries")]
            }
        }
    }
}

fn status_style(th: &Theme, st: &Status) -> (&'static str, Style) {
    let g = th.g();
    match st {
        Status::Synced => (g.synced, th.synced()),
        Status::Differs(_) => (g.differs, th.differs()),
        Status::Absent => (g.absent, th.absent()),
        Status::Blocked(_) => (g.blocked, th.blocked()),
    }
}

fn row_line(s: &State, row: &Row, w: usize, selected: bool, th: &Theme) -> Line<'static> {
    let g = th.g();
    let marked = s.view().marked.contains(&row.rel);

    // ---- right-hand side
    let mut right: Vec<Span<'static>> = Vec::new();
    match &row.kind {
        RowKind::Dir { agg, note, .. } => {
            if note.is_none() && s.tab == Tab::Untracked && agg.files > 0 {
                right.push(Span::styled("tracked inside", th.dim()));
            }
            if let Some(note) = note {
                let (t, st) = match note {
                    DirNote::Loading => (format!("loading{}", g.ellipsis), th.dim()),
                    DirNote::Empty => ("empty".to_string(), th.dim()),
                    DirNote::Unreadable => ("unreadable".to_string(), th.blocked()),
                };
                right.push(Span::styled(t, st));
            }
            for (n, glyph, st) in [
                (agg.differs, g.differs, th.differs()),
                (agg.absent, g.absent, th.absent()),
                (agg.blocked, g.blocked, th.blocked()),
            ] {
                if n > 0 {
                    if !right.is_empty() {
                        right.push(Span::raw(" "));
                    }
                    right.push(Span::styled(format!("{glyph}{n}"), st));
                }
            }
        }
        RowKind::File if s.tab == Tab::Tracked => {
            if let Some(e) = s.snapshot.get(&row.rel) {
                let (tag, st) = match &e.status {
                    Status::Differs(Drift::SystemChanged) => ("system", th.differs()),
                    Status::Differs(Drift::RepoChanged) => ("repo", th.differs()),
                    Status::Differs(Drift::Both) => ("both", th.differs()),
                    Status::Differs(Drift::Unknown) => ("", th.differs()),
                    Status::Absent => ("missing", th.absent()),
                    Status::Blocked(_) => ("blocked", th.blocked()),
                    Status::Synced => ("", th.dim()),
                };
                if !tag.is_empty() {
                    right.push(Span::styled(
                        tag.to_string(),
                        st.add_modifier(ratatui::style::Modifier::DIM),
                    ));
                }
            }
        }
        RowKind::File => {
            if let Some(n) = row.size {
                right.push(Span::styled(human_size(n), th.dim()));
            }
        }
        RowKind::Symlink => right.push(Span::styled("symlink", th.dim())),
        RowKind::Unreadable => right.push(Span::styled("unreadable", th.blocked())),
    }
    let right_w: usize = right.iter().map(|s| width(&s.content)).sum();

    // ---- left-hand side
    let (glyph, glyph_style, name_style): (&str, Style, Style) = match &row.kind {
        RowKind::Dir { open, .. } => (if *open { g.open } else { g.closed }, th.plain(), th.bold()),
        RowKind::File if s.tab == Tab::Tracked => {
            match s.snapshot.get(&row.rel).map(|e| &e.status) {
                Some(Status::Synced) | None => (g.synced, th.synced(), th.dim()),
                Some(st) => {
                    let (gl, style) = status_style(th, st);
                    (gl, style, th.plain())
                }
            }
        }
        RowKind::File => (g.add, th.info(), th.plain()),
        RowKind::Symlink => (g.symlink, th.dim(), th.dim()),
        RowKind::Unreadable => (g.blocked, th.blocked(), th.dim()),
    };
    let indent = "  ".repeat(row.depth);
    let mark = if marked { g.mark } else { " " };
    let prefix_w = 1 + 1 + width(&indent) + 1 + 1;
    let name_room = w.saturating_sub(prefix_w + if right_w > 0 { right_w + 1 } else { 0 });
    let name = truncate(&row.name, name_room, g.ellipsis);

    let mut spans: Vec<Span<'static>> = vec![
        Span::styled(mark.to_string(), th.accent()),
        Span::raw(" "),
        Span::raw(indent),
        Span::styled(glyph.to_string(), glyph_style),
        Span::raw(" "),
        Span::styled(name.clone(), name_style),
    ];
    let used = prefix_w + width(&name) + right_w;
    let gap = w.saturating_sub(used);
    spans.push(Span::raw(pad_right("", gap)));
    spans.extend(right);
    let mut line = Line::from(spans);
    if selected {
        line = line.patch_style(th.selected());
    }
    line
}
