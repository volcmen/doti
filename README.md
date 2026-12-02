<div align="center">

# doti

### A calm terminal UI and CLI for copy-based dotfiles

Explicit copies &middot; Backups and undo &middot; Secret scanning &middot; No symlinks

[![Crates.io](https://img.shields.io/crates/v/doti?style=flat-square&logo=rust&logoColor=white&color=orange)](https://crates.io/crates/doti)
[![CI](https://img.shields.io/github/actions/workflow/status/volcmen/doti/ci.yml?style=flat-square&label=ci)](https://github.com/volcmen/doti/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](LICENSE)

</div>

<!--
  The animated demo (assets/demo.gif) still shows the 0.1 interface and is
  hidden until it is regenerated with `vhs demo/demo.tape` (see Development).
-->

```
 doti  ~/dotfiles                                                         ✓ 6  ≠ 2  ✗ 1  ! 1   [1 Tracked]  2 Untracked
╭ Tracked ───────────────────────────────────╮╭ Diff · .config/kitty/kitty.conf · system changed ──────────────────────╮
│  ✓ .bashrc                                 ││--- system                                                              │
│  ▾ .config                               ≠2││+++ repo                                                                │
│    ▾ git                                   ││@@ -1,8 +1,9 @@                                                         │
│      ✓ config                              ││   1   1   font_family JetBrains Mono                                   │
│    ▾ git-cliff                             ││   2     - font_size 13                                                 │
│      ✓ cliff.toml                          ││       2 + font_size 11                                                 │
│    ▾ kitty                               ≠1││       3 + background #101010                                           │
│      ≠ kitty.conf                    system││   3   4   foreground #d0d0d0                                           │
│      ▾ themes                              ││   4   5   cursor_blink_interval 0.5                                    │
│        ✓ dark.conf                         ││   5     - scrollback_lines 10000                                       │
│    ▾ nvim                                ≠1││       6 + scrollback_lines 5000                                        │
│      ≠ init.lua                        repo││                                                                        │
│  ✗ .zshrc                           missing││                                                                        │
╰────────────────────────────────────────────╯╰────────────────────────────────────────────────────────────────────────╯
 enter actions  space mark  / filter  c changed  a apply  p pull  d untrack  J/K scroll  ? help  q quit
```

## Why doti?

Most dotfile managers scatter symlinks across your system or ask you to learn a
templating language. doti keeps it plain:

- Your configs live in `<repo>/home/`, a directory that mirrors `$HOME`.
- Files are **copied**, never linked. Nothing on your system changes until you
  confirm it, and every overwrite is backed up first.
- You always see which side changed: the status tells you whether the system
  copy, the repo copy, or both were edited since they last matched.
- A built-in scanner looks for leaked keys and tokens before you push.

## Features

| | |
|---|---|
| **Terminal UI** | Tracked and Untracked trees, live diffs, filter, marks, "changed only" view, full-screen preview |
| **Confirm before overwriting** | Every destructive action shows a plan first; the dialog starts on `Cancel` |
| **Backups and undo** | Anything overwritten or removed is saved in a backup batch; `u` / `doti undo` restores it |
| **Atomic, safe writes** | Temp file + rename, permissions kept, never writes through symlinks, never onto itself |
| **Drift aware** | `system changed` / `repo changed` / `both changed`, from the last time both sides matched |
| **Secret scanning** | about two dozen rules, masked output, warnings in the plan before a secret enters the repo |
| **Scriptable CLI** | `status`, `diff`, `apply`, `pull`, `add`, `untrack`, `undo`, `scan` with exit codes for CI |
| **Responsive** | Side by side from 100 columns, stacked below, `NO_COLOR` and ASCII fallbacks |

## Installation

Requires Rust 1.88 or newer. Unix only (Linux and macOS).

```bash
cargo install doti                                  # from crates.io
# or from a checkout
git clone https://github.com/volcmen/doti.git && cd doti && cargo install --path .
```

Shell completions: `doti completions bash|zsh|fish|elvish|powershell`.

## Quick start

```bash
# point doti at a dotfiles repository (a git repo is typical, but not required)
doti init ~/dotfiles

# open the UI from anywhere
doti
```

1. In the **Untracked** tab (`2`) pick a file or directory and press `a` to add it to the repo.
2. Edit files wherever you like. The **Tracked** tab (`1`) shows what differs and which side changed.
3. `a` applies repo to system, `p` pulls system into the repo. Both ask first when anything would be overwritten.
4. Made a mistake? Press `u`.

`doti init` writes `~/.config/doti/config.toml` (or `$XDG_CONFIG_HOME/doti/config.toml`)
and creates `home/` in the repo if it is missing.

## The terminal UI

### Layout

A header (repo, counts, tabs), two panes and a footer. From 100 columns the tree
is on the left and the preview on the right; below that the preview sits under
the tree. Terminals smaller than 40x10 show a "terminal too small" message. The
footer lists the keys that make sense right now; the right side shows the latest
notice, or a spinner while the background worker is busy. All file work (scans,
previews, diffs, plans, copies) happens on a worker thread, so the UI never
blocks on the disk.

| Glyph | Meaning |
|:-----:|---------|
| `✓` | In sync |
| `≠` | Differs. The tag says which side changed: `system`, `repo` or `both` |
| `✗` | In the repo but missing on the system |
| `!` | Blocked: symlink, special file or hard link on one side. doti never touches these |
| `+` | Untracked file you can add |
| `●` | Marked |

Directories show a badge such as `≠2` for the number of files below them that need attention.
The preview shows a unified diff for differing files (`-` lines are on the system and
would be replaced, `+` lines come from the repo), numbered text for everything else, and
an explanation for blocked entries. Tabs expand to tab stops and control characters are
shown as visible symbols, never sent to the terminal.

### Keys

Press `?` in the UI for the same table. `Esc` never quits; use `q` or `Ctrl-c`.

| Key | Action |
|-----|--------|
| `j` `k` / `↓` `↑` | Move |
| `g` `G` / `Home` `End` | Top / bottom |
| `Ctrl-d` `Ctrl-u` | Half page down / up |
| `h` / `←` | Collapse, or go to the parent |
| `l` / `→` | Expand a directory (never acts on files) |
| `Enter` | Expand/collapse a directory; open the action menu on a file |
| `Tab` `]` / `[` `Shift-Tab` / `1` `2` | Next / previous tab, Tracked, Untracked |
| `Space` | Mark or unmark, then move down |
| `*` | Mark or unmark every visible file |
| `/` | Filter by path (case-insensitive). While typing every key goes into the filter; `Enter` keeps it, `Esc` clears it |
| `c` | Tracked: show only files that differ |
| `.` | Untracked: also show non-dot entries at the top level |
| `a` | Tracked: **apply** (repo to system). Untracked: **add** (system to repo) |
| `p` | Tracked: **pull** (system to repo) |
| `d` | Tracked: **untrack** (remove from the repo; the system copy stays) |
| `e` | Edit in `$VISUAL` / `$EDITOR` (`vi` if neither is set): the repo copy when tracked, the system file when untracked |
| `u` | Undo the last batch of changes (always asks first) |
| `r` | Rescan (also happens when the terminal regains focus) |
| `J` `K` / `PgDn` `PgUp` | Scroll the preview by line / page |
| `H` `L` | Scroll the preview sideways |
| `z` | Full-screen preview on/off |
| `?` | Help (scrollable) |
| `q` `Ctrl-c` | Quit |
| `Esc` | Close the dialog, else leave the zoom, else clear the filter, else clear the marks |

Actions act on the marked entries when there are any, otherwise on the selected
row. Selecting a directory means everything beneath it. In the action menu
(`Enter` on a file) the highlight starts on the first item and `Enter` runs it
exactly like the key would, including the confirmation. Key auto-repeat cannot
chain actions: action keys (`a` `p` `d` `u`, also through the action menu) are
ignored while a plan or a run is in flight and for 400 ms after one finishes; every
ignored press renews that window, so a held key does nothing further until it is
released (or paused for 400 ms). The window is measured on the UI's own clock, give
or take one 50 ms tick. Holding `a` on the Untracked tab therefore adds one file,
not a burst, and a destructive action still needs its confirmation. Navigation keys
are never delayed. The selection is kept by path, never by position.

### Confirmation

Every action first builds a plan on the worker. Only a single warning-free **add**
runs immediately; everything else, every apply included (writing into `$HOME` is
never implicit), opens a dialog showing the direction, the
files, what gets overwritten, warnings (possible secrets, edits that would be lost,
large or binary files, the only copy of a file) and where the backup goes. The focus
starts on **Cancel**. `y` confirms, `n`/`Esc`/`q` cancel, `Tab` moves the focus,
`Enter` presses the focused button. If something was skipped or failed, a result
dialog lists each path with its reason. Files that changed after the plan was
made are skipped, not overwritten.

## Command line

```
doti [--repo PATH]                      open the UI
doti init [PATH] [-y]                   write the config (prompts for PATH on a terminal)
doti status [-a] [--exit-code]          files that are not in sync (-a: all files)
doti diff [PATHS...]                    unified diff of what apply would do
doti apply [PATHS...] [-n] [-y] [--force]   repo -> system
doti pull  [PATHS...] [-n] [-y] [--force]   system -> repo
doti add PATHS... [-n] [-y]             start tracking system files or directories
doti untrack PATHS... [-n] [-y]         remove files from the repo
doti undo [-n] [-y]                     restore the most recent backup batch
doti scan                               scan the repo for secrets
doti completions SHELL                  print shell completions
```

`--repo` works with every command. `-n`/`--dry-run` prints the plan and exits.
Mutating commands print the plan and ask `Proceed? [y/N]` whenever it contains an
apply, would overwrite or remove something, carries warnings, or touches more than
one file (only a single warning-free `add` runs without asking). With `-y` they do
not ask, but `apply` and `pull` skip every file whose target side may hold edits
that would be lost, that is both-sides-changed and target-changed files and files
with no sync history (`[?]`, nobody can tell which side changed), unless `--force`
is given. When that drops anything doti prints `skipped N file(s) with unsynced
edits on the target side (use --force to overwrite)` and exits 1, even if
everything else succeeded or nothing was left to do. Without a terminal and
without `-y` they refuse (exit 2). Path arguments are relative to the current directory
(`~/...` works) and must lie under `$HOME` or the repo's `home/` directory.
Colour is used only on a terminal and never when `NO_COLOR` is set.

`doti status` prints one line per file: `M` differs (suffix `[system]`, `[repo]`,
`[both]` or `[?]` when the history is unknown), `A` missing on the system, `!` blocked,
`=` in sync (with `-a`). A blocked entry says why, for example that the system path
is a symlink, or that it points into the repo (a parent directory is a symlink to
the repo, so both names are one file; `untrack` and `apply` refuse it).

`doti add` on a directory you name explicitly walks it even if the directory itself
matches an ignore pattern (`.cache`, `node_modules`, ...); patterns still apply to
everything below it. If nothing is left to add it says so and exits 1.

| Exit code | Meaning |
|:---------:|---------|
| 0 | Success |
| 1 | `status --exit-code` found drift, `scan` found secrets, an operation failed or a named path was skipped, `-y` skipped files with unsynced edits (see above), `add` found nothing to add, `undo` reverted nothing, or you answered N |
| 2 | Usage or configuration error (also: bare `doti` without a terminal) |

## Safety model

- **Plan, confirm, execute.** Plans are computed from a scan without writing. The
  executor re-checks each file's fingerprint (size, times, inode) right before it
  writes and skips anything that changed since the plan was made.
- **Atomic writes.** Content goes to a `.doti-tmp-*` file in the destination directory,
  is synced and renamed over the target. A failure never leaves a half-written config.
- **Permissions.** An existing target keeps its permission bits (executable bits follow
  the source). New files in `.ssh`, `.gnupg`, `.aws`, `.kube`, `.docker`, `.password-store`,
  well-known credential files (`.netrc`, `.pgpass`, `.npmrc`, ...) and files that contain a
  detected secret are created `0600`.
- **No surprises with links.** doti never writes through a symlink or onto a hard-linked
  file, never copies a file onto itself, never opens FIFOs or devices, and does not
  follow symlinks while walking your home directory. Such entries show as blocked.
- **Backups and undo.** Before anything is overwritten or removed, the old content is
  saved to `$XDG_STATE_HOME/doti/repos/<id>/backups/<timestamp>/` (default
  `~/.local/state/doti/...`) together with a manifest. The newest 20 batches are kept
  (`[backup] keep`). `u` / `doti undo` restores the newest batch that has not been
  undone; it only touches files that still hold exactly what doti wrote, so it can
  never destroy later edits. An undo that reverted nothing (every file skipped as
  changed since the batch) exits 1 and leaves the batch available; it is marked
  undone only when at least one file was restored and none failed. No `.bak` files are
  created next to your files.
- **Crash safety.** A backup batch is first written as an append-only journal: the
  saved copy and a synced journal record exist before the destination is touched, one
  record per file, and the journal is compacted into `manifest.toml` once, when the
  batch is committed. Recording a batch therefore costs time linear in its size. If
  doti dies mid-batch, `undo` reads the journal. A write whose completion record was
  lost (killed after the rename) is still undone, but only when the file holds
  exactly the content doti recorded it was about to write; anything else is skipped
  as changed. A leftover `.doti-tmp-*` file next to a target can be deleted by hand.
- **Never the only copy.** If a system path resolves to the very same file as its repo
  copy (same device and inode, for example `~/.config/x` is a symlink into the repo),
  the entry is blocked: `untrack` would otherwise delete the only copy.
- **Terminal.** The UI restores the terminal when it quits, on errors, on panics and on
  SIGTERM, SIGHUP and SIGINT (handled like `q`: a running operation finishes first,
  so the signal is acted on after at most that operation). SIGKILL cannot be caught;
  run `reset` in that case.
- **Terminal-safe output.** File names, symlink targets and error text are shown with
  control characters made visible, in the CLI as well as in the UI.
- **Secrets stay out.** Pull and add scan the incoming content and warn before a secret
  enters the repo. Scanner output is always masked.

## How status and drift work

doti compares `<repo>/home/<path>` with `$HOME/<path>` byte for byte (sizes first, then
a streamed hash; permissions are not part of the comparison). When a file differs, doti
looks at the content hash recorded the last time both sides were identical
(`$XDG_STATE_HOME/doti/repos/<id>/synced.toml`) to tell you who moved:

| Tag | Meaning | Typical next step |
|-----|---------|-------------------|
| `system` | The system file was edited; the repo still has the recorded content | `p` pull to keep the edit, `a` apply to discard it |
| `repo` | The repo changed (for example after `git pull`) and the system file is untouched | `a` apply |
| `both` | Both sides changed since they last matched | review the diff; the dialog warns before either side loses edits |
| (none) | No record yet, so the direction is unknown | review the diff; apply and pull warn as if the target had edits, and `-y` skips them unless `--force` |

Records are updated after apply, pull and add, and whenever a scan finds a file in sync.
A missing or corrupt state file is simply treated as empty.

## Configuration

Config file: `$XDG_CONFIG_HOME/doti/config.toml` (default `~/.config/doti/config.toml`).
All sections are optional; unknown keys are an error that names the key.

```toml
[repo]
path = "~/dotfiles"        # "~" is expanded when loaded and collapsed when saved

[untracked]
ignore = []                # extra globs, matched against the home-relative path
max_add_files = 2000       # refuse to add more files than this at once
max_file_bytes = 5242880   # warn when adding a larger file

[backup]
keep = 20                  # backup batches to keep

[secrets]
allow = [ { path = "docs/**", rule = "*" } ]   # silence a rule (or "*") for matching paths
```

**Which repo?** In this order: `--repo`, the `DOTI_REPO` environment variable, `[repo] path`
in the config file, and finally the nearest parent of the current directory that contains
both `.git` and `home/`.

The Untracked tab hides well-known noise (`.git`, caches, `node_modules`, package manager
and container stores, trash, ...) in addition to your `untracked.ignore` globs.

Environment: `NO_COLOR` (non-empty) turns colours off; `DOTI_ASCII=1` replaces box-drawing
characters and symbols with plain ASCII; `VISUAL` / `EDITOR` choose the editor for `e`.

## Secret scanning

```bash
doti scan          # exit code 1 when something is found
```

Scans the files git would track in the repo (`git ls-files`, falling back to a walk when it
is not a git repository), skipping binary files and files over 5 MiB. Rules cover private
key blocks, AWS, GitHub, GitLab, Slack, Stripe, OpenAI, Anthropic, Google, npm and PyPI
tokens, JWTs, `age` keys, credentials inside URLs, `.netrc` passwords and generic
`password = ...` style assignments (with entropy and placeholder checks). Output is
`path:line:col  rule-id  description  masked`, where the secret itself is never printed.
Append `doti:allow` to a line to skip it, or use `[secrets] allow` in the config.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo doc --no-deps
cargo test                         # the secret-scanner tests need `git` on PATH
```

The terminal UI is an Elm-style loop: `tui::update` is a pure function from messages to
effects, one worker thread performs all filesystem work, and the views are pure functions of
the state. `tui/keys.rs` is the single table that drives key handling, the footer hints and the
help overlay. Tests build real temporary worlds (their own `HOME`, config and state
directories; nothing touches yours) and drive the UI with synthetic key events.

Screens are covered by [`insta`](https://insta.rs) snapshots of rendered `TestBackend`
buffers in `src/tui/snapshots/`. After an intended visual change:

```bash
cargo insta review                 # or: INSTA_UPDATE=always cargo test --lib tui::
```

then read the changed `.snap` files before committing them. The minimum supported Rust
version is 1.88 and is checked in CI.

To regenerate the demo animation (requires [`vhs`](https://github.com/charmbracelet/vhs)):

```bash
cargo build --release && vhs demo/demo.tape
```

## License

MIT
