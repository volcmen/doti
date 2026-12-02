//! Command-line interface: clap definitions and the non-interactive commands.
//!
//! Every command takes a [`Ctx`] (resolved [`Env`], current directory, output
//! writers, an input reader and the "is a terminal" / colour switches), so the
//! behaviour can be tested without spawning a process.
//!
//! Exit codes: 0 success; 1 drift found (`status --exit-code`), secrets found,
//! a prompt answered "no", or an operation failed; 2 usage / configuration error.

use std::ffi::OsString;
use std::fmt;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use clap::{Args, CommandFactory, Parser, Subcommand};
use clap_complete::Shell;

use crate::config::{Config, collapse_tilde};
use crate::env::{Dirs, Env, prepare_repo_dir, process_vars};
use crate::fsops::{
    self, OpKind, Outcome, Plan, PlannedOp, Report, Side, UndoKind, Warning, plan_add, plan_apply,
    plan_pull, plan_untrack,
};
use crate::model::{Drift, RelPath, RelPathError, Snapshot, Status, SyncState, scan_tracked};
use crate::secrets::{AllowList, scan_repo};
use crate::text::{self, DiffKind};

pub const EXIT_OK: u8 = 0;
pub const EXIT_FAILED: u8 = 1;
pub const EXIT_USAGE: u8 = 2;

// ---- clap definitions --------------------------------------------------------

/// Copy-based dotfiles manager.
///
/// Files under `<repo>/home/` mirror `$HOME`. They are copied (never linked)
/// between the repo and the system, with backups and `doti undo`.
/// Run without a command to open the interactive TUI.
#[derive(Parser, Debug)]
#[command(name = "doti", version, about, long_about)]
pub struct Cli {
    /// Dotfiles repository (overrides DOTI_REPO, the config file and auto-detection)
    #[arg(long, global = true, value_name = "PATH")]
    pub repo: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Write the config file that points doti at your dotfiles repository
    Init(InitArgs),
    /// Show which tracked files differ between the repo and the system
    Status(StatusArgs),
    /// Show what `apply` would change, as a unified diff (--- system / +++ repo)
    Diff(DiffArgs),
    /// Copy repo files to the system (repo -> system)
    Apply(ApplyArgs),
    /// Copy system files into the repo (system -> repo)
    Pull(PullArgs),
    /// Start tracking system files or directories (copies them into the repo)
    Add(AddArgs),
    /// Stop tracking: remove files from the repo (system files are untouched)
    Untrack(UntrackArgs),
    /// Restore the most recent backup batch
    Undo(UndoArgs),
    /// Scan the repo for secrets (findings are masked)
    Scan,
    /// Print shell completions
    Completions(CompletionsArgs),
}

#[derive(Args, Debug)]
pub struct InitArgs {
    /// Repository directory (prompted for when omitted and stdin is a terminal)
    pub path: Option<String>,
    /// Overwrite an existing config without asking
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Args, Debug)]
pub struct StatusArgs {
    /// Also list synced files
    #[arg(short, long)]
    pub all: bool,
    /// Exit with status 1 when any tracked file is not synced
    #[arg(long)]
    pub exit_code: bool,
}

#[derive(Args, Debug)]
pub struct DiffArgs {
    /// Files or directories (default: every tracked file that differs)
    pub paths: Vec<OsString>,
}

#[derive(Args, Debug)]
pub struct ApplyArgs {
    /// Files or directories (default: every eligible tracked file)
    pub paths: Vec<OsString>,
    /// Print the plan and exit without changing anything
    #[arg(short = 'n', long)]
    pub dry_run: bool,
    /// Do not ask for confirmation; skips files whose system copy has local edits unless --force
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// With --yes: also overwrite files that carry unsynced edits on the target side
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug)]
pub struct PullArgs {
    /// Files or directories (default: every eligible tracked file)
    pub paths: Vec<OsString>,
    /// Print the plan and exit without changing anything
    #[arg(short = 'n', long)]
    pub dry_run: bool,
    /// Do not ask for confirmation; skips files whose repo copy has unsynced edits unless --force
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// With --yes: also overwrite files that carry unsynced edits on the target side
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Debug)]
pub struct AddArgs {
    /// Files or directories to start tracking
    #[arg(required = true)]
    pub paths: Vec<OsString>,
    /// Print the plan and exit without changing anything
    #[arg(short = 'n', long)]
    pub dry_run: bool,
    /// Do not ask for confirmation
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Args, Debug)]
pub struct UntrackArgs {
    /// Tracked files or directories to remove from the repo
    #[arg(required = true)]
    pub paths: Vec<OsString>,
    /// Print the plan and exit without changing anything
    #[arg(short = 'n', long)]
    pub dry_run: bool,
    /// Do not ask for confirmation
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Args, Debug)]
pub struct UndoArgs {
    /// Print what would be restored and exit
    #[arg(short = 'n', long)]
    pub dry_run: bool,
    /// Do not ask for confirmation
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Args, Debug)]
pub struct CompletionsArgs {
    /// Target shell
    pub shell: Shell,
}

