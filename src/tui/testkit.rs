//! Test harness: real temp-dir worlds driven through the very same worker
//! code the UI uses, with effects pumped synchronously.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;

use super::state::{Paths, State};
use super::theme::Theme;
use super::update::{self, Effect, Msg};
use super::view;
use super::worker::Core;
use crate::config::Config;
use crate::fsops::IgnoreSet;
use crate::model::RelPath;
use crate::testsupport::Fixture;

pub(crate) fn rp(s: &str) -> RelPath {
    RelPath::new(s).expect("valid rel path")
}

pub(crate) fn paths_for(fx: &Fixture) -> Paths {
    let env = fx.env();
    Paths {
        home: env.home.clone(),
        repo_home: env.repo_home.clone(),
        repo_label: "~/dotfiles".into(),
        backups_label: "~/.local/state/doti/backups".into(),
    }
}

pub(crate) fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(crate) fn key_of(c: char) -> KeyEvent {
    let mods = if c.is_ascii_uppercase() {
        KeyModifiers::SHIFT
    } else {
        KeyModifiers::NONE
    };
    KeyEvent::new(KeyCode::Char(c), mods)
}

pub(crate) struct Harness {
    pub fx: Fixture,
    pub core: Core,
    pub state: State,
    pub editors: Vec<PathBuf>,
    pub quit: bool,
    /// Every effect `update` produced, in order (before the worker ran it).
    pub log: Vec<String>,
}

pub(crate) fn effect_name(e: &Effect) -> String {
    match e {
        Effect::Scan => "Scan".into(),
        Effect::ListDir { dir, .. } => format!(
            "ListDir({})",
            dir.as_ref().map_or("~".to_string(), |d| d.display())
        ),
        Effect::Preview { key, .. } => format!("Preview({})", key.rel.display()),
        Effect::BuildPlan { kind, .. } => format!("BuildPlan({})", kind.label()),
        Effect::Execute(_) => "Execute".into(),
        Effect::PlanUndo => "PlanUndo".into(),
        Effect::Undo(_) => "Undo".into(),
        Effect::OpenEditor(_) => "OpenEditor".into(),
        Effect::Quit => "Quit".into(),
    }
}

impl Harness {
    pub fn new(fx: Fixture) -> Harness {
        let env = fx.env();
        let cancel = Arc::new(AtomicBool::new(false));
        let core = Core::new(
            env,
            Config::default(),
            IgnoreSet::new(&[]).expect("ignore"),
            cancel.clone(),
        );
        let mut state = State::new(paths_for(&fx), cancel);
        state.term = (120, 30);
        let mut h = Harness {
            fx,
            core,
            state,
            editors: Vec::new(),
            quit: false,
            log: Vec::new(),
        };
        let start = update::start(&mut h.state);
        h.pump(start);
        h
    }

    /// Run effects through the worker and feed the answers back, until quiet.
    pub fn pump(&mut self, effects: Vec<Effect>) {
        let mut queue: std::collections::VecDeque<Effect> = effects.into();
        while let Some(e) = queue.pop_front() {
            self.log.push(effect_name(&e));
            match e {
                Effect::Quit => self.quit = true,
                Effect::OpenEditor(p) => self.editors.push(p),
                other => {
                    if let Some(m) = self.core.handle(other) {
                        queue.extend(update::update(&mut self.state, m));
                    }
                }
            }
        }
    }

    pub fn msg(&mut self, m: Msg) {
        let fx = update::update(&mut self.state, m);
        self.pump(fx);
    }

    pub fn key(&mut self, c: char) {
        self.msg(Msg::Key(key_of(c)));
    }

    pub fn keys(&mut self, s: &str) {
        for c in s.chars() {
            self.key(c);
        }
    }

    pub fn code(&mut self, code: KeyCode) {
        self.msg(Msg::Key(press(code)));
    }

    pub fn ctrl(&mut self, c: char) {
        self.msg(Msg::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::CONTROL,
        )));
    }

    /// `update` only: returns the effects without running them.
    pub fn raw(&mut self, m: Msg) -> Vec<Effect> {
        update::update(&mut self.state, m)
    }

    pub fn raw_key(&mut self, c: char) -> Vec<Effect> {
        self.raw(Msg::Key(key_of(c)))
    }

    pub fn rescan(&mut self) {
        self.key('r');
    }

    pub fn write_system(&self, rel: &str, content: &str) {
        let p = self.fx.env().home.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(p, content).expect("write");
    }

    pub fn write_repo(&self, rel: &str, content: &str) {
        let p = self.fx.env().repo_home.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(p, content).expect("write");
    }

    pub fn read_system(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.fx.env().home.join(rel)).ok()
    }

    pub fn read_repo(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.fx.env().repo_home.join(rel)).ok()
    }

    pub fn selected(&self) -> String {
        self.state
            .view()
            .selected
            .as_ref()
            .map_or(String::new(), |r| r.display())
    }

    pub fn select(&mut self, rel: &str) {
        let fx = update::select_for_test(&mut self.state, &rp(rel));
        self.pump(fx);
        assert_eq!(self.selected(), rel, "{rel} is not visible");
    }

    pub fn visible(&self) -> Vec<String> {
        self.state
            .view()
            .rows
            .iter()
            .map(|r| r.rel.display())
            .collect()
    }

    pub fn render(&self, w: u16, h: u16, theme: Theme) -> Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).expect("terminal");
        term.draw(|f| view::render(f, &self.state, &theme))
            .expect("draw");
        term.backend().buffer().clone()
    }

    pub fn screen(&self, w: u16, h: u16) -> String {
        buffer_text(&self.render(w, h, Theme::new(true, false)))
    }
}

pub(crate) fn buffer_text(buf: &Buffer) -> String {
    let area = buf.area;
    (0..area.height)
        .map(|y| {
            let mut line = String::new();
            let mut x = 0;
            while x < area.width {
                let sym = buf[(x, y)].symbol();
                line.push_str(sym);
                x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            }
            line.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Text of the buffer followed by a compact list of styled runs, so that a
/// snapshot also records the selection highlight and colours.
pub(crate) fn buffer_dump(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = buffer_text(buf);
    out.push_str("\n-- styles --\n");
    for y in 0..area.height {
        let mut runs: Vec<String> = Vec::new();
        let mut x = 0;
        while x < area.width {
            let c = &buf[(x, y)];
            let key = style_key(c);
            if key.is_empty() {
                x += 1;
                continue;
            }
            let mut e = x;
            while e + 1 < area.width && style_key(&buf[(e + 1, y)]) == key {
                e += 1;
            }
            runs.push(format!("{x}-{e} {key}"));
            x = e + 1;
        }
        if !runs.is_empty() {
            out.push_str(&format!("{y:>2}: {}\n", runs.join(" | ")));
        }
    }
    out
}

fn style_key(c: &ratatui::buffer::Cell) -> String {
    let mut parts: Vec<String> = Vec::new();
    if c.fg != ratatui::style::Color::Reset {
        parts.push(format!("{:?}", c.fg).to_lowercase());
    }
    for (m, n) in [
        (Modifier::REVERSED, "rev"),
        (Modifier::BOLD, "bold"),
        (Modifier::DIM, "dim"),
    ] {
        if c.modifier.contains(m) {
            parts.push(n.to_string());
        }
    }
    parts.join("+")
}
