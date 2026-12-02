//! Rendering. Pure functions of `&State` and a `Theme`; the only mutation is
//! the tree's scroll offset (a `Cell`).

mod footer;
mod header;
pub(crate) mod help;
pub(crate) mod modal;
pub(crate) mod preview;
mod tree;
pub(crate) mod util;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState};

use super::state::{Mode, State};
use super::theme::Theme;

pub(crate) const MIN_WIDTH: u16 = 40;
pub(crate) const MIN_HEIGHT: u16 = 10;
/// Side-by-side from this width on; stacked below.
pub(crate) const WIDE: u16 = 100;

pub(crate) struct Areas {
    pub header: Rect,
    pub tree: Option<Rect>,
    pub preview: Rect,
    pub footer: Rect,
}

pub(crate) fn too_small(term: Rect) -> bool {
    term.width < MIN_WIDTH || term.height < MIN_HEIGHT
}

pub(crate) fn areas(term: Rect, zoom: bool) -> Areas {
    let [header, body, footer] = term.layout(&Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ]));
    if zoom {
        return Areas {
            header,
            tree: None,
            preview: body,
            footer,
        };
    }
    let (tree, preview) = if term.width >= WIDE {
        let [t, p] = body.layout(&Layout::horizontal([
            Constraint::Percentage(38),
            Constraint::Fill(1),
        ]));
        (t, p)
    } else {
        let [t, p] = body.layout(&Layout::vertical([
            Constraint::Percentage(45),
            Constraint::Fill(1),
        ]));
        (t, p)
    };
    Areas {
        header,
        tree: Some(tree),
        preview,
        footer,
    }
}

fn bordered_inner(r: Rect) -> Rect {
    Block::bordered().inner(r)
}

/// Rows the tree can show.
pub(crate) fn tree_height(term: (u16, u16)) -> usize {
    let a = areas(Rect::new(0, 0, term.0, term.1), false);
    a.tree.map_or(0, |t| bordered_inner(t).height as usize)
}

/// Inner (text) rectangle of the preview pane.
pub(crate) fn preview_inner(term: (u16, u16), zoom: bool) -> Rect {
    let a = areas(Rect::new(0, 0, term.0, term.1), zoom);
    bordered_inner(a.preview)
}

pub(crate) fn render(f: &mut Frame, s: &State, th: &Theme) {
    let area = f.area();
    if too_small(area) {
        render_too_small(f, area, th);
        return;
    }
    let a = areas(area, s.preview.zoom);
    header::render(f, a.header, s, th);
    if let Some(t) = a.tree {
        tree::render(f, t, s, th);
    }
    preview::render(f, a.preview, s, th);
    footer::render(f, a.footer, s, th);
    match &s.mode {
        Mode::Menu { items, cursor } => modal::menu(f, area, s, items, *cursor, th),
        Mode::Confirm(c) => modal::confirm(f, area, s, c, th),
        Mode::Result(r) => modal::result(f, area, r, th),
        Mode::Help { scroll } => help::render(f, area, *scroll, th),
        Mode::Normal | Mode::Filter => {}
    }
}

fn render_too_small(f: &mut Frame, area: Rect, th: &Theme) {
    let lines = vec![
        Line::styled("terminal too small", th.bold()),
        Line::styled(
            format!(
                "need {MIN_WIDTH}x{MIN_HEIGHT}, have {}x{}",
                area.width, area.height
            ),
            th.dim(),
        ),
    ];
    let h = lines.len() as u16;
    let r = area.centered(Constraint::Fill(1), Constraint::Length(h.min(area.height)));
    f.render_widget(
        Paragraph::new(Text::from(lines)).alignment(Alignment::Center),
        r,
    );
}

/// A vertical scrollbar drawn over the right border of `area`.
pub(crate) fn scrollbar(
    f: &mut Frame,
    area: Rect,
    total: usize,
    viewport: usize,
    position: usize,
    th: &Theme,
) {
    if total <= viewport || viewport == 0 {
        return;
    }
    let g = th.g();
    let max = total - viewport;
    let mut state = ScrollbarState::new(max + 1)
        .viewport_content_length(viewport)
        .position(position.min(max));
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some(g.bar))
        .thumb_symbol(g.block)
        .track_style(th.border_dim())
        .thumb_style(th.plain());
    f.render_stateful_widget(
        bar,
        area.inner(Margin {
            vertical: 1,
            horizontal: 0,
        }),
        &mut state,
    );
}
