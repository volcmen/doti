use std::io::{self, IsTerminal};
use std::process::ExitCode;

use anyhow::Result;
use clap::Parser;

use doti::cli::{self, Cli, EXIT_OK, EXIT_USAGE};

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    let result = match cli.command {
        Some(_) => run_command(cli),
        None => run_tui(cli),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) if cli::is_broken_pipe(&e) => ExitCode::from(EXIT_OK),
        Err(e) => {
            eprintln!("error: {}", cli::clean(format!("{e:#}")));
            ExitCode::from(cli::exit_code_for(&e))
        }
    }
}

fn run_command(mut cli: Cli) -> Result<u8> {
    match cli.command.take() {
        Some(command) => cli::run(cli, command),
        None => Ok(EXIT_OK),
    }
}

/// Bare `doti`: the interactive terminal UI.
fn run_tui(cli: Cli) -> Result<u8> {
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        eprintln!(
            "error: doti needs an interactive terminal to open the TUI; use `doti status` for scriptable output (see `doti --help`)"
        );
        return Ok(EXIT_USAGE);
    }
    let env = cli::resolve_env(cli.repo)?;
    let config = env.load_config()?;
    doti::run_tui(env, config)?;
    Ok(EXIT_OK)
}
