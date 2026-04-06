use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Tabs},
    Frame,
};

use crate::app::{App, DiffKind, Mode, PanelContent, PopupState, Tab};
use crate::link::Status;

pub fn render(f: &mut Frame, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .split(f.area());

    render_header(f, app, chunks[0]);
    render_tree(f, app, chunks[1]);
    render_panel(f, app, chunks[2]);
    render_status_bar(f, app, chunks[3]);

    match &app.mode {
        Mode::Popup(popup) => render_popup(f, popup),
        Mode::Help => render_help_overlay(f),
        _ => {}
    }
}

fn render_header(f: &mut Frame, app: &App, area: Rect) {
    let (synced, differs, absent) = app.stats();
    let titles = vec![
        Line::from(format!(" Tracked ({}) ", app.entries.len())),
        Line::from(format!(" Untracked ({}) ", app.untracked.len())),
    ];
    let sel = match app.tab { Tab::Tracked => 0, Tab::Untracked => 1 };
    let tabs = Tabs::new(titles)
        .select(sel)
        .highlight_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
        .block(Block::default().borders(Borders::ALL).title(format!(
            " doti  {synced} synced · {differs} differs · {absent} absent "
        )));
    f.render_widget(tabs, area);
}

fn render_tree(f: &mut Frame, app: &mut App, area: Rect) {
    let items: Vec<ListItem> = {
        let tree = app.current_tree();
        app.visible.iter().map(|&ti| {
            let node = &tree[ti];
            let indent = "  ".repeat(node.depth);

            if node.is_dir {
                let arrow = if node.expanded { "▼" } else { "▶" };
                ListItem::new(Line::from(vec![
                    Span::raw(indent),
                    Span::styled(
                        format!("{arrow} {}", node.name),
                        Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
                    ),
                ]))
            } else {
                let (icon, color) = match app.tab {
                    Tab::Tracked => match node.entry_idx.map(|i| app.entries[i].status) {
                        Some(Status::Synced) => ("✓", Color::Green),
                        Some(Status::Absent) => ("✗", Color::Yellow),
                        Some(Status::Differs) => ("⚠", Color::Red),
                        None => (" ", Color::White),
                    },
                    Tab::Untracked => ("+", Color::Blue),
                };
                ListItem::new(Line::from(vec![
                    Span::raw(indent),
                    Span::styled(format!("{icon} "), Style::default().fg(color)),
                    Span::styled(node.name.clone(), Style::default().fg(color)),
                ]))
            }
        }).collect()
    };

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▸ ");

    f.render_stateful_widget(list, area, &mut app.list_state);
}

fn render_panel(f: &mut Frame, app: &App, area: Rect) {
    if let Some((ref msg, is_err)) = app.message {
        let color = if is_err { Color::Red } else { Color::Green };
        let block = Block::default().borders(Borders::ALL).title(" Status ");
        f.render_widget(
            Paragraph::new(format!(" {msg}")).style(Style::default().fg(color)).block(block),
            area,
        );
        return;
    }

    match &app.panel {
        PanelContent::Diff { lines } => {
            let total = lines.len();
            let block = Block::default().borders(Borders::ALL).title(format!(
                " Diff (repo vs system) [{}/{total}] ", app.panel_scroll + 1
            ));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let height = inner.height as usize;
            let visible: Vec<Line> = lines.iter()
                .skip(app.panel_scroll)
                .take(height)
                .map(|dl| {
                    let style = match dl.kind {
                        DiffKind::Added => Style::default().fg(Color::Green),
                        DiffKind::Removed => Style::default().fg(Color::Red),
                        DiffKind::Header => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                        DiffKind::Context => Style::default().fg(Color::DarkGray),
                    };
                    Line::from(Span::styled(&dl.text, style))
                })
                .collect();

            f.render_widget(Paragraph::new(visible), inner);
        }

        PanelContent::Preview { lines, label } => {
            let total = lines.len();
            let block = Block::default().borders(Borders::ALL).title(format!(
                " {label} [{}/{total}] ", app.panel_scroll + 1
            ));
            let inner = block.inner(area);
            f.render_widget(block, area);

            let height = inner.height as usize;
            let visible: Vec<Line> = lines.iter()
                .skip(app.panel_scroll)
                .take(height)
                .enumerate()
                .map(|(i, line)| {
                    let num = app.panel_scroll + i + 1;
                    Line::from(vec![
                        Span::styled(format!("{num:>4} "), Style::default().fg(Color::DarkGray)),
                        Span::raw(line),
                    ])
                })
                .collect();

            f.render_widget(Paragraph::new(visible), inner);
        }

        PanelContent::Info(lines) => {
            let block = Block::default().borders(Borders::ALL).title(" Details ");
            let text: Vec<Line> = lines.iter().map(|l| Line::from(l.as_str())).collect();
            f.render_widget(Paragraph::new(text).block(block), area);
        }

        PanelContent::Empty => {
            let block = Block::default().borders(Borders::ALL).title(" Details ");
            f.render_widget(Paragraph::new(" (empty)").block(block), area);
        }
    }
}

