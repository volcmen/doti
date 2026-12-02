use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Paragraph};

use super::util::{slice_cols, truncate, truncate_left, width};
use crate::text::{DiffKind, DiffLine};
use crate::tui::state::{PreviewBody, PreviewData, State, Tone, rel_text};
use crate::tui::theme::Theme;

/// What fits in the preview pane for one piece of content.
pub(crate) struct Metrics {
    /// Columns taken by the line-number gutter (fixed while panning).
    pub gutter: usize,
    /// Columns left for text.
    pub text_w: usize,
    /// Visible lines.
    pub height: usize,
}

pub(crate) fn metrics(inner: Rect, d: &PreviewData) -> Metrics {
    let gutter = d.gutter_width();
    Metrics {
        gutter,
        text_w: (inner.width as usize).saturating_sub(gutter),
        height: inner.height as usize,
    }
}

fn tone_style(th: &Theme, tone: Tone) -> Style {
    match tone {
        Tone::Plain => th.plain(),
        Tone::Dim => th.dim(),
        Tone::Good => th.success(),
        Tone::Warn => th.warn(),
        Tone::Bad => th.error(),
    }
}

pub(super) fn render(f: &mut Frame, area: Rect, s: &State, th: &Theme) {
    let g = th.g();
    let shown = s.preview.shown.as_ref();

    // ---- title
    let aw = area.width as usize;
    let mut title: Vec<Span<'static>> = vec![Span::raw(" ")];
    match shown {
        Some((key, data)) => {
            let label = data.label.to_string();
            let detail = data.detail.clone().unwrap_or_default();
            let fixed = width(&label) + 2 * (width(g.dot) + 2) + width(&detail) + 2;
            let room = aw.saturating_sub(fixed + 2).max(8);
            let path = truncate_left(&rel_text(&key.rel), room, g.ellipsis);
            title.push(Span::styled(label, th.bold()));
            title.push(Span::styled(format!(" {} ", g.dot), th.dim()));
            title.push(Span::raw(path));
            if !detail.is_empty() {
                title.push(Span::styled(format!(" {} ", g.dot), th.dim()));
                let style = if data.label == "Diff" {
                    th.differs()
                } else {
                    th.dim()
                };
                title.push(Span::styled(
                    truncate(&detail, aw.saturating_sub(10), g.ellipsis),
                    style,
                ));
            }
        }
        None => title.push(Span::styled("Preview", th.bold())),
    }
    title.push(Span::raw(" "));
    let mut block = Block::bordered()
        .border_set(th.border_set())
        .border_style(th.border_dim())
        .title_top(Line::from(title));
    if s.preview.zoom {
        block = block.title_bottom(Line::styled(" z or Esc: back ", th.dim()).right_aligned());
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some((_, data)) = shown else {
        let text = if s.view().rows.is_empty() {
            "nothing selected"
        } else {
            "loading..."
        };
        f.render_widget(
            Paragraph::new(Line::styled(format!(" {text}"), th.dim())),
            inner,
        );
        return;
    };

    let m = metrics(inner, data);
    let y0 = s.preview.scroll_y;
    let x0 = s.preview.scroll_x;
    let lines: Vec<Line<'static>> = match &data.body {
        PreviewBody::Diff(dl) => dl
            .iter()
            .skip(y0)
            .take(m.height)
            .map(|l| diff_line(l, &m, x0, th, gutter_digits(&m)))
            .collect(),
        PreviewBody::Text { lines, note } => {
            let dw = m.gutter.saturating_sub(4);
            (y0..y0 + m.height)
                .map_while(|i| {
                    if let Some(t) = lines.get(i) {
                        Some(Line::from(vec![
                            Span::styled(format!(" {:>dw$} {} ", i + 1, g.bar), th.dim()),
                            Span::raw(slice_cols(t, x0, m.text_w)),
                        ]))
                    } else if i == lines.len() {
                        note.as_ref()
                            .map(|n| Line::styled(format!(" {} {n}", g.dot), th.dim()))
                    } else {
                        None
                    }
                })
                .collect()
        }
        PreviewBody::Notice(nl) => nl
            .iter()
            .skip(y0)
            .take(m.height)
            .map(|(tone, t)| Line::styled(format!(" {t}"), tone_style(th, *tone)))
            .collect(),
    };
    f.render_widget(Paragraph::new(Text::from(lines)), inner);
    super::scrollbar(f, area, data.line_count(), m.height, y0, th);
}

fn gutter_digits(m: &Metrics) -> usize {
    m.gutter.saturating_sub(5) / 2
}

fn diff_line(l: &DiffLine, m: &Metrics, x0: usize, th: &Theme, dw: usize) -> Line<'static> {
    let num = |n: Option<usize>| match n {
        Some(n) => format!("{n:>dw$}"),
        None => " ".repeat(dw),
    };
    match l.kind {
        DiffKind::Header => Line::styled(
            truncate(&l.text, m.gutter + m.text_w, ""),
            th.bold().add_modifier(ratatui::style::Modifier::DIM),
        ),
        DiffKind::Hunk => Line::styled(truncate(&l.text, m.gutter + m.text_w, ""), th.hunk()),
        DiffKind::Notice => Line::styled(
            truncate(&format!(" {}", l.text), m.gutter + m.text_w, ""),
            th.dim(),
        ),
        DiffKind::Context | DiffKind::Added | DiffKind::Removed => {
            let (sign, style) = match l.kind {
                DiffKind::Added => ("+", th.added()),
                DiffKind::Removed => ("-", th.removed()),
                _ => (" ", th.plain()),
            };
            Line::from(vec![
                Span::styled(format!(" {} {} ", num(l.old_no), num(l.new_no)), th.dim()),
                Span::styled(format!("{sign} "), style),
                Span::styled(slice_cols(&l.text, x0, m.text_w.saturating_sub(0)), style),
            ])
        }
    }
}
