//! The help overlay, generated from the key table.

use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::util::{pad_right, truncate};
use crate::tui::keys;
use crate::tui::theme::Theme;

const LABEL_W: usize = 16;

fn lines(th: &Theme) -> Vec<Line<'static>> {
    let g = th.g();
    let mut out: Vec<Line<'static>> = Vec::new();
    for (name, rows) in keys::help_groups() {
        if !out.is_empty() {
            out.push(Line::raw(""));
        }
        out.push(Line::styled(format!(" {name}"), th.bold()));
        for r in rows {
            out.push(Line::from(vec![
                Span::raw("   "),
                Span::styled(pad_right(r.label, LABEL_W), th.accent()),
                Span::raw(r.desc.to_string()),
            ]));
        }
    }
    out.push(Line::raw(""));
    out.push(Line::styled(" Status".to_string(), th.bold()));
    for (glyph, style, text) in [
        (g.synced, th.synced(), "in sync"),
        (
            g.differs,
            th.differs(),
            "differs: system, repo or both changed since the last sync",
        ),
        (
            g.absent,
            th.absent(),
            "in the repo but missing on the system",
        ),
        (
            g.blocked,
            th.blocked(),
            "blocked: symlink, special file or hard link",
        ),
        (g.add, th.info(), "untracked file you can add"),
        (
            g.mark,
            th.accent(),
            "marked: actions apply to all marked entries",
        ),
    ] {
        out.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(pad_right(glyph, LABEL_W), style),
            Span::raw(text.to_string()),
        ]));
    }
    out.push(Line::raw(""));
    out.push(Line::styled(
        " Diffs show what apply would do: - lines are on the system, + lines come from the repo."
            .to_string(),
        th.dim(),
    ));
    out
}

pub(crate) fn line_count() -> usize {
    lines(&Theme::new(false, false)).len()
}

fn area(term: Rect, n: usize) -> Rect {
    let w = (term.width.saturating_sub(4))
        .min(84)
        .max(term.width.min(36));
    let h = ((n + 2) as u16).min(term.height.saturating_sub(2).max(3));
    term.centered(Constraint::Length(w), Constraint::Length(h))
}

pub(crate) fn list_height(term: (u16, u16)) -> usize {
    let a = area(Rect::new(0, 0, term.0, term.1), line_count());
    a.height.saturating_sub(2) as usize
}

pub(super) fn render(f: &mut Frame, term: Rect, scroll: usize, th: &Theme) {
    let all = lines(th);
    let a = area(term, all.len());
    f.render_widget(Clear, a);
    let block = Block::bordered()
        .border_set(th.border_set())
        .title_top(Line::styled(" Help ".to_string(), th.bold()));
    let inner = block.inner(a);
    f.render_widget(block, a);
    let h = inner.height as usize;
    let w = inner.width as usize;
    let visible: Vec<Line<'static>> = all
        .into_iter()
        .skip(scroll)
        .take(h)
        .map(|l| {
            // Clip on the right instead of wrapping.
            let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            if super::util::width(&text) > w {
                let mut spans = l.spans.clone();
                if let Some(last) = spans.last_mut() {
                    let used: usize = l
                        .spans
                        .iter()
                        .rev()
                        .skip(1)
                        .map(|s| super::util::width(&s.content))
                        .sum();
                    last.content =
                        truncate(&last.content, w.saturating_sub(used), th.g().ellipsis).into();
                }
                Line::from(spans)
            } else {
                l
            }
        })
        .collect();
    f.render_widget(Paragraph::new(Text::from(visible)), inner);
    super::scrollbar(f, a, line_count(), h, scroll, th);
}
