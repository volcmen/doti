//! `undo` and `scan`.
mod common;

use common::*;
use std::fs;
use std::process::Command as StdCommand;

// ---- undo ---------------------------------------------------------------------

#[test]
fn undo_with_no_backups_fails_cleanly() {
    let w = World::new();
    let out = w.run(&["undo", "-y"]);
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).starts_with("error:"), "{}", stderr(&out));
    assert!(stderr(&out).contains("nothing to undo"), "{}", stderr(&out));
}

#[test]
fn undo_after_apply_restores_previous_system_content() {
    let w = World::new();
    w.home_file(".f", "original\n")
        .repo_file(".f", "from repo\n");
    assert_eq!(code(&w.run(&["apply", "-y", "--force"])), 0);
    assert_eq!(w.read_home(".f"), "from repo\n");
    let out = w.run(&["undo", "-y"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_home(".f"), "original\n");
    assert!(stdout(&out).contains("Reverted 1 file"), "{}", stdout(&out));
}

#[test]
fn undo_after_apply_removes_a_file_apply_created() {
    let w = World::new();
    w.repo_file(".fresh", "x\n");
    assert_eq!(code(&w.run(&["apply", "-y", "--force"])), 0);
    assert!(w.home_exists(".fresh"));
    assert_eq!(code(&w.run(&["undo", "-y"])), 0);
    assert!(!w.home_exists(".fresh"));
}

#[test]
fn undo_after_untrack_restores_repo_file() {
    let w = World::new();
    w.home_file(".f", "x\n").repo_file(".f", "x\n");
    assert_eq!(code(&w.run(&["untrack", "-y", ".f"])), 0);
    assert!(!w.repo_exists(".f"));
    assert_eq!(code(&w.run(&["undo", "-y"])), 0);
    assert_eq!(w.read_repo(".f"), "x\n");
}

#[test]
fn undo_dry_run_lists_items_and_changes_nothing() {
    let w = World::new();
    w.home_file(".f", "original\n")
        .repo_file(".f", "from repo\n");
    w.run(&["apply", "-y", "--force"]);
    let out = w.run(&["undo", "--dry-run"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let s = stdout(&out);
    assert!(s.contains("restore") && s.contains("~/.f"), "{s}");
    assert_eq!(w.read_home(".f"), "from repo\n");
    // The batch is still pending afterwards.
    assert_eq!(code(&w.run(&["undo", "-y"])), 0);
    assert_eq!(w.read_home(".f"), "original\n");
}

#[test]
fn undo_without_yes_on_non_tty_refuses() {
    let w = World::new();
    w.home_file(".f", "original\n")
        .repo_file(".f", "from repo\n");
    w.run(&["apply", "-y", "--force"]);
    assert_eq!(code(&w.run(&["undo"])), 2);
    assert_eq!(w.read_home(".f"), "from repo\n");
}

#[test]
fn undo_twice_walks_back_one_batch_each() {
    let w = World::new();
    w.home_file(".f", "v0\n").repo_file(".f", "v1\n");
    w.run(&["apply", "-y", "--force"]);
    w.repo_file(".f", "v2\n");
    w.run(&["apply", "-y", "--force"]);
    assert_eq!(w.read_home(".f"), "v2\n");
    assert_eq!(code(&w.run(&["undo", "-y"])), 0);
    assert_eq!(w.read_home(".f"), "v1\n");
    assert_eq!(code(&w.run(&["undo", "-y"])), 0);
    assert_eq!(w.read_home(".f"), "v0\n");
    assert_eq!(code(&w.run(&["undo", "-y"])), 1, "nothing left to undo");
}

#[test]
fn undo_skips_files_changed_since_the_batch() {
    let w = World::new();
    w.home_file(".f", "original\n")
        .repo_file(".f", "from repo\n");
    w.run(&["apply", "-y", "--force"]);
    w.home_file(".f", "edited afterwards\n");
    let out = w.run(&["undo", "-y"]);
    assert_eq!(
        w.read_home(".f"),
        "edited afterwards\n",
        "never destroy newer edits"
    );
    assert!(stdout(&out).contains("changed since"), "{}", stdout(&out));
    assert_eq!(code(&out), 1, "an undo that reverted nothing is a failure");
    assert!(
        stdout(&out).contains("Nothing was reverted"),
        "{}",
        stdout(&out)
    );
    assert!(!stdout(&out).contains("marked undone"), "{}", stdout(&out));
    // the batch was not consumed: it can be undone once the edit is gone
    assert_eq!(w.backup_batches().len(), 1);
    w.home_file(".f", "from repo\n");
    let out = w.run(&["undo", "-y"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(w.read_home(".f"), "original\n");
}

#[test]
fn undo_from_another_repo_does_not_see_this_repos_batches() {
    let w = World::new();
    w.home_file(".f", "original\n")
        .repo_file(".f", "from repo\n");
    w.run(&["apply", "-y", "--force"]);
    let other = w.extra_repo("other");
    let out = w.run(&["--repo", &other.display().to_string(), "undo", "-y"]);
    assert_eq!(code(&out), 1);
    assert_eq!(w.read_home(".f"), "from repo\n");
}

// ---- scan ---------------------------------------------------------------------

fn git_init(path: &std::path::Path) -> bool {
    StdCommand::new("git")
        .args(["init", "-q"])
        .arg(path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
fn h2_scan_reports_findings_exit_1_and_never_prints_the_secret() {
    let w = World::new();
    w.repo_file(
        ".config/tool/env",
        &format!("export GITHUB_TOKEN={SECRET}\n"),
    );
    let out = w.run(&["scan"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    let (so, se) = (stdout(&out), stderr(&out));
    assert!(
        so.contains(".config/tool/env:1:"),
        "path:line:col expected in:\n{so}"
    );
    assert!(
        !so.contains(SECRET) && !se.contains(SECRET),
        "secret leaked"
    );
    assert!(
        !so.contains(&SECRET[4..]) && !se.contains(&SECRET[4..]),
        "secret body leaked"
    );
    assert!(so.contains("1 potential secret"), "{so}");
}

#[test]
fn scan_clean_repo_exits_0() {
    let w = World::new();
    w.repo_file(".bashrc", "alias ll='ls -l'\n");
    let out = w.run(&["scan"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains("No secrets found"));
}

#[test]
fn h3_scan_survives_non_ascii_content_and_file_names() {
    let w = World::new();
    w.repo_file(
        ".config/café/ключ.txt",
        &format!("# ünïcödé — 日本語の行 «»\nпароль = 'x'\nexport T=\"{SECRET}\" # 日本語\n"),
    );
    let out = w.run(&["scan"]);
    assert_eq!(code(&out), 1, "no panic (101) expected: {}", stderr(&out));
    let (so, se) = (stdout(&out), stderr(&out));
    assert!(so.contains("café/ключ.txt:3:"), "{so}");
    assert!(!se.contains("panicked"), "{se}");
    assert!(!so.contains(SECRET) && !se.contains(SECRET));
}

#[test]
fn h4_scan_catches_unquoted_generic_assignment_and_skips_known_false_positives() {
    let w = World::new();
    w.repo_file(".muttrc", "set imap_pass=\"Xk29vLq0pZr81mNw\"\n");
    w.repo_file(
        ".fine",
        "\"password-store\": \"gnome-libsecret\"\ncredential.helper=osxkeychain\ntokenizer = \"cl100k_base\"\n",
    );
    let out = w.run(&["scan"]);
    assert_eq!(code(&out), 1);
    let so = stdout(&out);
    assert!(so.contains(".muttrc:1:"), "{so}");
    assert!(!so.contains(".fine"), "{so}");
    assert!(!so.contains("Xk29vLq0pZr81mNw"), "{so}");
}

#[test]
fn scan_skips_binary_files_and_says_so() {
    let w = World::new();
    fs::write(w.repo.join("home/blob"), [0u8, 1, 2, 0, 3]).unwrap();
    w.repo_file(".ok", "x\n");
    let out = w.run(&["scan"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("1 binary"), "{}", stdout(&out));
}

#[test]
fn scan_honours_allow_list_from_config() {
    let w = World::new();
    w.repo_file(".env", &format!("T={SECRET}\n"));
    assert_eq!(code(&w.run(&["scan"])), 1);
    let repo = w.repo.display().to_string();
    fs::write(
        w.config_path(),
        format!("[repo]\npath = {repo:?}\n\n[[secrets.allow]]\npath = \"**/.env\"\nrule = \"*\"\n"),
    )
    .unwrap();
    let out = w.run(&["scan"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
}

#[test]
fn scan_inside_a_real_git_repo_ignores_gitignored_files() {
    let w = World::new();
    fs::remove_dir_all(w.repo.join(".git")).unwrap();
    if !git_init(&w.repo) {
        eprintln!("git unavailable; skipping");
        return;
    }
    fs::write(w.repo.join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(w.repo.join("ignored.txt"), format!("T={SECRET}\n")).unwrap();
    w.repo_file(".f", "clean\n");
    let out = w.run(&["scan"]);
    assert_eq!(code(&out), 0, "{}{}", stdout(&out), stderr(&out));
    fs::write(w.repo.join("home/.g"), format!("T={SECRET}\n")).unwrap();
    assert_eq!(code(&w.run(&["scan"])), 1);
}

#[test]
fn scan_without_a_repo_is_usage_error() {
    let w = World::bare();
    assert_eq!(code(&w.cmd_in(&w.root).arg("scan").output().unwrap()), 2);
}
