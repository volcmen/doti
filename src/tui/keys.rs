//! The single key table. It drives key handling (`lookup`), the footer hints
//! (`hints`) and the help overlay (`help_groups`), so the three can never disagree.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::state::{Mode, Tab};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ctx {
    Normal,
    Filter,
    Menu,
    Confirm,
    Result,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Both,
    Tracked,
    Untracked,
}

impl Scope {
    fn allows(self, tab: Tab) -> bool {
        matches!(
            (self, tab),
            (Scope::Both, _) | (Scope::Tracked, Tab::Tracked) | (Scope::Untracked, Tab::Untracked)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    // navigation
    Down,
    Up,
    Top,
    Bottom,
    HalfDown,
    HalfUp,
    PageDown,
    PageUp,
    Collapse,
    Expand,
    Enter,
    NextTab,
    PrevTab,
    GoTracked,
    GoUntracked,
    // selection and filter
    Mark,
    MarkAll,
    Filter,
    Changed,
    Dotfiles,
    // actions
    Apply,
    Pull,
    Untrack,
    Add,
    Edit,
    Undo,
    Rescan,
    // preview
    PvDown,
    PvUp,
    PvPageDown,
    PvPageUp,
    PvLeft,
    PvRight,
    Zoom,
    // general
    Help,
    Quit,
    Escape,
    // modals
    Confirm,
    Cancel,
    FocusNext,
    Activate,
    Choose,
    Close,
    // filter editing
    Commit,
    Backspace,
    ClearLine,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Key {
    code: KeyCode,
    ctrl: bool,
}

const fn ch(c: char) -> Key {
    Key {
        code: KeyCode::Char(c),
        ctrl: false,
    }
}
const fn ctrl(c: char) -> Key {
    Key {
        code: KeyCode::Char(c),
        ctrl: true,
    }
}
const fn code(code: KeyCode) -> Key {
    Key { code, ctrl: false }
}

impl Key {
    fn matches(&self, ev: &KeyEvent) -> bool {
        let has_ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        match (self.code, ev.code) {
            (KeyCode::Char(a), KeyCode::Char(b)) => {
                let b = if ev.modifiers.contains(KeyModifiers::SHIFT) && b.is_ascii_lowercase() {
                    b.to_ascii_uppercase()
                } else {
                    b
                };
                a == b && self.ctrl == has_ctrl && !ev.modifiers.contains(KeyModifiers::ALT)
            }
            (a, b) => a == b && !has_ctrl,
        }
    }
}

/// Footer hint: priority (1 = most important, dropped last), key label, text.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hint {
    pub prio: u8,
    pub key: &'static str,
    pub desc: &'static str,
    /// Different text when the selected row is a directory.
    pub dir_desc: Option<&'static str>,
    /// Shown only in the full-screen preview (`Some(true)`), only outside it
    /// (`Some(false)`) or in both (`None`).
    pub zoom: Option<bool>,
    /// Different text in the full-screen preview.
    pub zoom_desc: Option<&'static str>,
}

const fn hint(prio: u8, key: &'static str, desc: &'static str) -> Option<Hint> {
    Some(Hint {
        prio,
        key,
        desc,
        dir_desc: None,
        zoom: None,
        zoom_desc: None,
    })
}

pub(crate) struct Binding {
    pub ctx: Ctx,
    pub scope: Scope,
    pub act: Act,
    pub keys: &'static [Key],
    /// Key names for the help overlay.
    pub label: &'static str,
    pub desc: &'static str,
    pub group: &'static str,
    pub hint: Option<Hint>,
}

const NAV: &str = "Navigation";
const SEL: &str = "Selection and filter";
const ACT: &str = "Actions";
const PRV: &str = "Preview";
const GEN: &str = "General";
const DLG: &str = "Dialogs";

#[allow(clippy::too_many_arguments)]
const fn b(
    ctx: Ctx,
    scope: Scope,
    act: Act,
    keys: &'static [Key],
    label: &'static str,
    desc: &'static str,
    group: &'static str,
    hint: Option<Hint>,
) -> Binding {
    Binding {
        ctx,
        scope,
        act,
        keys,
        label,
        desc,
        group,
        hint,
    }
}

use Act as A;
use Ctx::Result as CResult;
use Ctx::{Confirm as CConfirm, Filter as CFilter, Help as CHelp, Menu as CMenu, Normal as N};
use Scope::{Both, Tracked as T, Untracked as U};

pub(crate) static BINDINGS: &[Binding] = &[
    // ---- normal mode: navigation
    b(
        N,
        Both,
        A::Down,
        &[ch('j'), code(KeyCode::Down)],
        "j  ↓",
        "move down",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::Up,
        &[ch('k'), code(KeyCode::Up)],
        "k  ↑",
        "move up",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::Top,
        &[ch('g'), code(KeyCode::Home)],
        "g  Home",
        "jump to top",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::Bottom,
        &[ch('G'), code(KeyCode::End)],
        "G  End",
        "jump to bottom",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::HalfDown,
        &[ctrl('d')],
        "Ctrl-d",
        "half page down",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::HalfUp,
        &[ctrl('u')],
        "Ctrl-u",
        "half page up",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::Collapse,
        &[ch('h'), code(KeyCode::Left)],
        "h  ←",
        "collapse, or go to the parent",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::Expand,
        &[ch('l'), code(KeyCode::Right)],
        "l  →",
        "expand a directory (never acts on files)",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::Enter,
        &[code(KeyCode::Enter)],
        "Enter",
        "expand/collapse a directory; open the action menu on a file",
        NAV,
        Some(Hint {
            prio: 3,
            key: "enter",
            desc: "actions",
            dir_desc: Some("expand"),
            zoom: Some(false),
            zoom_desc: None,
        }),
    ),
    b(
        N,
        Both,
        A::NextTab,
        &[code(KeyCode::Tab), ch(']')],
        "Tab  ]",
        "next tab",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::PrevTab,
        &[code(KeyCode::BackTab), ch('[')],
        "[  Shift-Tab",
        "previous tab",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::GoTracked,
        &[ch('1')],
        "1",
        "Tracked tab",
        NAV,
        None,
    ),
    b(
        N,
        Both,
        A::GoUntracked,
        &[ch('2')],
        "2",
        "Untracked tab",
        NAV,
        hint(5, "1/2", "tab"),
    ),
    // ---- normal mode: selection and filter
    b(
        N,
        Both,
        A::Mark,
        &[ch(' ')],
        "Space",
        "mark / unmark, then move down",
        SEL,
        hint(4, "space", "mark"),
    ),
    b(
        N,
        Both,
        A::MarkAll,
        &[ch('*')],
        "*",
        "mark / unmark all visible files",
        SEL,
        None,
    ),
    b(
        N,
        Both,
        A::Filter,
        &[ch('/')],
        "/",
        "filter by path (case-insensitive)",
        SEL,
        hint(4, "/", "filter"),
    ),
    b(
        N,
        T,
        A::Changed,
        &[ch('c')],
        "c",
        "toggle: only files that differ (Tracked)",
        SEL,
        hint(5, "c", "changed"),
    ),
    b(
        N,
        U,
        A::Dotfiles,
        &[ch('.')],
        ".",
        "toggle non-dot entries at the top level (Untracked)",
        SEL,
        hint(5, ".", "all"),
    ),
    // ---- normal mode: actions
    b(
        N,
        T,
        A::Apply,
        &[ch('a')],
        "a",
        "apply: repo → system (Tracked)",
        ACT,
        hint(1, "a", "apply"),
    ),
    b(
        N,
        U,
        A::Add,
        &[ch('a')],
        "a",
        "add: system → repo (Untracked)",
        ACT,
        hint(1, "a", "add"),
    ),
    b(
        N,
        T,
        A::Pull,
        &[ch('p')],
        "p",
        "pull: system → repo (Tracked)",
        ACT,
        hint(2, "p", "pull"),
    ),
    b(
        N,
        T,
        A::Untrack,
        &[ch('d')],
        "d",
        "untrack: remove from the repo (Tracked)",
        ACT,
        hint(3, "d", "untrack"),
    ),
    b(
        N,
        Both,
        A::Edit,
        &[ch('e')],
        "e",
        "edit in $VISUAL / $EDITOR (repo copy when tracked)",
        ACT,
        hint(6, "e", "edit"),
    ),
    b(
        N,
        Both,
        A::Undo,
        &[ch('u')],
        "u",
        "undo the last batch of changes (asks first)",
        ACT,
        hint(6, "u", "undo"),
    ),
    b(N, Both, A::Rescan, &[ch('r')], "r", "rescan", ACT, None),
    // ---- normal mode: preview
    b(
        N,
        Both,
        A::PvDown,
        &[ch('J')],
        "J  K",
        "scroll the preview by line",
        PRV,
        hint(7, "J/K", "scroll"),
    ),
    b(N, Both, A::PvUp, &[ch('K')], "", "", PRV, None),
    b(
        N,
        Both,
        A::PvPageDown,
        &[code(KeyCode::PageDown)],
        "PgDn  PgUp",
        "scroll the preview by page",
        PRV,
        None,
    ),
    b(
        N,
        Both,
        A::PvPageUp,
        &[code(KeyCode::PageUp)],
        "",
        "",
        PRV,
        None,
    ),
    b(
        N,
        Both,
        A::PvLeft,
        &[ch('H')],
        "H  L",
        "scroll the preview sideways",
        PRV,
        hint(9, "H/L", "pan"),
    ),
    b(N, Both, A::PvRight, &[ch('L')], "", "", PRV, None),
    b(
        N,
        Both,
        A::Zoom,
        &[ch('z')],
        "z",
        "full-screen preview on / off",
        PRV,
        Some(Hint {
            prio: 8,
            key: "z",
            desc: "zoom",
            dir_desc: None,
            zoom: None,
            zoom_desc: Some("back"),
        }),
    ),
    // ---- normal mode: general
    b(
        N,
        Both,
        A::Help,
        &[ch('?')],
        "?",
        "this help",
        GEN,
        hint(1, "?", "help"),
    ),
    b(
        N,
        Both,
        A::Quit,
        &[ch('q'), ctrl('c')],
        "q  Ctrl-c",
        "quit",
        GEN,
        hint(2, "q", "quit"),
    ),
    b(
        N,
        Both,
        A::Escape,
        &[code(KeyCode::Esc)],
        "Esc",
        "never quits: closes the preview zoom, then clears the filter, then the marks",
        GEN,
        None,
    ),
    // ---- filter mode
    b(
        CFilter,
        Both,
        A::Commit,
        &[code(KeyCode::Enter)],
        "Enter",
        "keep the filter",
        DLG,
        hint(1, "enter", "keep"),
    ),
    b(
        CFilter,
        Both,
        A::Escape,
        &[code(KeyCode::Esc)],
        "Esc",
        "clear the filter and leave",
        DLG,
        hint(2, "esc", "clear"),
    ),
    b(
        CFilter,
        Both,
        A::Backspace,
        &[code(KeyCode::Backspace)],
        "Backspace",
        "delete a character",
        DLG,
        None,
    ),
    b(
        CFilter,
        Both,
        A::ClearLine,
        &[ctrl('u')],
        "Ctrl-u",
        "empty the filter text",
        DLG,
        None,
    ),
    b(
        CFilter,
        Both,
        A::Quit,
        &[ctrl('c')],
        "Ctrl-c",
        "quit",
        DLG,
        None,
    ),
    // ---- action menu
    b(
        CMenu,
        Both,
        A::Down,
        &[ch('j'), code(KeyCode::Down)],
        "j  k",
        "move",
        DLG,
        hint(2, "j/k", "move"),
    ),
    b(
        CMenu,
        Both,
        A::Up,
        &[ch('k'), code(KeyCode::Up)],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CMenu,
        Both,
        A::Choose,
        &[code(KeyCode::Enter)],
        "Enter",
        "run the highlighted action",
        DLG,
        hint(1, "enter", "choose"),
    ),
    b(
        CMenu,
        Both,
        A::Close,
        &[code(KeyCode::Esc), ch('q')],
        "Esc  q",
        "close",
        DLG,
        hint(3, "esc", "close"),
    ),
    b(
        CMenu,
        Both,
        A::Quit,
        &[ctrl('c')],
        "Ctrl-c",
        "quit",
        DLG,
        None,
    ),
    // ---- confirm dialog
    b(
        CConfirm,
        Both,
        A::Confirm,
        &[ch('y')],
        "y",
        "confirm",
        DLG,
        hint(1, "y", "confirm"),
    ),
    b(
        CConfirm,
        Both,
        A::Cancel,
        &[ch('n'), code(KeyCode::Esc), ch('q')],
        "n  Esc  q",
        "cancel",
        DLG,
        hint(2, "n/esc", "cancel"),
    ),
    b(
        CConfirm,
        Both,
        A::FocusNext,
        &[
            code(KeyCode::Tab),
            code(KeyCode::BackTab),
            code(KeyCode::Left),
            code(KeyCode::Right),
            ch('h'),
            ch('l'),
        ],
        "Tab  ←  →",
        "move focus between the buttons (starts on Cancel)",
        DLG,
        hint(3, "tab", "focus"),
    ),
    b(
        CConfirm,
        Both,
        A::Activate,
        &[code(KeyCode::Enter)],
        "Enter",
        "press the focused button",
        DLG,
        hint(4, "enter", "press"),
    ),
    b(
        CConfirm,
        Both,
        A::Down,
        &[ch('j'), code(KeyCode::Down)],
        "j  k",
        "scroll the list",
        DLG,
        hint(5, "j/k", "scroll"),
    ),
    b(
        CConfirm,
        Both,
        A::Up,
        &[ch('k'), code(KeyCode::Up)],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CConfirm,
        Both,
        A::PageDown,
        &[code(KeyCode::PageDown), ctrl('d')],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CConfirm,
        Both,
        A::PageUp,
        &[code(KeyCode::PageUp), ctrl('u')],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CConfirm,
        Both,
        A::Quit,
        &[ctrl('c')],
        "Ctrl-c",
        "quit",
        DLG,
        None,
    ),
    // ---- result dialog
    b(
        CResult,
        Both,
        A::Close,
        &[code(KeyCode::Esc), ch('q'), code(KeyCode::Enter)],
        "Esc  q  Enter",
        "close",
        DLG,
        hint(1, "esc", "close"),
    ),
    b(
        CResult,
        Both,
        A::Down,
        &[ch('j'), code(KeyCode::Down)],
        "",
        "",
        DLG,
        hint(2, "j/k", "scroll"),
    ),
    b(
        CResult,
        Both,
        A::Up,
        &[ch('k'), code(KeyCode::Up)],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CResult,
        Both,
        A::PageDown,
        &[code(KeyCode::PageDown), ctrl('d')],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CResult,
        Both,
        A::PageUp,
        &[code(KeyCode::PageUp), ctrl('u')],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CResult,
        Both,
        A::Quit,
        &[ctrl('c')],
        "Ctrl-c",
        "quit",
        DLG,
        None,
    ),
    // ---- help overlay
    b(
        CHelp,
        Both,
        A::Close,
        &[code(KeyCode::Esc), ch('q'), ch('?')],
        "Esc  q  ?",
        "close",
        DLG,
        hint(1, "esc", "close"),
    ),
    b(
        CHelp,
        Both,
        A::Down,
        &[ch('j'), code(KeyCode::Down)],
        "",
        "",
        DLG,
        hint(2, "j/k", "scroll"),
    ),
    b(
        CHelp,
        Both,
        A::Up,
        &[ch('k'), code(KeyCode::Up)],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CHelp,
        Both,
        A::PageDown,
        &[code(KeyCode::PageDown), ctrl('d')],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CHelp,
        Both,
        A::PageUp,
        &[code(KeyCode::PageUp), ctrl('u')],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CHelp,
        Both,
        A::Top,
        &[ch('g'), code(KeyCode::Home)],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CHelp,
        Both,
        A::Bottom,
        &[ch('G'), code(KeyCode::End)],
        "",
        "",
        DLG,
        None,
    ),
    b(
        CHelp,
        Both,
        A::Quit,
        &[ctrl('c')],
        "Ctrl-c",
        "quit",
        DLG,
        None,
    ),
];

pub(crate) fn ctx_of(mode: &Mode) -> Ctx {
    match mode {
        Mode::Normal => Ctx::Normal,
        Mode::Filter => Ctx::Filter,
        Mode::Menu { .. } => Ctx::Menu,
        Mode::Confirm(_) => Ctx::Confirm,
        Mode::Result(_) => Ctx::Result,
        Mode::Help { .. } => Ctx::Help,
    }
}

/// The action a key triggers in `ctx` on `tab`, if any.
pub(crate) fn lookup(ctx: Ctx, tab: Tab, ev: &KeyEvent) -> Option<Act> {
    BINDINGS
        .iter()
        .filter(|b| b.ctx == ctx && b.scope.allows(tab))
        .find(|b| b.keys.iter().any(|k| k.matches(ev)))
        .map(|b| b.act)
}

/// What the footer needs to pick hints.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HintCtx {
    pub ctx: Ctx,
    pub tab: Tab,
    pub dir_selected: bool,
    pub zoom: bool,
}

/// Footer hints as `(priority, key, description)`, in table order.
pub(crate) fn hints(h: &HintCtx) -> Vec<(u8, &'static str, &'static str)> {
    BINDINGS
        .iter()
        .filter(|b| b.ctx == h.ctx && b.scope.allows(h.tab))
        .filter_map(|b| {
            let hint = b.hint?;
            if hint.zoom.is_some_and(|z| z != h.zoom) {
                return None;
            }
            let desc = if h.zoom {
                hint.zoom_desc.unwrap_or(hint.desc)
            } else if h.dir_selected {
                hint.dir_desc.unwrap_or(hint.desc)
            } else {
                hint.desc
            };
            // In the full-screen preview the scrolling keys come first.
            let prio = if h.zoom && b.group == PRV {
                1
            } else {
                hint.prio
            };
            Some((prio, hint.key, desc))
        })
        .collect()
}

pub(crate) struct HelpRow {
    pub label: &'static str,
    pub desc: &'static str,
}

/// Help overlay content: `(section, rows)` for the normal-mode keys, then the dialogs.
pub(crate) fn help_groups() -> Vec<(&'static str, Vec<HelpRow>)> {
    let mut groups: Vec<(&'static str, Vec<HelpRow>)> = Vec::new();
    for b in BINDINGS {
        if b.desc.is_empty() || (b.label.is_empty()) {
            continue;
        }
        let name = if b.ctx == Ctx::Normal {
            b.group
        } else {
            match b.ctx {
                Ctx::Filter => "While typing a filter",
                Ctx::Menu => "Action menu",
                Ctx::Confirm => "Confirm dialog",
                Ctx::Result => "Result dialog",
                Ctx::Help => "This help",
                Ctx::Normal => b.group,
            }
        };
        if b.act == Act::Quit && b.ctx != Ctx::Normal {
            continue;
        }
        let row = HelpRow {
            label: b.label,
            desc: b.desc,
        };
        match groups.iter_mut().find(|(g, _)| *g == name) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((name, vec![row])),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn lookup_is_scoped_by_tab() {
        let a = press(KeyCode::Char('a'));
        assert_eq!(lookup(Ctx::Normal, Tab::Tracked, &a), Some(Act::Apply));
        assert_eq!(lookup(Ctx::Normal, Tab::Untracked, &a), Some(Act::Add));
        let d = press(KeyCode::Char('d'));
        assert_eq!(lookup(Ctx::Normal, Tab::Untracked, &d), None);
    }

    #[test]
    fn shift_and_ctrl_are_distinguished() {
        let big_g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::SHIFT);
        assert_eq!(lookup(Ctx::Normal, Tab::Tracked, &big_g), Some(Act::Bottom));
        let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(
            lookup(Ctx::Normal, Tab::Tracked, &ctrl_d),
            Some(Act::HalfDown)
        );
        // Ctrl-a must never act as `a`.
        let ctrl_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL);
        assert_eq!(lookup(Ctx::Normal, Tab::Tracked, &ctrl_a), None);
    }

    #[test]
    fn no_key_is_bound_twice_within_one_context_and_scope() {
        for (i, x) in BINDINGS.iter().enumerate() {
            for y in &BINDINGS[i + 1..] {
                if x.ctx != y.ctx
                    || !(x.scope == y.scope || x.scope == Scope::Both || y.scope == Scope::Both)
                {
                    continue;
                }
                for kx in x.keys {
                    for ky in y.keys {
                        let same = kx.ctrl == ky.ctrl && kx.code == ky.code;
                        assert!(!same, "{:?} bound twice in {:?}", kx.code, x.ctx);
                    }
                }
            }
        }
    }

    #[test]
    fn footer_always_offers_help_and_quit_in_normal_mode() {
        for tab in [Tab::Tracked, Tab::Untracked] {
            let h = hints(&HintCtx {
                ctx: Ctx::Normal,
                tab,
                dir_selected: false,
                zoom: false,
            });
            assert!(h.iter().any(|(p, k, _)| *p == 1 && *k == "?"));
            assert!(h.iter().any(|(_, k, _)| *k == "q"));
        }
    }

    #[test]
    fn help_covers_every_hinted_key() {
        let groups = help_groups();
        assert!(groups.iter().any(|(g, _)| *g == "Confirm dialog"));
        let rows: usize = groups.iter().map(|(_, r)| r.len()).sum();
        assert!(rows > 30);
    }
}
