//! The terminal UI: an Elm-style loop (`update` is pure), one worker thread
//! for all filesystem work, and views that only read the state.

mod keys;
mod state;
mod theme;
mod update;
mod view;
mod worker;

#[cfg(test)]
mod snapshot_tests;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod update_tests;

use std::io;
use std::panic;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossterm::cursor::Show;
use crossterm::event::{self, DisableFocusChange, EnableFocusChange, Event};
use crossterm::execute;
use ratatui::DefaultTerminal;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use crate::config::{Config, collapse_tilde};
use crate::env::{Env, process_vars};
use crate::fsops::IgnoreSet;
use state::{Paths, State};
use theme::Theme;
use update::{Effect, Msg};
use worker::Core;

/// Run the interactive UI until the user quits.
///
/// Everything fallible (config, ignore patterns, the worker thread) is set up
/// before the terminal is touched, so a failure never leaves it in raw mode.
pub fn run(env: Env, config: Config) -> Result<()> {
    let ignore =
        IgnoreSet::new(&config.untracked.ignore).context("invalid untracked.ignore pattern")?;
    let theme = Theme::from_vars(&process_vars);
    let label = |p: &Path| collapse_tilde(p, &env.home).unwrap_or_else(|_| p.display().to_string());
    let paths = Paths {
        home: env.home.clone(),
        repo_home: env.repo_home.clone(),
        repo_label: label(&env.repo),
        backups_label: label(&env.backups_dir()),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let core = Core::new(env, config, ignore, cancel.clone());
    let (effects, messages) = worker::spawn(core).context("cannot start the background worker")?;
    let mut state = State::new(paths, cancel);

    // SIGTERM/SIGHUP/SIGINT only set a flag; the loop turns it into a quit so
    // the terminal is always restored. Registered before the terminal is touched.
    let terminate = Arc::new(AtomicBool::new(false));
    for sig in [SIGTERM, SIGHUP, SIGINT] {
        signal_hook::flag::register(sig, terminate.clone())
            .context("cannot install the signal handlers")?;
    }

    let mut terminal = enter_terminal().context("cannot initialise the terminal")?;
    let result = event_loop(
        &mut terminal,
        &mut state,
        &theme,
        &effects,
        &messages,
        &terminate,
    );
    leave_terminal();
    result
}

fn enter_terminal() -> io::Result<DefaultTerminal> {
    static HOOK: Once = Once::new();
    let terminal = ratatui::try_init()?;
    if let Err(e) = execute!(io::stdout(), EnableFocusChange) {
        ratatui::restore();
        return Err(e);
    }
    HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let _ = execute!(io::stdout(), DisableFocusChange);
            previous(info);
        }));
    });
    Ok(terminal)
}

fn leave_terminal() {
    let _ = execute!(io::stdout(), DisableFocusChange, Show);
    ratatui::restore();
}

fn editor_command() -> String {
    ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "vi".to_string())
}

/// Suspend the UI, run the editor and wait for it. Returns an error message
/// when it could not run or failed.
fn run_editor(terminal: &mut DefaultTerminal, path: &Path) -> io::Result<Option<String>> {
    leave_terminal();
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{} \"$1\"", editor_command()))
        .arg("doti")
        .arg(path)
        .status();
    // A fresh terminal starts with empty buffers on a blank alternate screen,
    // so the next draw repaints everything (no cursor query needed).
    *terminal = enter_terminal()?;
    Ok(match status {
        Ok(s) if s.success() => None,
        Ok(s) => Some(format!("editor exited with {s}")),
        Err(e) => Some(format!("cannot run the editor: {e}")),
    })
}

fn ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Feed `msg` through `update` and carry out its effects; `Ok(true)` means quit.
fn step(
    terminal: &mut DefaultTerminal,
    state: &mut State,
    effects: &Sender<Effect>,
    msg: Msg,
) -> Result<bool> {
    let mut queue = vec![msg];
    while let Some(m) = queue.pop() {
        for effect in update::update(state, m) {
            match effect {
                Effect::Quit => return Ok(true),
                Effect::OpenEditor(path) => {
                    let err = run_editor(terminal, &path)?;
                    let size = terminal.size()?;
                    state.term = (size.width, size.height);
                    queue.push(Msg::EditorClosed(err));
                }
                other => {
                    if effects.send(other).is_err() {
                        bail!("the background worker stopped unexpectedly");
                    }
                }
            }
        }
    }
    Ok(false)
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    state: &mut State,
    theme: &Theme,
    effects: &Sender<Effect>,
    messages: &Receiver<Msg>,
    terminate: &AtomicBool,
) -> Result<()> {
    let mut terminating = false;
    let start = Instant::now();
    let size = terminal.size()?;
    state.term = (size.width, size.height);
    for effect in update::start(state) {
        if effects.send(effect).is_err() {
            bail!("the background worker stopped unexpectedly");
        }
    }
    loop {
        // 0. a termination signal acts like the quit key, once
        if !terminating && terminate.load(Ordering::Relaxed) {
            terminating = true;
            if step(terminal, state, effects, Msg::Terminate)? {
                return Ok(());
            }
        }
        // 1. everything the worker has finished
        loop {
            match messages.try_recv() {
                Ok(m) => {
                    // the clock must be current when the result is processed
                    step(terminal, state, effects, Msg::Tick(ms(start)))?;
                    if step(terminal, state, effects, m)? {
                        return Ok(());
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    bail!("the background worker stopped unexpectedly")
                }
            }
        }
        // 2. draw only when something changed
        if state.dirty {
            state.dirty = false;
            terminal.draw(|f| view::render(f, state, theme))?;
        }
        // 3. wait for input; poll fast only while something is animating
        let animating = state.busy.is_some()
            || state.scanning
            || state.quitting
            || state
                .notice
                .as_ref()
                .is_some_and(|n| n.expires_at.is_some());
        let timeout = Duration::from_millis(if animating { 50 } else { 250 });
        let msg = if event::poll(timeout)? {
            match event::read()? {
                Event::Key(k) => Some(Msg::Key(k)),
                Event::Resize(w, h) => Some(Msg::Resize(w, h)),
                Event::FocusGained => Some(Msg::FocusGained),
                _ => None,
            }
        } else {
            None
        };
        // Always keep the clock current (the action lock depends on it); it
        // only causes a redraw while something animates.
        let _ = step(terminal, state, effects, Msg::Tick(ms(start)))?;
        if let Some(m) = msg
            && step(terminal, state, effects, m)?
        {
            return Ok(());
        }
    }
}
