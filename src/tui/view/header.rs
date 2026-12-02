use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::util::{truncate_left, width};
use crate::tui::state::{State, Tab};
use crate::tui::theme::Theme;

pub(super) fn render(f: &mut Frame, area: Rect, s: &State, th: &Theme) {
    let g = th.g();
    let total = area.width as usize;
    let c = s.snapshot.counts();

    let num = |n: usize, glyph: &'static str, style| -> Vec<Span<'static>> {
        let style = if n == 0 { th.dim() } else { style };
        vec![Span::styled(format!("{glyph} {n}"), style)]
    };
    let mut counts: Vec<Span<'static>> = Vec::new();
    for (i, (n, glyph, style)) in [
        (c.synced, g.synced, th.synced()),
        (c.differs, g.differs, th.differs()),
        (c.absent, g.absent, th.absent()),
        (c.blocked, g.blocked, th.blocked()),
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            counts.push(Span::raw("  "));
        }
        counts.extend(num(n, glyph, style));
    }
    let counts_w: usize = counts.iter().map(|s| width(&s.content)).sum();

    let mut tabs: Vec<Span<'static>> = Vec::new();
    for (i, tab) in [Tab::Tracked, Tab::Untracked].into_iter().enumerate() {
        let (l, r, style) = if tab == s.tab {
            ("[", "]", th.bold())
        } else {
            (" ", " ", th.dim())
        };
        tabs.push(Span::styled(
            format!("{l}{} {}{r}", i + 1, tab.title()),
            style,
        ));
    }
    tabs.insert(1, Span::raw(" "));
    let tabs_w: usize = tabs.iter().map(|s| width(&s.content)).sum();

    let lead = " doti  ";
    let show_counts = total >= width(lead) + 14 + counts_w + 3 + tabs_w;
    let right_w = tabs_w + if show_counts { counts_w + 3 } else { 0 };
    let repo_room = total.saturating_sub(width(lead) + right_w + 2);
    let repo = truncate_left(&s.paths.repo_label, repo_room, g.ellipsis);

    let used = width(lead) + width(&repo) + right_w;
    let gap = total.saturating_sub(used).max(1);

    let mut spans = vec![
        Span::styled(" doti", th.accent()),
        Span::raw("  "),
        Span::styled(repo, th.plain()),
        Span::raw(" ".repeat(gap)),
    ];
    if show_counts {
        spans.extend(counts);
        spans.push(Span::raw("   "));
    }
    spans.extend(tabs);
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