fn status_bar_spans(app: &App) -> Vec<Span<'static>> {
    let key = Style::default().fg(Color::DarkGray);
    let desc = Style::default().fg(Color::Gray);
    let sep = Span::styled("  ", key);

    let mut spans: Vec<Span> = vec![Span::raw(" ")];

    let is_dir = app.selected_is_dir();

    match app.tab {
        Tab::Tracked => {
            let suffix = if is_dir { " all" } else { "" };
            spans.extend([
                Span::styled("l", desc), Span::styled(format!(" apply{suffix}"), key), sep.clone(),
                Span::styled("p", desc), Span::styled(format!(" pull{suffix}"), key), sep.clone(),
                Span::styled("b", desc), Span::styled(format!(" backup{suffix}"), key), sep.clone(),
                Span::styled("d", desc), Span::styled(format!(" delete{suffix}"), key), sep.clone(),
            ]);
        }
        Tab::Untracked => {
            let suffix = if is_dir { " all" } else { "" };
            spans.extend([
                Span::styled("a", desc), Span::styled(format!(" add{suffix}"), key), sep.clone(),
            ]);
        }
    }

    if is_dir {
        spans.extend([
            Span::styled("Space", desc), Span::styled(" open", key), sep.clone(),
        ]);
    }

    spans.extend([
        Span::styled("Enter", desc), Span::styled(" actions", key), sep.clone(),
        Span::styled("Tab", desc), Span::styled(" switch", key), sep.clone(),
        Span::styled("?", desc), Span::styled(" help", key), sep.clone(),
        Span::styled("q", desc), Span::styled(" quit", key),
    ]);

    spans
}

fn render_status_bar(f: &mut Frame, app: &App, area: Rect) {
    f.render_widget(Paragraph::new(Line::from(status_bar_spans(app))), area);
}