// ---- errors ------------------------------------------------------------------

/// A usage or configuration problem; the process exits with code 2.
#[derive(Debug)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// The one way anything that may contain file names, symlink targets or
/// OS error text reaches the terminal: control characters (escape sequences
/// included) become visible symbols and tabs expand to spaces.
pub fn clean(s: impl AsRef<str>) -> String {
    text::sanitize_line(s.as_ref(), 8)
}

fn usage(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(UsageError(msg.into()))
}

/// Mark any error as a usage / configuration error (exit 2), keeping its chain.
fn as_usage<T>(r: Result<T>) -> Result<T> {
    r.map_err(|e| usage(format!("{e:#}")))
}

/// Exit code for an error that escaped a command.
pub fn exit_code_for(err: &anyhow::Error) -> u8 {
    if err.chain().any(|c| c.is::<UsageError>()) {
        EXIT_USAGE
    } else {
        EXIT_FAILED
    }
}

/// True when the error is a closed pipe (`doti status | head`).
pub fn is_broken_pipe(err: &anyhow::Error) -> bool {
    err.chain().any(|c| {
        c.downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    })
}

// ---- context -----------------------------------------------------------------

/// Everything a command needs; tests build one around in-memory buffers.
pub struct Ctx<'a> {
    pub env: &'a Env,
    pub cwd: &'a Path,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub input: &'a mut dyn BufRead,
    /// stdin is a terminal, so prompts may be asked.
    pub interactive: bool,
    /// Colour stdout (a terminal and `NO_COLOR` unset).
    pub color: bool,
}

#[derive(Clone, Copy)]
enum Paint {
    Red,
    Green,
    Yellow,
    Cyan,
    Dim,
    Bold,
}

impl Ctx<'_> {
    fn paint(&self, style: Paint, text: &str) -> String {
        if !self.color {
            return text.to_string();
        }
        let code = match style {
            Paint::Red => "31",
            Paint::Green => "32",
            Paint::Yellow => "33",
            Paint::Cyan => "36",
            Paint::Dim => "2",
            Paint::Bold => "1",
        };
        format!("\x1b[{code}m{text}\x1b[0m")
    }

    /// `~/rel` for a path below the home directory.
    fn show_rel(&self, rel: &RelPath) -> String {
        format!("~/{}", clean(rel.display()))
    }

    /// Absolute path, home-relative with `~/` when below `$HOME`.
    fn show_path(&self, path: &Path) -> String {
        let shown = match path.strip_prefix(&self.env.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Ok(rest) => format!("~/{}", rest.to_string_lossy()),
            Err(_) => path.to_string_lossy().into_owned(),
        };
        clean(shown)
    }

    fn show_side(&self, side: Side, rel: &RelPath) -> String {
        match side {
            Side::System => self.show_rel(rel),
            Side::Repo => self.show_path(&self.env.repo_home.join(rel)),
        }
    }

    fn show_op(&self, op: &PlannedOp) -> String {
        match op.kind {
            OpKind::Untrack => self.show_side(Side::Repo, &op.rel),
            _ => self.show_rel(&op.rel),
        }
    }

    /// Ask `question [y/N]` on stderr; EOF or anything but y/yes is "no".
    fn confirm(&mut self, question: &str) -> Result<bool> {
        write!(self.err, "{question} [y/N] ")?;
        self.err.flush()?;
        let mut line = String::new();
        let n = self.input.read_line(&mut line)?;
        let answer = line.trim().to_ascii_lowercase();
        Ok(n > 0 && (answer == "y" || answer == "yes"))
    }

    fn resolve_targets(&self, paths: &[OsString]) -> Result<Vec<RelPath>> {
        paths
            .iter()
            .map(|p| {
                RelPath::from_user(self.env, self.cwd, p).map_err(|e| match e {
                    RelPathError::Outside(_) => usage(e.to_string()),
                    _ => usage(format!("{}: {e}", p.to_string_lossy())),
                })
            })
            .collect()
    }

    /// Scan tracked files; persist refreshed sync records; report scan problems.
    fn snapshot(&mut self) -> Result<(Snapshot, SyncState)> {
        let mut sync = SyncState::load(self.env);
        let snap = scan_tracked(self.env, &mut sync);
        if sync.is_dirty()
            && let Err(e) = sync.save(self.env)
        {
            writeln!(
                self.err,
                "warning: cannot save sync state: {}",
                clean(e.to_string())
            )?;
        }
        for (path, e) in &snap.scan_errors {
            writeln!(self.err, "warning: {}: {}", self.show_path(path), clean(e))?;
        }
        Ok((snap, sync))
    }

    fn config(&self) -> Result<Config> {
        as_usage(self.env.load_config())
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    format!("{v:.1} {}", UNITS[unit])
}

