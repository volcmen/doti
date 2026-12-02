use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::util::{truncate, width};
use crate::tui::keys::{self, Ctx, HintCtx};
use crate::tui::state::{Level, Mode, State};
use crate::tui::theme::Theme;

/// Right-hand side: notice, busy spinner or the quitting note.
fn right_side(s: &State, th: &Theme) -> Option<(String, ratatui::style::Style)> {
    let g = th.g();
    if s.quitting {
        return Some((
            format!("{} finishing{}", th.spinner(s.now_ms), g.ellipsis),
            th.warn(),
        ));
    }
    if let Some(b) = &s.busy {
        return Some((
            format!("{} {}{}", th.spinner(s.now_ms), b.label, g.ellipsis),
            th.info(),
        ));
    }
    if let Some(n) = &s.notice {
        let style = match n.level {
            Level::Info => th.info(),
            Level::Success => th.success(),
            Level::Error => th.error(),
        };
        return Some((n.text.clone(), style));
    }
    if s.scanning {
        return Some((
            format!("{} scanning{}", th.spinner(s.now_ms), g.ellipsis),
            th.info(),
        ));
    }
    None
}

pub(super) fn render(f: &mut Frame, area: Rect, s: &State, th: &Theme) {
    let g = th.g();
    let total = area.width as usize;

    let right = right_side(s, th);
    let right_w = right
        .as_ref()
        .map_or(0, |(t, _)| width(t).min(total * 55 / 100));
    let right_text = right
        .as_ref()
        .map(|(t, st)| (truncate(t, right_w, g.ellipsis), *st));

    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut left_w = 1;
    let ctx = keys::ctx_of(&s.mode);
    if ctx == Ctx::Filter {
        let prompt = format!("/{}{}", s.view().filter, g.cursor);
        left_w += width(&prompt) + 2;
        spans.push(Span::styled(prompt, th.accent()));
        spans.push(Span::raw("  "));
    }
    let hint_ctx = HintCtx {
        ctx,
        tab: s.tab,
        dir_selected: s.selected_row().is_some_and(|r| r.is_dir()),
        zoom: s.preview.zoom && matches!(s.mode, Mode::Normal),
    };
    let mut hints = keys::hints(&hint_ctx);
    let avail = total.saturating_sub(left_w + right_w + 2);
    let cost = |h: &(u8, &str, &str)| width(h.1) + 1 + width(h.2) + 2;
    while hints.iter().map(cost).sum::<usize>().saturating_sub(2) > avail && hints.len() > 1 {
        // Drop the least important hint (latest in table order among equals).
        let worst = hints
            .iter()
            .enumerate()
            .max_by_key(|(i, h)| (h.0, *i))
            .map(|(i, _)| i)
            .unwrap_or(0);
        hints.remove(worst);
    }
    for (i, (_, key, desc)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled((*key).to_string(), th.bold()));
        spans.push(Span::styled(format!(" {desc}"), th.dim()));
    }
    let hints_w: usize = hints.iter().map(cost).sum::<usize>().saturating_sub(2);
    let used = left_w + hints_w;
    if let Some((text, style)) = right_text {
        let gap = total.saturating_sub(used + width(&text) + 1).max(1);
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(Span::styled(text, style));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