fn render_help_overlay(f: &mut Frame) {
    let area = centered_rect(60, 28, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Help — press any key to close ")
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let key = Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(Color::DarkGray);
    let head = Style::default().fg(Color::White).add_modifier(Modifier::BOLD);

    let lines = vec![
        Line::from(Span::styled(" Navigation", head)),
        help_line("  j / k, ↑ / ↓", "Move cursor up/down", key, dim),
        help_line("  g / G", "Jump to top / bottom", key, dim),
        help_line("  h / ←", "Collapse dir or go to parent", key, dim),
        help_line("  → / Space", "Expand directory", key, dim),
        help_line("  Enter", "Open actions popup (file or dir)", key, dim),
        help_line("  Tab", "Switch tracked ↔ untracked", key, dim),
        Line::from(""),
        Line::from(Span::styled(" Tracked tab", head)),
        help_line("  l", "Apply — repo → system (file or dir)", key, dim),
        help_line("  p", "Pull — system → repo (file or dir)", key, dim),
        help_line("  b", "Backup + apply (file or dir)", key, dim),
        help_line("  d", "Delete from repo (file or dir)", key, dim),
        Line::from(""),
        Line::from(Span::styled(" Untracked tab", head)),
        help_line("  a", "Add — file or entire dir to repo", key, dim),
        Line::from(""),
        Line::from(Span::styled(" Panel", head)),
        help_line("  J / K", "Scroll diff/preview down/up", key, dim),
        help_line("  PgDn / PgUp", "Scroll diff/preview (faster)", key, dim),
        Line::from(""),
        Line::from(Span::styled(" General", head)),
        help_line("  r", "Refresh all", key, dim),
        help_line("  ?", "Toggle this help", key, dim),
        help_line("  q / Esc", "Quit", key, dim),
    ];

    f.render_widget(Paragraph::new(lines), inner);
}

fn help_line<'a>(keys: &'a str, desc: &'a str, key_style: Style, desc_style: Style) -> Line<'a> {
    Line::from(vec![
        Span::styled(format!("{keys:<16}"), key_style),
        Span::styled(desc, desc_style),
    ])
}

fn render_popup(f: &mut Frame, popup: &PopupState) {
    let h = (popup.info_lines.len() + popup.actions.len() + 5) as u16;
    let area = centered_rect(52, h, f.area());

    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} ", popup.title))
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    for info in &popup.info_lines {
        lines.push(Line::from(Span::styled(
            format!(" {info}"),
            Style::default().fg(Color::Gray),
        )));
    }
    lines.push(Line::from(""));

    for (i, (label, _, enabled)) in popup.actions.iter().enumerate() {
        let (prefix, style) = if !enabled {
            ("   ", Style::default().fg(Color::DarkGray))
        } else if i == popup.selected {
            (" ▶ ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
        } else {
            ("   ", Style::default())
        };
        lines.push(Line::from(Span::styled(format!("{prefix}{label}"), style)));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " [Enter] confirm  [Esc] cancel",
        Style::default().fg(Color::DarkGray),
    )));

    f.render_widget(Paragraph::new(lines), inner);
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(area.width), height.min(area.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, PanelContent, Tab};
    use crate::tree;
    use ratatui::widgets::ListState;
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::path::PathBuf;

    fn make_app() -> App {
        App {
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
            repo_root: PathBuf::from("/tmp/doti_test_repo"),
            home_dir: PathBuf::from("/tmp/doti_test_home"),
        }
    }

    fn bar_text(app: &App) -> String {
        status_bar_spans(app)
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
    }

    #[test]
    fn tracked_file_shows_action_keys() {
        let mut app = make_app();
        app.tab = Tab::Tracked;
        // Add a file node so cursor points to a file
        app.tracked_tree = tree::build(
            &[("test.conf".to_string(), 0)],
            &[],
        );
        app.sync_visible();

        let text = bar_text(&app);
        assert!(text.contains("l apply"), "should show apply: {text}");
        assert!(text.contains("p pull"), "should show pull: {text}");
        assert!(text.contains("b backup"), "should show backup: {text}");
        assert!(text.contains("d delete"), "should show delete: {text}");
        assert!(!text.contains(" all"), "file should not show 'all': {text}");
        assert!(!text.contains("Space open"), "file should not show Space open: {text}");
    }

    #[test]
    fn tracked_dir_shows_bulk_keys() {
        let mut app = make_app();
        app.tab = Tab::Tracked;
        app.tracked_tree = tree::build(
            &[(".config/a.conf".to_string(), 0)],
            &[],
        );
        app.sync_visible();
        // cursor=0 should be the .config dir
        app.cursor = 0;

        let text = bar_text(&app);
        assert!(text.contains("l apply all"), "dir should show 'apply all': {text}");
        assert!(text.contains("p pull all"), "dir should show 'pull all': {text}");
        assert!(text.contains("d delete all"), "dir should show 'delete all': {text}");
        assert!(text.contains("Space open"), "dir should show 'Space open': {text}");
    }

    #[test]
    fn untracked_file_shows_add() {
        let mut app = make_app();
        app.tab = Tab::Untracked;
        app.untracked_tree = tree::build(
            &[("test.conf".to_string(), 0)],
            &[],
        );
        app.visible = tree::visible(&app.untracked_tree);
        app.cursor = 0;

        let text = bar_text(&app);
        assert!(text.contains("a add"), "should show add: {text}");
        assert!(!text.contains("a add all"), "file should not show 'add all': {text}");
        // Should NOT show tracked keys
        assert!(!text.contains("l apply"), "should not show tracked keys: {text}");
    }

    #[test]
    fn untracked_dir_shows_add_all() {
        let mut app = make_app();
        app.tab = Tab::Untracked;
        app.untracked_tree = tree::build(
            &[(".config/a.conf".to_string(), 0)],
            &[".config".to_string()],
        );
        for node in &mut app.untracked_tree {
            if node.is_dir { node.expanded = true; }
        }
        app.visible = tree::visible(&app.untracked_tree);
        app.cursor = 0;

        let text = bar_text(&app);
        assert!(text.contains("a add all"), "dir should show 'add all': {text}");
    }

    #[test]
    fn common_keys_always_present() {
        for tab in [Tab::Tracked, Tab::Untracked] {
            let mut app = make_app();
            app.tab = tab;
            let text = bar_text(&app);
            assert!(text.contains("Enter actions"), "should show Enter: {text}");
            assert!(text.contains("Tab switch"), "should show Tab: {text}");
            assert!(text.contains("? help"), "should show help: {text}");
            assert!(text.contains("q quit"), "should show quit: {text}");
        }
    }
}