// ---- entry point -------------------------------------------------------------

/// Resolve the environment from the process (flag, `DOTI_REPO`, config, cwd).
pub fn resolve_env(repo: Option<PathBuf>) -> Result<Env> {
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;
    as_usage(Env::resolve(repo, &process_vars, &cwd))
}

pub fn color_enabled() -> bool {
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// Run a subcommand against the real process (stdout, stderr, stdin).
pub fn run(cli: Cli, command: Command) -> Result<u8> {
    let stdout = io::stdout();
    let stderr = io::stderr();
    let stdin = io::stdin();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut err = stderr.lock();
    let mut input = stdin.lock();
    let interactive = io::stdin().is_terminal();
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;

    let result = match command {
        Command::Completions(args) => completions(&mut out, args.shell),
        Command::Init(args) => init(
            &Dirs::from_vars(&process_vars).map_err(|e| usage(format!("{e:#}")))?,
            &cwd,
            &args,
            &mut out,
            &mut err,
            &mut input,
            interactive,
        ),
        other => {
            let env = resolve_env(cli.repo)?;
            let mut ctx = Ctx {
                env: &env,
                cwd: &cwd,
                out: &mut out,
                err: &mut err,
                input: &mut input,
                interactive,
                color: color_enabled(),
            };
            dispatch(&mut ctx, other)
        }
    };
    out.flush()?;
    result
}

/// Run one subcommand that needs an [`Env`].
pub fn dispatch(ctx: &mut Ctx<'_>, command: Command) -> Result<u8> {
    match command {
        Command::Status(a) => status(ctx, &a),
        Command::Diff(a) => diff(ctx, &a),
        Command::Apply(a) => apply(ctx, &a),
        Command::Pull(a) => pull(ctx, &a),
        Command::Add(a) => add(ctx, &a),
        Command::Untrack(a) => untrack(ctx, &a),
        Command::Undo(a) => undo(ctx, &a),
        Command::Scan => scan(ctx),
        Command::Init(_) | Command::Completions(_) => {
            Err(anyhow!("command does not take a repository"))
        }
    }
}

// ---- completions -------------------------------------------------------------

pub fn completions(out: &mut dyn Write, shell: Shell) -> Result<u8> {
    let mut cmd = Cli::command();
    clap_complete::generate(shell, &mut cmd, "doti", out);
    Ok(EXIT_OK)
}

// ---- init --------------------------------------------------------------------

pub fn init(
    dirs: &Dirs,
    cwd: &Path,
    args: &InitArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
    input: &mut dyn BufRead,
    interactive: bool,
) -> Result<u8> {
    let existing = match Config::load(&dirs.config_path, &dirs.home) {
        Ok(c) => Some(c),
        Err(e) if args.yes => {
            writeln!(
                err,
                "warning: ignoring unreadable config: {}",
                clean(format!("{e:#}"))
            )?;
            None
        }
        Err(e) => return Err(usage(format!("{e:#}"))),
    };
    let had_file = dirs.config_path.exists();

    let path = match &args.path {
        Some(p) => p.clone(),
        None if interactive => {
            let default = existing
                .as_ref()
                .and_then(|c| c.repo_path.clone())
                .or_else(|| Env::resolve(None, &process_vars, cwd).ok().map(|e| e.repo));
            match &default {
                Some(d) => write!(
                    err,
                    "Path to your dotfiles repository [{}]: ",
                    clean(d.display().to_string())
                )?,
                None => write!(err, "Path to your dotfiles repository: ")?,
            }
            err.flush()?;
            let mut line = String::new();
            input.read_line(&mut line)?;
            let line = line.trim();
            if !line.is_empty() {
                line.to_string()
            } else if let Some(d) = default {
                d.to_string_lossy().into_owned()
            } else {
                return Err(usage("no repository path given"));
            }
        }
        None => {
            return Err(usage(
                "no repository path given; run `doti init <PATH>` (stdin is not a terminal)",
            ));
        }
    };
    let repo = as_usage(prepare_repo_dir(dirs, cwd, &path))?;

    if had_file && !args.yes {
        if !interactive {
            return Err(usage(format!(
                "{} already exists; pass --yes to overwrite it",
                collapse_tilde(&dirs.config_path, &dirs.home)
                    .unwrap_or_else(|_| dirs.config_path.display().to_string())
            )));
        }
        write!(
            err,
            "Config {} already exists. Overwrite?",
            clean(dirs.config_path.display().to_string())
        )?;
        write!(err, " [y/N] ")?;
        err.flush()?;
        let mut line = String::new();
        let n = input.read_line(&mut line)?;
        let a = line.trim().to_ascii_lowercase();
        if !(n > 0 && (a == "y" || a == "yes")) {
            writeln!(out, "Aborted; config unchanged.")?;
            return Ok(EXIT_FAILED);
        }
    }

    let mut config = existing.unwrap_or_default();
    config.repo_path = Some(repo.clone());
    config.save(&dirs.config_path, &dirs.home)?;
    let show =
        |p: &Path| clean(collapse_tilde(p, &dirs.home).unwrap_or_else(|_| p.display().to_string()));
    writeln!(out, "Config saved to {}", show(&dirs.config_path))?;
    writeln!(out, "Repository:     {}", show(&repo))?;
    writeln!(
        out,
        "Next: `doti add ~/.bashrc` to start tracking files, `doti status` to review."
    )?;
    Ok(EXIT_OK)
}

// ---- status ------------------------------------------------------------------

pub fn status(ctx: &mut Ctx<'_>, args: &StatusArgs) -> Result<u8> {
    let (snap, _) = ctx.snapshot()?;
    let counts = snap.counts();
    let rows: Vec<(&RelPath, char, String, Paint)> = snap
        .iter()
        .filter_map(|e| {
            let row = match &e.status {
                Status::Synced => ('=', String::new(), Paint::Dim),
                Status::Differs(d) => (
                    'M',
                    match d {
                        Drift::SystemChanged => "[system]",
                        Drift::RepoChanged => "[repo]",
                        Drift::Both => "[both]",
                        Drift::Unknown => "[?]",
                    }
                    .to_string(),
                    Paint::Yellow,
                ),
                Status::Absent => ('A', "missing on system".to_string(), Paint::Cyan),
                Status::Blocked(b) => ('!', clean(b.reason()), Paint::Red),
            };
            (args.all || e.status != Status::Synced).then_some((&e.rel, row.0, row.1, row.2))
        })
        .collect();

    let width = rows
        .iter()
        .map(|(rel, ..)| ctx.show_rel(rel).chars().count())
        .max()
        .unwrap_or(0);
    for (rel, code, detail, style) in &rows {
        let path = ctx.show_rel(rel);
        let pad = " ".repeat(width.saturating_sub(path.chars().count()));
        let line = format!("{code}  {path}{pad}  {detail}");
        writeln!(ctx.out, "{}", ctx.paint(*style, line.trim_end()))?;
    }

    let summary = if snap.is_empty() {
        format!(
            "No tracked files in {} (try `doti add ~/.bashrc`).",
            ctx.show_path(&ctx.env.repo_home)
        )
    } else if counts.synced == counts.total() {
        format!(
            "All {} in sync.",
            plural(counts.total(), "tracked file is", "tracked files are")
        )
    } else {
        let mut parts = Vec::new();
        for (n, word) in [
            (counts.differs, "modified"),
            (counts.absent, "absent"),
            (counts.blocked, "blocked"),
            (counts.synced, "synced"),
        ] {
            if n > 0 {
                parts.push(format!("{n} {word}"));
            }
        }
        parts.join(", ")
    };
    writeln!(ctx.out, "{summary}")?;
    Ok(if args.exit_code && counts.synced != counts.total() {
        EXIT_FAILED
    } else {
        EXIT_OK
    })
}

// ---- diff --------------------------------------------------------------------

pub fn diff(ctx: &mut Ctx<'_>, args: &DiffArgs) -> Result<u8> {
    let targets = ctx.resolve_targets(&args.paths)?;
    let (snap, _) = ctx.snapshot()?;
    let targets = if targets.is_empty() {
        snap.entries.keys().cloned().collect()
    } else {
        targets
    };
    let mut shown = 0usize;
    for t in &targets {
        let mut any = false;
        for e in snap.entries_at_or_under(t) {
            any = true;
            let note = match &e.status {
                Status::Synced => continue,
                Status::Blocked(b) => {
                    writeln!(
                        ctx.err,
                        "warning: {}: {}",
                        ctx.show_rel(&e.rel),
                        clean(b.reason())
                    )?;
                    continue;
                }
                Status::Absent => "  (missing on system)",
                Status::Differs(_) => "",
            };
            let lines = match text::diff_files(
                &ctx.env.home.join(&e.rel),
                &ctx.env.repo_home.join(&e.rel),
                3,
            ) {
                Ok(l) => l,
                Err(err) => {
                    writeln!(
                        ctx.err,
                        "warning: {}: {}",
                        ctx.show_rel(&e.rel),
                        clean(err.to_string())
                    )?;
                    continue;
                }
            };
            shown += 1;
            let title = format!("diff {}{note}", ctx.show_rel(&e.rel));
            writeln!(ctx.out, "{}", ctx.paint(Paint::Bold, &title))?;
            for l in &lines {
                let body = text::sanitize_line(&l.text, 8);
                let (style, line) = match l.kind {
                    DiffKind::Header => (Paint::Bold, body),
                    DiffKind::Hunk => (Paint::Cyan, body),
                    DiffKind::Context => (Paint::Dim, format!(" {body}")),
                    DiffKind::Added => (Paint::Green, format!("+{body}")),
                    DiffKind::Removed => (Paint::Red, format!("-{body}")),
                    DiffKind::Notice => (Paint::Dim, body),
                };
                writeln!(ctx.out, "{}", ctx.paint(style, &line))?;
            }
        }
        if !any {
            writeln!(ctx.err, "warning: {}: not tracked", ctx.show_rel(t))?;
        }
    }
    if shown == 0 {
        writeln!(ctx.out, "No differences.")?;
    }
    Ok(EXIT_OK)
}

// ---- plans -------------------------------------------------------------------

fn print_plan(ctx: &mut Ctx<'_>, plan: &Plan) -> Result<()> {
    let width = plan
        .ops
        .iter()
        .map(|op| ctx.show_op(op).chars().count())
        .max()
        .unwrap_or(0);
    for op in &plan.ops {
        let (arrow, style) = match op.kind {
            OpKind::Apply => ("repo -> system", Paint::Green),
            OpKind::Pull => ("system -> repo", Paint::Green),
            OpKind::Add => ("system -> repo", Paint::Green),
            OpKind::Untrack => ("remove from repo", Paint::Red),
        };
        let path = ctx.show_op(op);
        let pad = " ".repeat(width.saturating_sub(path.chars().count()));
        let label = ctx.paint(style, &format!("{:<8}", op.kind.label()));
        let note = if op.overwrites && op.kind != OpKind::Untrack {
            "  (overwrites)"
        } else {
            ""
        };
        writeln!(ctx.out, "  {label}{path}{pad}  {arrow}{note}")?;
    }
    for w in &plan.warnings {
        let rel = ctx.show_rel(w.rel());
        let (tag, msg) = match w {
            Warning::Secret { rule, line, .. } => {
                ("warning", format!("possible secret ({rule}, line {line})"))
            }
            Warning::Large { bytes, .. } => {
                ("warning", format!("large file ({})", human_bytes(*bytes)))
            }
            Warning::Binary { .. } => ("warning", "binary file".to_string()),
            Warning::NotScanned { .. } => (
                "warning",
                "not scanned for secrets (binary or over 1 MiB)".to_string(),
            ),
            Warning::OverwritesSystemEdits { unknown, .. } => (
                "warning",
                if *unknown {
                    "no sync history: cannot tell which side changed; would overwrite the system file"
                } else {
                    "overwrites edits made on the system since the last sync"
                }
                .to_string(),
            ),
            Warning::OverwritesRepoEdits { unknown, .. } => (
                "warning",
                if *unknown {
                    "no sync history: cannot tell which side changed; would overwrite the repo file"
                } else {
                    "overwrites edits made in the repo since the last sync"
                }
                .to_string(),
            ),
            Warning::OnlyCopy { .. } => (
                "warning",
                "not present on the system; the repo holds the only copy".to_string(),
            ),
            Warning::Skipped { reason, .. } => ("skipped", clean(reason)),
        };
        let style = if tag == "skipped" {
            Paint::Dim
        } else {
            Paint::Yellow
        };
        writeln!(
            ctx.out,
            "  {}",
            ctx.paint(style, &format!("{tag}: {rel}: {msg}"))
        )?;
    }
    Ok(())
}

struct RunOpts {
    kind: OpKind,
    dry_run: bool,
    yes: bool,
    /// The user named paths; a plan that skipped all of them is a failure.
    explicit: bool,
    /// Ops removed by overwrite protection (`-y` without `--force`).
    dropped: usize,
}

/// Print, confirm and execute a plan; returns the exit code.
fn run_plan(
    ctx: &mut Ctx<'_>,
    config: &Config,
    sync: &mut SyncState,
    plan: Plan,
    opts: &RunOpts,
) -> Result<u8> {
    let code = run_plan_inner(ctx, config, sync, plan, opts)?;
    if opts.dropped > 0 {
        writeln!(
            ctx.out,
            "skipped {} with unsynced edits on the target side (use --force to overwrite)",
            plural(opts.dropped, "file", "files")
        )?;
        return Ok(EXIT_FAILED);
    }
    Ok(code)
}

fn run_plan_inner(
    ctx: &mut Ctx<'_>,
    config: &Config,
    sync: &mut SyncState,
    plan: Plan,
    opts: &RunOpts,
) -> Result<u8> {
    print_plan(ctx, &plan)?;
    if plan.is_empty() {
        if opts.dropped == 0 {
            writeln!(ctx.out, "Nothing to do.")?;
        }
        let skipped_named = opts.explicit
            && plan
                .warnings
                .iter()
                .any(|w| matches!(w, Warning::Skipped { .. }));
        return Ok(if skipped_named { EXIT_FAILED } else { EXIT_OK });
    }
    let count = plural(plan.ops.len(), "file", "files");
    if opts.dry_run {
        writeln!(
            ctx.out,
            "Dry run: {count} would be changed; nothing was modified."
        )?;
        return Ok(EXIT_OK);
    }
    if plan.needs_confirm() && !opts.yes {
        if !ctx.interactive {
            return Err(usage(
                "refusing to proceed without confirmation: stdin is not a terminal (pass -y to confirm, or --dry-run to preview)",
            ));
        }
        if !ctx.confirm("Proceed?")? {
            writeln!(ctx.out, "Aborted; nothing was changed.")?;
            return Ok(EXIT_FAILED);
        }
    }
    let report = fsops::execute(ctx.env, config, sync, &plan, None);
    print_report(ctx, &report, opts.kind)
}

fn print_report(ctx: &mut Ctx<'_>, report: &Report, kind: OpKind) -> Result<u8> {
    for (rel, k, outcome) in &report.results {
        let shown = if *k == OpKind::Untrack {
            ctx.show_side(Side::Repo, rel)
        } else {
            ctx.show_rel(rel)
        };
        match outcome {
            Outcome::Done => {}
            Outcome::Skipped(r) => writeln!(ctx.out, "  skipped: {shown}: {}", clean(r))?,
            Outcome::Failed(e) => writeln!(ctx.err, "error: {shown}: {}", clean(e))?,
        }
    }
    for e in &report.errors {
        writeln!(ctx.err, "error: {}", clean(e))?;
    }
    let verb = match kind {
        OpKind::Apply => "Applied",
        OpKind::Pull => "Pulled",
        OpKind::Add => "Added",
        OpKind::Untrack => "Untracked",
    };
    let mut summary = format!("{verb} {}", plural(report.done(), "file", "files"));
    if report.skipped() > 0 {
        summary.push_str(&format!(", {} skipped", report.skipped()));
    }
    if report.failed() > 0 {
        summary.push_str(&format!(", {} failed", report.failed()));
    }
    summary.push('.');
    writeln!(ctx.out, "{summary}")?;
    if let Some(id) = &report.backup_id {
        writeln!(ctx.out, "Backup {id} saved; run `doti undo` to revert.")?;
    }
    let bad = report.failed() > 0
        || report.changed_since_planned() > 0
        || report.cancelled
        || !report.errors.is_empty();
    Ok(if bad { EXIT_FAILED } else { EXIT_OK })
}

// ---- apply / pull / add / untrack --------------------------------------------

fn all_or(snap: &Snapshot, targets: Vec<RelPath>) -> Vec<RelPath> {
    if targets.is_empty() {
        snap.entries.keys().cloned().collect()
    } else {
        targets
    }
}

pub fn apply(ctx: &mut Ctx<'_>, args: &ApplyArgs) -> Result<u8> {
    let targets = ctx.resolve_targets(&args.paths)?;
    let config = ctx.config()?;
    let (snap, mut sync) = ctx.snapshot()?;
    let mut plan = plan_apply(&snap, &all_or(&snap, targets));
    let dropped = if args.yes && !args.force && !args.dry_run {
        plan.drop_ops_with_overwrite_warnings().len()
    } else {
        0
    };
    let opts = RunOpts {
        kind: OpKind::Apply,
        dry_run: args.dry_run,
        yes: args.yes,
        explicit: !args.paths.is_empty(),
        dropped,
    };
    run_plan(ctx, &config, &mut sync, plan, &opts)
}

pub fn pull(ctx: &mut Ctx<'_>, args: &PullArgs) -> Result<u8> {
    let targets = ctx.resolve_targets(&args.paths)?;
    let config = ctx.config()?;
    let (snap, mut sync) = ctx.snapshot()?;
    let mut plan = as_usage(plan_pull(ctx.env, &config, &snap, &all_or(&snap, targets)))?;
    let dropped = if args.yes && !args.force && !args.dry_run {
        plan.drop_ops_with_overwrite_warnings().len()
    } else {
        0
    };
    let opts = RunOpts {
        kind: OpKind::Pull,
        dry_run: args.dry_run,
        yes: args.yes,
        explicit: !args.paths.is_empty(),
        dropped,
    };
    run_plan(ctx, &config, &mut sync, plan, &opts)
}

pub fn add(ctx: &mut Ctx<'_>, args: &AddArgs) -> Result<u8> {
    let targets = ctx.resolve_targets(&args.paths)?;
    let config = ctx.config()?;
    let (snap, mut sync) = ctx.snapshot()?;
    let plan = as_usage(plan_add(ctx.env, &config, &snap, &targets, None))?;
    let opts = RunOpts {
        kind: OpKind::Add,
        dry_run: args.dry_run,
        yes: args.yes,
        explicit: !args.paths.is_empty(),
        dropped: 0,
    };
    run_plan(ctx, &config, &mut sync, plan, &opts)
}

pub fn untrack(ctx: &mut Ctx<'_>, args: &UntrackArgs) -> Result<u8> {
    let targets = ctx.resolve_targets(&args.paths)?;
    let config = ctx.config()?;
    let (snap, mut sync) = ctx.snapshot()?;
    let plan = plan_untrack(&snap, &targets);
    let opts = RunOpts {
        kind: OpKind::Untrack,
        dry_run: args.dry_run,
        yes: args.yes,
        explicit: !args.paths.is_empty(),
        dropped: 0,
    };
    run_plan(ctx, &config, &mut sync, plan, &opts)
}

// ---- undo --------------------------------------------------------------------

pub fn undo(ctx: &mut Ctx<'_>, args: &UndoArgs) -> Result<u8> {
    let plan = fsops::plan_undo(ctx.env)?;
    writeln!(ctx.out, "Backup batch {}:", plan.batch_id)?;
    let width = plan
        .items
        .iter()
        .map(|i| ctx.show_side(i.side, &i.rel).chars().count())
        .max()
        .unwrap_or(0);
    for item in &plan.items {
        let path = ctx.show_side(item.side, &item.rel);
        let pad = " ".repeat(width.saturating_sub(path.chars().count()));
        let (label, style) = match (&item.skip, item.kind) {
            (Some(_), _) => ("skip", Paint::Dim),
            (None, UndoKind::Restore) => ("restore", Paint::Green),
            (None, UndoKind::Delete) => ("delete", Paint::Red),
        };
        let note = clean(item.skip.as_deref().unwrap_or(""));
        let line = format!("  {label:<8}{path}{pad}  {note}");
        writeln!(ctx.out, "{}", ctx.paint(style, line.trim_end()))?;
    }
    let n = plan.restorable();
    if args.dry_run {
        writeln!(
            ctx.out,
            "Dry run: {} would be reverted; nothing was modified.",
            plural(n, "file", "files")
        )?;
        return Ok(EXIT_OK);
    }
    if !args.yes {
        if !ctx.interactive {
            return Err(usage(
                "refusing to proceed without confirmation: stdin is not a terminal (pass -y to confirm, or --dry-run to preview)",
            ));
        }
        if !ctx.confirm("Proceed?")? {
            writeln!(ctx.out, "Aborted; nothing was changed.")?;
            return Ok(EXIT_FAILED);
        }
    }
    let mut sync = SyncState::load(ctx.env);
    let report = fsops::execute_undo(ctx.env, &mut sync, &plan);
    for r in &report.results {
        let shown = ctx.show_side(r.side, &r.rel);
        match &r.outcome {
            Outcome::Done => {}
            Outcome::Skipped(why) => writeln!(ctx.out, "  skipped: {shown}: {}", clean(why))?,
            Outcome::Failed(e) => writeln!(ctx.err, "error: {shown}: {}", clean(e))?,
        }
    }
    for e in &report.errors {
        writeln!(ctx.err, "error: {}", clean(e))?;
    }
    let mut summary = format!("Reverted {}", plural(report.done(), "file", "files"));
    if report.skipped() > 0 {
        summary.push_str(&format!(", {} skipped", report.skipped()));
    }
    if report.failed() > 0 {
        summary.push_str(&format!(", {} failed", report.failed()));
    }
    if report.marked_undone {
        writeln!(
            ctx.out,
            "{summary}. Batch {} marked undone.",
            report.batch_id
        )?;
    } else if report.done() == 0 {
        writeln!(
            ctx.out,
            "{summary}. Nothing was reverted; batch {} stays available for another try.",
            report.batch_id
        )?;
    } else {
        writeln!(
            ctx.out,
            "{summary}. Batch {} was not marked undone because of the errors above.",
            report.batch_id
        )?;
    }
    Ok(
        if report.failed() > 0 || !report.errors.is_empty() || report.done() == 0 {
            EXIT_FAILED
        } else {
            EXIT_OK
        },
    )
}

// ---- scan --------------------------------------------------------------------

pub fn scan(ctx: &mut Ctx<'_>) -> Result<u8> {
    let config = ctx.config()?;
    let allow = as_usage(AllowList::from_config(&config))?;
    let report = scan_repo(&ctx.env.repo, &allow)?;
    for f in &report.findings {
        writeln!(
            ctx.out,
            "{}:{}:{}  {}  {}  {}",
            clean(f.path.to_string_lossy()),
            f.finding.line,
            f.finding.column,
            clean(f.finding.rule_id),
            clean(f.finding.description),
            clean(&f.finding.masked)
        )?;
    }
    for (path, e) in &report.unreadable {
        writeln!(
            ctx.err,
            "warning: {}: {}",
            clean(path.to_string_lossy()),
            clean(e)
        )?;
    }
    let mut skipped = Vec::new();
    if report.skipped_binary > 0 {
        skipped.push(format!("{} binary", report.skipped_binary));
    }
    if report.skipped_large > 0 {
        skipped.push(format!("{} too large", report.skipped_large));
    }
    let skipped = if skipped.is_empty() {
        String::new()
    } else {
        format!("; skipped {}", skipped.join(", "))
    };
    let scanned = plural(report.files_scanned, "file", "files");
    if report.findings.is_empty() {
        writeln!(ctx.out, "No secrets found ({scanned} scanned{skipped}).")?;
        Ok(EXIT_OK)
    } else {
        writeln!(
            ctx.out,
            "{} found ({scanned} scanned{skipped}).",
            plural(
                report.findings.len(),
                "potential secret",
                "potential secrets"
            ),
        )?;
        Ok(EXIT_FAILED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;
    use std::io::Cursor;

    struct Run {
        code: Result<u8>,
        out: String,
        err: String,
    }

    fn run_with(fx: &Fixture, interactive: bool, stdin: &str, cmd: Command) -> Run {
        let env = fx.env();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input = Cursor::new(stdin.as_bytes().to_vec());
        let code = {
            let mut ctx = Ctx {
                env: &env,
                cwd: &env.home,
                out: &mut out,
                err: &mut err,
                input: &mut input,
                interactive,
                color: false,
            };
            dispatch(&mut ctx, cmd)
        };
        Run {
            code,
            out: String::from_utf8_lossy(&out).into_owned(),
            err: String::from_utf8_lossy(&err).into_owned(),
        }
    }

    fn apply_cmd() -> Command {
        Command::Apply(ApplyArgs {
            paths: vec![],
            dry_run: false,
            yes: false,
            force: false,
        })
    }

    #[test]
    fn answering_no_exits_1_and_changes_nothing() {
        let fx = Fixture::new().repo(".a", "new").system(".a", "old");
        let r = run_with(&fx, true, "n\n", apply_cmd());
        assert_eq!(r.code.unwrap(), EXIT_FAILED);
        assert!(r.err.contains("Proceed?"));
        assert_eq!(
            std::fs::read_to_string(fx.env().home.join(".a")).unwrap(),
            "old"
        );
    }

    #[test]
    fn answering_yes_applies() {
        let fx = Fixture::new().repo(".a", "new").system(".a", "old");
        let r = run_with(&fx, true, "y\n", apply_cmd());
        assert_eq!(r.code.unwrap(), EXIT_OK);
        assert_eq!(
            std::fs::read_to_string(fx.env().home.join(".a")).unwrap(),
            "new"
        );
        assert!(r.out.contains("Backup "));
    }

    #[test]
    fn eof_at_prompt_is_no() {
        let fx = Fixture::new().repo(".a", "new").system(".a", "old");
        let r = run_with(&fx, true, "", apply_cmd());
        assert_eq!(r.code.unwrap(), EXIT_FAILED);
    }

    #[test]
    fn non_interactive_without_yes_is_usage_error() {
        let fx = Fixture::new().repo(".a", "new").system(".a", "old");
        let r = run_with(&fx, false, "", apply_cmd());
        let e = r.code.unwrap_err();
        assert_eq!(exit_code_for(&e), EXIT_USAGE);
        assert_eq!(
            std::fs::read_to_string(fx.env().home.join(".a")).unwrap(),
            "old"
        );
    }

    #[test]
    fn exit_code_for_plain_errors_is_1() {
        assert_eq!(exit_code_for(&anyhow!("boom")), EXIT_FAILED);
        assert_eq!(exit_code_for(&usage("bad")), EXIT_USAGE);
        assert_eq!(exit_code_for(&usage("bad").context("ctx")), EXIT_USAGE);
    }

    #[test]
    fn human_bytes_formats() {
        assert_eq!(human_bytes(10), "10 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
    }

    #[test]
    fn status_marks_each_state() {
        let fx = Fixture::new()
            .repo(".same", "x")
            .system(".same", "x")
            .repo(".gone", "x")
            .repo(".diff", "a")
            .system(".diff", "b");
        let r = run_with(
            &fx,
            false,
            "",
            Command::Status(StatusArgs {
                all: true,
                exit_code: true,
            }),
        );
        assert_eq!(r.code.unwrap(), EXIT_FAILED);
        assert!(r.out.contains("=  ~/.same"));
        assert!(r.out.contains("A  ~/.gone"));
        assert!(r.out.contains("M  ~/.diff"));
        assert!(r.out.contains("[?]"));
    }
}
