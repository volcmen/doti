//! Styles and glyphs. ANSI-16 named colours plus BOLD/DIM/REVERSED only; no
//! hard-coded white or black. With `NO_COLOR` set (non-empty) only modifiers
//! remain; `DOTI_ASCII=1` swaps every non-ASCII glyph for a plain fallback.

use std::ffi::OsString;

use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;

pub(crate) struct Glyphs {
    pub synced: &'static str,
    pub differs: &'static str,
    pub absent: &'static str,
    pub blocked: &'static str,
    pub add: &'static str,
    pub closed: &'static str,
    pub open: &'static str,
    pub mark: &'static str,
    pub symlink: &'static str,
    pub to_system: &'static str,
    pub to_repo: &'static str,
    pub remove: &'static str,
    pub ellipsis: &'static str,
    pub arrow: &'static str,
    pub dot: &'static str,
    pub spinner: &'static [&'static str],
    pub cursor: &'static str,
    pub bar: &'static str,
    pub block: &'static str,
}

const UNICODE: Glyphs = Glyphs {
    synced: "✓",
    differs: "≠",
    absent: "✗",
    blocked: "!",
    add: "+",
    closed: "▸",
    open: "▾",
    mark: "●",
    symlink: "⇢",
    to_system: "→",
    to_repo: "←",
    remove: "−",
    ellipsis: "…",
    arrow: "→",
    dot: "·",
    spinner: &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
    cursor: "▏",
    bar: "│",
    block: "█",
};

const ASCII: Glyphs = Glyphs {
    synced: "=",
    differs: "~",
    absent: "x",
    blocked: "!",
    add: "+",
    closed: ">",
    open: "v",
    mark: "*",
    symlink: "@",
    to_system: ">",
    to_repo: "<",
    remove: "-",
    ellipsis: "~",
    arrow: "->",
    dot: "-",
    spinner: &["|", "/", "-", "\\"],
    cursor: "_",
    bar: "|",
    block: "#",
};

const ASCII_BORDER: border::Set<'static> = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Theme {
    pub color: bool,
    pub ascii: bool,
}

impl Theme {
    pub fn new(color: bool, ascii: bool) -> Theme {
        Theme { color, ascii }
    }

    /// `NO_COLOR` (non-empty) disables colour; `DOTI_ASCII=1` selects ASCII glyphs.
    pub fn from_vars(vars: &impl Fn(&str) -> Option<OsString>) -> Theme {
        let color = vars("NO_COLOR").is_none_or(|v| v.is_empty());
        let ascii = vars("DOTI_ASCII").is_some_and(|v| v == "1");
        Theme::new(color, ascii)
    }

    pub fn g(&self) -> &'static Glyphs {
        if self.ascii { &ASCII } else { &UNICODE }
    }

    pub fn border_set(&self) -> border::Set<'static> {
        if self.ascii {
            ASCII_BORDER
        } else {
            border::ROUNDED
        }
    }

    fn fg(&self, c: Color) -> Style {
        if self.color {
            Style::new().fg(c)
        } else {
            Style::new()
        }
    }

    pub fn plain(&self) -> Style {
        Style::new()
    }
    pub fn bold(&self) -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }
    pub fn dim(&self) -> Style {
        Style::new().add_modifier(Modifier::DIM)
    }
    pub fn selected(&self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }
    pub fn synced(&self) -> Style {
        self.fg(Color::Green)
    }
    pub fn differs(&self) -> Style {
        self.fg(Color::Yellow)
    }
    pub fn absent(&self) -> Style {
        self.fg(Color::Red)
    }
    pub fn blocked(&self) -> Style {
        self.fg(Color::Magenta)
    }
    pub fn added(&self) -> Style {
        self.fg(Color::Green)
    }
    pub fn removed(&self) -> Style {
        self.fg(Color::Red)
    }
    pub fn hunk(&self) -> Style {
        self.fg(Color::Cyan)
    }
    pub fn accent(&self) -> Style {
        self.fg(Color::Cyan).add_modifier(Modifier::BOLD)
    }
    pub fn warn(&self) -> Style {
        self.fg(Color::Yellow)
    }
    pub fn error(&self) -> Style {
        self.fg(Color::Red).add_modifier(Modifier::BOLD)
    }
    pub fn success(&self) -> Style {
        self.fg(Color::Green)
    }
    pub fn info(&self) -> Style {
        self.fg(Color::Cyan)
    }
    pub fn border(&self) -> Style {
        Style::new()
    }
    pub fn border_dim(&self) -> Style {
        self.dim()
    }

    pub fn spinner(&self, now_ms: u64) -> &'static str {
        let frames = self.g().spinner;
        let i = (now_ms / 80) as usize % frames.len();
        frames[i]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_color_removes_all_colours() {
        let t = Theme::from_vars(&|k| (k == "NO_COLOR").then(|| OsString::from("1")));
        assert!(!t.color);
        for s in [t.synced(), t.differs(), t.absent(), t.error(), t.hunk()] {
            assert_eq!(s.fg, None);
        }
        assert!(t.error().add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn empty_no_color_is_ignored_and_ascii_switch() {
        let t = Theme::from_vars(&|k| match k {
            "NO_COLOR" => Some(OsString::new()),
            "DOTI_ASCII" => Some(OsString::from("1")),
            _ => None,
        });
        assert!(t.color && t.ascii);
        assert!(t.g().synced.is_ascii() && t.g().spinner.iter().all(|s| s.is_ascii()));
        assert!(t.border_set().top_left.is_ascii());
    }

    #[test]
    fn unicode_glyphs_are_single_cell() {
        use unicode_width::UnicodeWidthStr;
        let g = Theme::new(true, false).g();
        for s in [
            g.synced, g.differs, g.absent, g.blocked, g.closed, g.open, g.mark, g.symlink,
            g.ellipsis,
        ] {
            assert_eq!(s.width(), 1, "{s}");
        }
    }
}
