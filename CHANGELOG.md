# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project adheres to
[Semantic Versioning](https://semver.org/).

## [0.2.0] - 2026-12-02

A rework of the whole program: a safe core library, a scriptable CLI and a new
terminal UI. Read "Changed" before upgrading, several keys and defaults moved.

### Added

- **CLI**: `doti status`, `diff`, `apply`, `pull`, `add`, `untrack`, `undo`, `scan`
  and `completions`, plus `--repo`, `--version`, `--dry-run`, `-y` and `--force`,
  with documented exit codes (`status --exit-code`, `scan`).
- **Terminal UI** rebuilt around a plan, confirm, execute pipeline:
  - confirmation dialog for every destructive action, with the focus on `Cancel`,
    per-file direction, warnings and the backup location;
  - action menu on `Enter`, marks (`Space`, `*`), filter (`/`), "changed only" (`c`),
    `.` to reveal non-dot entries in Untracked, `e` to edit in `$VISUAL`/`$EDITOR`;
  - preview with line numbers, coloured unified diffs, scrollbar, horizontal scrolling
    and a full-screen mode (`z`);
  - side-by-side layout from 100 columns, stacked below, a notice for tiny terminals;
  - footer hints and the scrollable help overlay generated from one key table;
  - busy spinner, notices with expiry, per-file result dialog;
  - status tells you which side changed (`system`, `repo`, `both`), based on the content
    recorded the last time both sides matched;
  - `NO_COLOR` support and `DOTI_ASCII=1` glyph fallback.
- **Backups and undo**: everything overwritten or removed is saved in a backup batch under
  `$XDG_STATE_HOME/doti/repos/<id>/backups/`; `u` / `doti undo` restores it, guarded so
  it never destroys content doti did not write.
- **Configuration**: `[untracked] ignore / max_add_files / max_file_bytes`, `[backup] keep`,
  `[secrets] allow`; unknown keys are reported by name.
- **Secret scanner**: many more rules (GitHub fine-grained tokens, Stripe, OpenAI, Slack,
  JWT, URL credentials, `.netrc`, unquoted `KEY=value`, ...), a `doti:allow` line marker,
  and masked output.
- CI (fmt, clippy, tests on Linux and macOS, MSRV build), `CHANGELOG.md`, snapshot tests.

### Changed

- **`Esc` no longer quits.** It closes the open dialog, then the full-screen preview, then
  clears the filter, then the marks. Quit with `q` or `Ctrl-c`.
- **Keys moved**: apply is `a` (was `l`), `l`/`→` now expand directories like in other
  file managers and never act on files; `Enter` expands directories and opens the action
  menu on files; `Space` marks instead of expanding; `Tab`/`1`/`2`/`[`/`]` switch tabs;
  `b` (backup + apply) is gone because every overwrite is backed up; `d` untracks (it
  deleted without a backup before).
- **Nothing is written without a confirmation** except a single warning-free `add`: every
  apply, every overwrite or removal, anything with warnings and anything touching more than
  one file is confirmed. `Enter`, `Enter` can no longer remove a file; action keys are
  ignored for 400 ms after an operation finishes, renewed by each ignored press (key auto-repeat cannot chain actions)
  and key release events are ignored.
- **`-y` is conservative**: `apply -y` / `pull -y` skip files whose target side may have
  unsynced edits, including files with no sync history, unless `--force`; when they skip
  anything they print `skipped N file(s) ...` and exit 1.
- **`undo` that reverted nothing** exits 1, says so, and keeps the batch available.
- `doti add` of an explicitly named ignored directory adds its files (patterns below it
  still apply) and `add` with nothing to add exits 1 instead of reporting success.
- **Backups live in the state directory**, not next to your files. **`.bak` files are no
  longer created**, and Pull and Untrack are backed up too.
- **Repo resolution order** is now `--repo`, `DOTI_REPO`, the config file, then the nearest
  parent directory with `.git` and `home/`. A git repository that merely happens to be the
  current directory no longer overrides the configured repo.
- **Diff direction** is explicit: `--- system` / `+++ repo`, the change `apply` would make.
- The config path written by `doti init` is made absolute; `~` is expanded and collapsed
  correctly.
- `doti scan` uses the configured repo (not the current directory), exits 1 when it finds
  something and never prints the secret.
- Bare `doti` without a terminal exits with code 2 and points at `doti status`.
- Backups, sync records and undo are tracked per repository.

### Fixed

- Applying over a `0600` file no longer widens its permissions; writes are atomic and never
  go through symlinks or onto the same file.
- Tree order and collapsing with siblings such as `git`, `git-cliff` and `git/config`.
- Top-level dotfiles (`.bashrc`, `.gitconfig`) can now be added from the Untracked tab.
- The Untracked walker no longer follows symlink cycles, lists the repo itself, or loads
  huge trees on the UI thread.
- Non-UTF-8 files, tabs and control characters are shown correctly; differing binary files
  are no longer reported as identical.
- The terminal is restored on quit, on errors, on panics and on SIGTERM, SIGHUP and SIGINT
  (a running operation finishes first); SIGKILL cannot be caught.
- `untrack` can no longer delete the only copy of a file when the system path is a symlink
  into the repo (same inode): such entries are blocked.
- Recording a backup batch is linear instead of quadratic (2000 files took about 23 s); the
  batch is an append-only journal compacted at commit, and `undo` also understands a batch
  left by a crash, including a write whose completion record was lost.
- Escape sequences in file names, symlink targets and error text can no longer reach the
  terminal through the CLI.
- The scanner no longer panics on non-ASCII text and handles non-ASCII file names.

### Removed

- The old TUI implementation, `link.rs` and the `.bak` backup files.

## [0.1.0] - 2026-04-06

Initial release: a two-tab TUI (tracked and untracked files) for copying dotfiles between
`$HOME` and a repository, with diffs and a secret scanner.

[0.2.0]: https://github.com/volcmen/doti/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/volcmen/doti/releases/tag/v0.1.0
