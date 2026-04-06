use std::io;
use std::path::PathBuf;

use anyhow::{bail, Result};
use crossterm::{
    event::{self, Event},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};

use doti::app::App;
use doti::config::Config;
use doti::scan;
use doti::secrets;
use doti::ui;

/// Walk up from cwd to find the nearest `.git` directory.
fn find_repo_root() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if dir.join(".git").exists() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Resolve the repo root: config file > cwd git repo > error.
fn resolve_repo() -> Result<PathBuf> {
    if let Some(cfg) = Config::load()? {
        return Ok(cfg.repo_path);
    }
    if let Some(root) = find_repo_root() {
        return Ok(root);
    }
    bail!(
        "No config found.\n\
         Run 'doti init' to set up the config."
    );
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    if args.len() > 1 {
        match args[1].as_str() {
            "init" => return cmd_init(),
            "scan" => return secrets::scan_repo(),
            "help" | "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            other => bail!("Unknown command: {other}\nRun 'doti help' for usage"),
        }
    }

    let repo_root = resolve_repo()?;

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    let result = run(&mut terminal, &mut App::new(repo_root)?);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    result
}

fn run(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
    loop {
        terminal.draw(|f| ui::render(f, app))?;
        if let Event::Key(key) = event::read()? {
            if app.handle_key(key) {
                return Ok(());
            }
        }
    }
}

fn cmd_init() -> Result<()> {
    let default = find_repo_root()
        .or_else(|| Config::load().ok().flatten().map(|c| c.repo_path));
    let prompt = match &default {
        Some(p) => format!("Path to your configs directory [{}]: ", p.display()),
        None => "Path to your configs directory: ".into(),
    };

    eprint!("{prompt}");
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let input = input.trim();

    let root = if input.is_empty() {
        match default {
            Some(p) => p,
            None => bail!("No path provided."),
        }
    } else {
        if let Some(rest) = input.strip_prefix("~/") {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest)
        } else {
            PathBuf::from(input)
        }
    };

    if !root.is_dir() {
        bail!("Directory does not exist: {}", root.display());
    }

    let home_dir = root.join(scan::HOME_DIR_NAME);
    if !home_dir.exists() {
        std::fs::create_dir_all(&home_dir)?;
        println!("Created {}/", scan::HOME_DIR_NAME);
    }

    Config::save(&root)?;
    println!("Config saved to {}", Config::path().display());
    println!("Configs path: {}", root.display());
    println!("\nYou can now run 'doti' from anywhere.");
    Ok(())
}

fn print_help() {
    println!("doti \u{2014} TUI dotfiles manager\n");
    println!("Usage:");
    println!("  doti           Launch interactive TUI");
    println!("  doti init      Set up config (asks for your configs directory)");
    println!("  doti scan      Scan repo files for leaked secrets");
    println!("  doti help      Show this help\n");
    println!("Config: {}", Config::path().display());
}
