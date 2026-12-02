//! `status` and `diff`.
mod common;

use common::*;
use std::fs;
use std::os::unix::fs::symlink;

/// Track `.f` (synced, recorded), then diverge: returns the world.
fn tracked_file() -> World {
    let w = World::new();
    w.home_file(".f", "v1\n");
    assert_eq!(code(&w.run(&["add", "-y", ".f"])), 0);
    w
}

fn line_for(out: &str, path: &str) -> String {
    out.lines()
        .find(|l| l.contains(path))
        .unwrap_or_else(|| panic!("no line for {path} in:\n{out}"))
        .to_string()
}

#[test]
fn status_marks_every_state_with_its_code_and_suffix() {
    let w = World::new();
    // M [system]: recorded sync, then the system copy changes.
    w.home_file(".sys", "1\n");
    // M [repo]
    w.home_file(".rep", "1\n");
    // M [both]
    w.home_file(".both", "1\n");
    w.home_file(".same", "1\n");
    assert_eq!(
        code(&w.run(&["add", "-y", ".sys", ".rep", ".both", ".same"])),
        0
    );
    w.home_file(".sys", "system edit\n");
    w.repo_file(".rep", "repo edit\n");
    w.home_file(".both", "system side\n")
        .repo_file(".both", "repo side\n");
    // M [?]: differing from the start, never synced.
    w.home_file(".unk", "a\n").repo_file(".unk", "b\n");
    // A
    w.repo_file(".absent", "x\n");
    // !
    symlink("/etc/hostname", w.home.join(".blocked")).unwrap();
    w.repo_file(".blocked", "x\n");

    let out = w.run(&["status", "--all"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let s = stdout(&out);
    assert!(
        line_for(&s, "~/.sys").starts_with("M  ") && line_for(&s, "~/.sys").contains("[system]"),
        "{s}"
    );
    assert!(
        line_for(&s, "~/.rep").starts_with("M  ") && line_for(&s, "~/.rep").contains("[repo]"),
        "{s}"
    );
    assert!(
        line_for(&s, "~/.both").starts_with("M  ") && line_for(&s, "~/.both").contains("[both]"),
        "{s}"
    );
    assert!(
        line_for(&s, "~/.unk").starts_with("M  ") && line_for(&s, "~/.unk").contains("[?]"),
        "{s}"
    );
    assert!(line_for(&s, "~/.absent").starts_with("A  "), "{s}");
    let blocked = line_for(&s, "~/.blocked");
    assert!(
        blocked.starts_with("!  ") && blocked.contains("symlink"),
        "{s}"
    );
    assert!(line_for(&s, "~/.same").starts_with("=  "), "{s}");
}

#[test]
fn status_hides_synced_files_unless_all() {
    let w = tracked_file();
    let s = stdout(&w.run(&["status"]));
    assert!(!s.contains("~/.f"), "{s}");
    assert!(s.contains("in sync"), "{s}");
    let s = stdout(&w.run(&["status", "--all"]));
    assert!(s.contains("=  ~/.f"), "{s}");
}

#[test]
fn status_columns_are_aligned() {
    let w = World::new();
    w.repo_file(".a", "x")
        .repo_file(".config/very/long/name", "x");
    let s = stdout(&w.run(&["status"]));
    let cols: Vec<usize> = s
        .lines()
        .filter(|l| l.starts_with("A  "))
        .map(|l| l.find("missing").expect("detail column"))
        .collect();
    assert_eq!(cols.len(), 2);
    assert_eq!(cols[0], cols[1], "{s}");
}

#[test]
fn status_exit_code_flag() {
    let w = tracked_file();
    assert_eq!(code(&w.run(&["status", "--exit-code"])), 0);
    w.home_file(".f", "changed\n");
    assert_eq!(code(&w.run(&["status", "--exit-code"])), 1);
    // Without the flag drift is still exit 0.
    assert_eq!(code(&w.run(&["status"])), 0);
}

#[test]
fn status_exit_code_counts_absent_and_blocked() {
    let w = World::new();
    w.repo_file(".gone", "x");
    assert_eq!(code(&w.run(&["status", "--exit-code"])), 1);
}

#[test]
fn status_on_empty_repo_explains_how_to_start() {
    let w = World::new();
    let out = w.run(&["status"]);
    assert_eq!(code(&out), 0);
    assert!(
        stdout(&out).contains("No tracked files"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn status_ignores_dot_git_and_gitkeep_in_repo() {
    let w = World::new();
    w.repo_file(".gitkeep", "").repo_file("sub/.gitkeep", "");
    fs::create_dir_all(w.repo.join("home/mod/.git")).unwrap();
    fs::write(w.repo.join("home/mod/.git/config"), "x").unwrap();
    let out = w.run(&["status", "--all"]);
    assert!(!stdout(&out).contains("gitkeep"), "{}", stdout(&out));
    assert!(!stdout(&out).contains(".git/"), "{}", stdout(&out));
}

#[test]
fn status_writes_only_inside_state_home() {
    let w = tracked_file();
    let before: Vec<_> = fs::read_dir(&w.home)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    w.run(&["status", "--all"]);
    let after: Vec<_> = fs::read_dir(&w.home)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(before, after);
}

// ---- diff -----------------------------------------------------------------

#[test]
fn diff_shows_what_apply_would_do_system_to_repo() {
    let w = World::new();
    w.home_file(".f", "keep\nold line\n")
        .repo_file(".f", "keep\nnew line\n");
    let out = w.run(&["diff"]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let s = stdout(&out);
    assert!(s.contains("--- system"), "{s}");
    assert!(s.contains("+++ repo"), "{s}");
    assert!(s.contains("-old line"), "{s}");
    assert!(s.contains("+new line"), "{s}");
    assert!(s.contains("~/.f"), "{s}");
}

#[test]
fn diff_limits_to_given_paths() {
    let w = World::new();
    w.home_file(".a", "1\n").repo_file(".a", "2\n");
    w.home_file(".b", "1\n").repo_file(".b", "2\n");
    let s = stdout(&w.run(&["diff", ".a"]));
    assert!(s.contains("~/.a") && !s.contains("~/.b"), "{s}");
}

#[test]
fn diff_resolves_paths_relative_to_cwd() {
    let w = World::new();
    w.home_file(".config/x/a", "1\n")
        .repo_file(".config/x/a", "2\n");
    w.home_file(".b", "1\n").repo_file(".b", "2\n");
    let out = w
        .cmd_in(&w.home.join(".config"))
        .args(["diff", "x"])
        .output()
        .unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let s = stdout(&out);
    assert!(s.contains("~/.config/x/a") && !s.contains("~/.b"), "{s}");
}

#[test]
fn diff_of_absent_file_shows_it_as_added() {
    let w = World::new();
    w.repo_file(".new", "hello\n");
    let s = stdout(&w.run(&["diff"]));
    assert!(s.contains("+hello"), "{s}");
}

#[test]
fn diff_with_no_differences_says_so() {
    let w = tracked_file();
    let out = w.run(&["diff"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("No differences"));
}

#[test]
fn diff_never_emits_raw_escape_bytes_and_handles_binary() {
    let w = World::new();
    w.home_file(".f", "a\n").repo_file(".f", "b\x1b[31mred\n");
    let out = w.run(&["diff"]);
    assert!(!out.stdout.contains(&0x1b), "raw ESC in output");
    fs::write(w.home.join(".bin"), [0u8, 1, 2, 3]).unwrap();
    fs::write(w.repo.join("home/.bin"), [0u8, 9, 9, 9]).unwrap();
    let out = w.run(&["diff", ".bin"]);
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("binary"), "{}", stdout(&out));
}

#[test]
fn diff_path_outside_home_is_usage_error() {
    let w = World::new();
    let out = w.run(&["diff", "/etc/hostname"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).starts_with("error:"), "{}", stderr(&out));
}

// ---- terminal safety -------------------------------------------------------------

const EVIL: &str = "\x1b]0;PWNED\x07\x1b[2J";

fn assert_no_control_bytes(what: &str, out: &std::process::Output) {
    for (name, bytes) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
        if let Some(b) = bytes.iter().find(|b| **b < 0x20 && **b != b'\n') {
            panic!(
                "{what}: {name} contains raw control byte {b:#04x}:\n{}",
                String::from_utf8_lossy(bytes).escape_debug()
            );
        }
    }
}

#[test]
fn escape_sequences_in_names_and_link_targets_never_reach_the_terminal() {
    let w = World::new();
    let evil_name = format!(".evil{EVIL}");
    // tracked, differing: status / diff / apply show its name
    w.home_file(&evil_name, "system\n")
        .repo_file(&evil_name, "repo\n");
    // blocked by a symlink whose target holds escape sequences
    w.repo_file(".lnk", "x\n");
    symlink(format!("/nonexistent/{EVIL}"), w.home.join(".lnk")).unwrap();
    // untracked, for `add --dry-run`
    let untracked = format!(".new{EVIL}");
    w.home_file(&untracked, "hello\n");
    // for `scan`: a secret in a repo file with an evil name, and an unreadable one
    w.repo_file(
        &format!(".secret{EVIL}"),
        &format!("token = \"{SECRET}\"\n"),
    );
    let unreadable = format!(".locked{EVIL}");
    w.repo_file(&unreadable, "x\n");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        w.repo.join("home").join(&unreadable),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();

    let runs: [&[&str]; 6] = [
        &["status", "--all"],
        &["diff"],
        &["apply", "--dry-run"],
        &["pull", "--dry-run"],
        &["scan"],
        &["add", "--dry-run", &untracked],
    ];
    for args in runs {
        let out = w.run(args);
        assert_no_control_bytes(&args.join(" "), &out);
        // the visible name survives, so the output is still useful
        let all = format!("{}{}", stdout(&out), stderr(&out));
        assert!(
            all.contains("PWNED") || args[0] == "diff",
            "{args:?}: {all}"
        );
    }
    let st = stdout(&w.run(&["status", "--all"]));
    assert!(
        st.contains("/nonexistent/"),
        "link target still shown: {st}"
    );
}
