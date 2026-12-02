//! `apply`, `pull`, `add`, `untrack`.
mod common;

use common::*;
use std::fs;
use std::os::unix::fs::symlink;

// ---- apply ------------------------------------------------------------------

#[test]
fn apply_dry_run_prints_plan_and_changes_nothing() {
    let w = World::new();
    w.home_file(".f", "old\n").repo_file(".f", "new\n");
    let out = w.run(&["apply", "--dry-run"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let s = stdout(&out);
    assert!(
        s.contains("apply") && s.contains("repo -> system") && s.contains("~/.f"),
        "{s}"
    );
    assert_eq!(w.read_home(".f"), "old\n");
    assert!(w.backup_batches().is_empty());
}

#[test]
fn apply_without_yes_on_non_tty_refuses_with_exit_2() {
    let w = World::new();
    w.home_file(".f", "old\n").repo_file(".f", "new\n");
    let out = w.run(&["apply"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("-y"), "{}", stderr(&out));
    assert_eq!(w.read_home(".f"), "old\n");
}

#[test]
fn apply_yes_copies_creates_backup_and_prints_its_id() {
    let w = World::new();
    w.home_file(".f", "old\n").repo_file(".f", "new\n");
    let out = w.run(&["apply", "-y", "--force"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_home(".f"), "new\n");
    let batches = w.backup_batches();
    assert_eq!(batches.len(), 1, "{batches:?}");
    let s = stdout(&out);
    assert!(s.contains("Applied 1 file"), "{s}");
    assert!(s.contains(&batches[0]), "backup id missing from:\n{s}");
}

#[test]
fn apply_single_new_file_still_needs_confirmation() {
    let w = World::new();
    w.repo_file(".fresh", "x\n");
    let out = w.run(&["apply"]);
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert!(stderr(&out).contains("-y"), "{}", stderr(&out));
    assert!(!w.home_exists(".fresh"), "nothing may be written");
    assert_eq!(code(&w.run(&["apply", "-y"])), 0);
    assert_eq!(w.read_home(".fresh"), "x\n");
}

#[test]
fn apply_and_pull_yes_drop_files_with_no_sync_history_and_exit_1() {
    // Both sides exist and differ, but doti never synced them: drift is unknown.
    let w = World::new();
    w.home_file(".f", "system\n").repo_file(".f", "repo\n");
    let out = w.run(&["apply", "-y"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert_eq!(w.read_home(".f"), "system\n");
    let s = stdout(&out);
    assert!(
        s.contains(
            "skipped 1 file with unsynced edits on the target side (use --force to overwrite)"
        ),
        "{s}"
    );
    assert!(!s.contains("Nothing to do"), "{s}");
    let out = w.run(&["pull", "-y"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert_eq!(w.read_repo(".f"), "repo\n");
    let out = w.run(&["apply", "-y", "--force"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_home(".f"), "repo\n");
}

#[test]
fn apply_yes_skips_files_with_unsynced_system_edits_unless_force() {
    let w = World::new();
    w.home_file(".f", "v1\n");
    assert_eq!(code(&w.run(&["add", "-y", ".f"])), 0);
    w.home_file(".f", "local edit\n"); // system drifted
    w.home_file(".g", "g1\n");
    assert_eq!(code(&w.run(&["add", "-y", ".g"])), 0);
    w.repo_file(".g", "g2\n"); // repo drifted only: safe to apply

    let out = w.run(&["apply", "-y"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert!(stdout(&out).contains("skipped 1 file"), "{}", stdout(&out));
    assert_eq!(
        w.read_home(".f"),
        "local edit\n",
        "edited file must be skipped"
    );
    assert_eq!(w.read_home(".g"), "g2\n");
    assert!(stdout(&out).contains("skipped"), "{}", stdout(&out));
    assert!(stdout(&out).contains("--force"), "{}", stdout(&out));

    w.repo_file(".f", "v2\n");
    let out = w.run(&["apply", "-y", "--force"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_home(".f"), "v2\n");
}

#[test]
fn apply_keeps_a_0600_system_file_at_0600() {
    let w = World::new();
    w.home_file(".secret-ish", "old\n");
    w.set_home_mode(".secret-ish", 0o600);
    w.repo_file(".secret-ish", "new\n");
    assert_eq!(code(&w.run(&["apply", "-y", "--force"])), 0);
    assert_eq!(w.read_home(".secret-ish"), "new\n");
    assert_eq!(w.home_mode(".secret-ish"), 0o600);
}

#[test]
fn apply_leaves_no_temp_files_behind() {
    let w = World::new();
    w.home_file(".f", "old\n").repo_file(".f", "new\n");
    w.run(&["apply", "-y"]);
    let names: Vec<_> = fs::read_dir(&w.home)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.contains("doti-tmp")), "{names:?}");
}

#[test]
fn apply_path_argument_limits_scope() {
    let w = World::new();
    w.home_file(".a", "1\n").repo_file(".a", "2\n");
    w.home_file(".b", "1\n").repo_file(".b", "2\n");
    assert_eq!(code(&w.run(&["apply", "-y", "--force", ".a"])), 0);
    assert_eq!(w.read_home(".a"), "2\n");
    assert_eq!(w.read_home(".b"), "1\n");
}

#[test]
fn apply_accepts_tilde_absolute_and_cwd_relative_paths() {
    let w = World::new();
    for f in [".a", ".b", ".config/c"] {
        w.home_file(f, "1\n").repo_file(f, "2\n");
    }
    assert_eq!(code(&w.run(&["apply", "-y", "--force", "~/.a"])), 0);
    assert_eq!(w.read_home(".a"), "2\n");
    let abs = w.home.join(".b").display().to_string();
    assert_eq!(code(&w.run(&["apply", "-y", "--force", &abs])), 0);
    assert_eq!(w.read_home(".b"), "2\n");
    let out = w
        .cmd_in(&w.home.join(".config"))
        .args(["apply", "-y", "--force", "c"])
        .output()
        .unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_home(".config/c"), "2\n");
}

#[test]
fn apply_directory_argument_covers_everything_beneath() {
    let w = World::new();
    w.home_file(".config/x/a", "1\n")
        .repo_file(".config/x/a", "2\n");
    w.home_file(".config/x/sub/b", "1\n")
        .repo_file(".config/x/sub/b", "2\n");
    w.home_file(".config/y", "1\n")
        .repo_file(".config/y", "2\n");
    assert_eq!(code(&w.run(&["apply", "-y", "--force", ".config/x"])), 0);
    assert_eq!(w.read_home(".config/x/a"), "2\n");
    assert_eq!(w.read_home(".config/x/sub/b"), "2\n");
    assert_eq!(w.read_home(".config/y"), "1\n");
}

#[test]
fn path_outside_home_is_usage_error_for_every_command() {
    let w = World::new();
    let outside = w.root.join("elsewhere");
    fs::write(&outside, "x").unwrap();
    let outside = outside.display().to_string();
    for cmd in ["apply", "pull", "add", "untrack", "diff"] {
        let out = w.run(&[cmd, "-y", &outside]);
        let out = if cmd == "diff" {
            w.run(&[cmd, &outside])
        } else {
            out
        };
        assert_eq!(code(&out), 2, "{cmd}: {}", stderr(&out));
        assert!(stderr(&out).starts_with("error:"), "{cmd}");
    }
}

#[test]
fn apply_refuses_to_write_through_a_system_symlink() {
    let w = World::new();
    let target = w.root.join("target");
    fs::write(&target, "precious\n").unwrap();
    symlink(&target, w.home.join(".link")).unwrap();
    w.repo_file(".link", "from repo\n");
    let out = w.run(&["apply", "-y"]);
    assert_eq!(fs::read_to_string(&target).unwrap(), "precious\n");
    assert!(
        fs::symlink_metadata(w.home.join(".link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(stdout(&out).contains("symlink"), "{}", stdout(&out));
}

#[test]
fn apply_explicit_untracked_path_fails_with_exit_1() {
    let w = World::new();
    let out = w.run(&["apply", "-y", ".nothing"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("not tracked"), "{}", stdout(&out));
}

#[test]
fn apply_with_nothing_to_do_is_success() {
    let w = World::new();
    let out = w.run(&["apply", "-y"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("Nothing to do"));
}

// ---- pull -------------------------------------------------------------------

#[test]
fn pull_dry_run_changes_nothing() {
    let w = World::new();
    w.home_file(".f", "sys\n").repo_file(".f", "repo\n");
    let out = w.run(&["pull", "--dry-run"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("system -> repo"));
    assert_eq!(w.read_repo(".f"), "repo\n");
}

#[test]
fn pull_without_yes_on_non_tty_refuses() {
    let w = World::new();
    w.home_file(".f", "sys\n").repo_file(".f", "repo\n");
    assert_eq!(code(&w.run(&["pull"])), 2);
    assert_eq!(w.read_repo(".f"), "repo\n");
}

#[test]
fn pull_yes_copies_system_into_repo_with_backup() {
    let w = World::new();
    w.home_file(".f", "sys\n").repo_file(".f", "repo\n");
    let out = w.run(&["pull", "-y", "--force"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_repo(".f"), "sys\n");
    assert_eq!(w.backup_batches().len(), 1);
    assert!(stdout(&out).contains("Pulled 1 file"));
}

#[test]
fn pull_yes_skips_files_with_unsynced_repo_edits_unless_force() {
    let w = World::new();
    w.home_file(".f", "v1\n");
    assert_eq!(code(&w.run(&["add", "-y", ".f"])), 0);
    w.repo_file(".f", "repo edit\n");
    w.home_file(".f", "v2\n");
    let out = w.run(&["pull", "-y"]);
    assert_eq!(code(&out), 1);
    assert_eq!(w.read_repo(".f"), "repo edit\n");
    assert!(stdout(&out).contains("skipped"));
    assert_eq!(code(&w.run(&["pull", "-y", "--force"])), 0);
    assert_eq!(w.read_repo(".f"), "v2\n");
}

#[test]
fn pull_warns_about_secrets_without_printing_them() {
    let w = World::new();
    w.home_file(".f", &format!("token = {SECRET}\n"))
        .repo_file(".f", "clean\n");
    let out = w.run(&["pull", "--dry-run"]);
    let (so, se) = (stdout(&out), stderr(&out));
    assert!(so.contains("possible secret"), "{so}");
    assert!(!so.contains(SECRET) && !se.contains(SECRET));
}

// ---- add --------------------------------------------------------------------

#[test]
fn add_single_file_copies_into_repo() {
    let w = World::new();
    w.home_file(".bashrc", "alias x=y\n");
    let out = w.run(&["add", ".bashrc"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_repo(".bashrc"), "alias x=y\n");
    assert!(w.home_exists(".bashrc"), "system file untouched");
    assert!(stdout(&out).contains("Added 1 file"));
    let s = stdout(&w.run(&["status", "--all"]));
    assert!(s.contains("=  ~/.bashrc"), "{s}");
}

#[test]
fn add_dry_run_changes_nothing() {
    let w = World::new();
    w.home_file(".bashrc", "x\n");
    let out = w.run(&["add", "--dry-run", ".bashrc"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("add") && stdout(&out).contains("~/.bashrc"));
    assert!(!w.repo_exists(".bashrc"));
}

#[test]
fn add_several_files_without_yes_on_non_tty_refuses() {
    let w = World::new();
    w.home_file(".a", "1").home_file(".b", "2");
    let out = w.run(&["add", ".a", ".b"]);
    assert_eq!(code(&out), 2);
    assert!(!w.repo_exists(".a") && !w.repo_exists(".b"));
    assert_eq!(code(&w.run(&["add", "-y", ".a", ".b"])), 0);
    assert!(w.repo_exists(".a") && w.repo_exists(".b"));
}

#[test]
fn add_directory_recurses() {
    let w = World::new();
    w.home_file(".config/app/a.toml", "1")
        .home_file(".config/app/sub/b.toml", "2");
    let out = w.run(&["add", "-y", ".config/app"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_repo(".config/app/a.toml"), "1");
    assert_eq!(w.read_repo(".config/app/sub/b.toml"), "2");
}

#[test]
fn add_secret_is_warned_and_never_printed() {
    let w = World::new();
    w.home_file(".envrc", &format!("export TOKEN={SECRET}\n"));
    let out = w.run(&["add", "--dry-run", ".envrc"]);
    let (so, se) = (stdout(&out), stderr(&out));
    assert!(so.contains("possible secret"), "{so}");
    assert!(!so.contains(SECRET) && !se.contains(SECRET));
    // A warning demands confirmation, so non-tty without -y is refused.
    assert_eq!(code(&w.run(&["add", ".envrc"])), 2);
    assert!(!w.repo_exists(".envrc"));
}

#[test]
fn add_does_not_overwrite_an_existing_repo_file() {
    let w = World::new();
    w.home_file(".f", "sys\n").repo_file(".f", "repo\n");
    let out = w.run(&["add", "-y", ".f"]);
    assert_eq!(code(&out), 1);
    assert_eq!(w.read_repo(".f"), "repo\n");
}

#[test]
fn add_missing_path_fails() {
    let w = World::new();
    let out = w.run(&["add", "-y", ".nope"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("does not exist"), "{}", stdout(&out));
}

#[test]
fn add_requires_a_path() {
    let w = World::new();
    assert_eq!(code(&w.run(&["add"])), 2);
}

#[test]
fn add_creates_sensitive_files_private() {
    let w = World::new();
    w.home_file(".ssh/config", "Host x\n");
    w.set_home_mode(".ssh/config", 0o644);
    assert_eq!(code(&w.run(&["add", "-y", ".ssh/config"])), 0);
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(w.repo.join("home/.ssh/config"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

// ---- untrack ----------------------------------------------------------------

#[test]
fn untrack_requires_yes_on_non_tty_and_changes_nothing_without() {
    let w = World::new();
    w.home_file(".f", "x").repo_file(".f", "x");
    assert_eq!(code(&w.run(&["untrack", ".f"])), 2);
    assert!(w.repo_exists(".f"));
}

#[test]
fn untrack_dry_run_changes_nothing() {
    let w = World::new();
    w.home_file(".f", "x").repo_file(".f", "x");
    let out = w.run(&["untrack", "--dry-run", ".f"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("remove from repo"));
    assert!(w.repo_exists(".f"));
}

#[test]
fn untrack_yes_removes_repo_file_keeps_system_file_and_backs_up() {
    let w = World::new();
    w.home_file(".config/app/f", "x")
        .repo_file(".config/app/f", "x");
    let out = w.run(&["untrack", "-y", ".config/app/f"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(!w.repo_exists(".config/app/f"));
    assert!(
        !w.repo.join("home/.config/app").exists(),
        "empty parents pruned"
    );
    assert!(w.repo.join("home").is_dir(), "repo home itself stays");
    assert_eq!(w.read_home(".config/app/f"), "x");
    assert_eq!(w.backup_batches().len(), 1);
    assert!(stdout(&out).contains("Untracked 1 file"));
}

#[test]
fn untrack_absent_file_warns_that_the_repo_holds_the_only_copy() {
    let w = World::new();
    w.repo_file(".only", "x");
    let out = w.run(&["untrack", "--dry-run", ".only"]);
    assert!(stdout(&out).contains("only copy"), "{}", stdout(&out));
}

#[test]
fn untrack_never_deletes_a_repo_file_the_system_path_resolves_to() {
    let w = World::new();
    w.repo_file(".config/x/f", "only copy\n");
    fs::create_dir_all(w.home.join(".config")).unwrap();
    symlink(w.repo.join("home/.config/x"), w.home.join(".config/x")).unwrap();
    let out = w.run(&["untrack", "-y", ".config/x/f"]);
    assert_ne!(code(&out), 0, "{}", stdout(&out));
    assert_eq!(w.read_repo(".config/x/f"), "only copy\n");
    assert!(
        stdout(&out).contains("points into the repo"),
        "{}",
        stdout(&out)
    );
    let st = w.run(&["status", "--all"]);
    assert!(
        stdout(&st).contains("points into the repo"),
        "{}",
        stdout(&st)
    );
}

#[test]
fn add_of_an_explicitly_named_ignored_directory_adds_its_files() {
    let w = World::new();
    w.home_file(".cache/app/data", "d\n")
        .home_file(".cache/app/node_modules/dep", "x\n");
    let out = w.run(&["add", "-y", ".cache"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    assert_eq!(w.read_repo(".cache/app/data"), "d\n");
    assert!(
        !w.repo_exists(".cache/app/node_modules/dep"),
        "deeper patterns apply"
    );
}

#[test]
fn add_of_a_directory_with_nothing_addable_is_not_a_silent_success() {
    let w = World::new();
    w.home_file("d/node_modules/x", "x\n");
    let out = w.run(&["add", "-y", "d"]);
    assert_eq!(code(&out), 1, "{}", stdout(&out));
    assert!(stdout(&out).contains("no files to add"), "{}", stdout(&out));
}
