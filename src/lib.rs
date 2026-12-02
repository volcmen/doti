//! doti: a TUI and CLI for copy-based dotfiles.
//!
//! The binary is the product; this library exists so the core can be tested in
//! isolation. Its modules are public for the binary and the integration tests,
//! not as a stable API.
//!
//! - [`env`](mod@env): resolves home, repo and state directories.
//! - [`model`]: tracked-file snapshots, statuses and last-synced state.
//! - [`fsops`]: plan, confirm and execute file operations, with backups and undo.
//! - [`secrets`]: the secret scanner.
//! - [`text`]: diffs and terminal-safe text.

// Command-line front end; public only so the binary can call it.
#[doc(hidden)]
pub mod cli;
pub mod config;
pub mod env;
pub mod fsops;
pub mod model;
pub mod secrets;
pub mod text;
mod tui;

mod util;

/// Start the interactive terminal UI (the only public entry of the `tui` module).
pub use tui::run as run_tui;

#[cfg(test)]
pub(crate) mod testsupport;
