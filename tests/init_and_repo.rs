//! `init`, repo resolution precedence, `--version`, completions, bare `doti`.
mod common;

use common::*;
use predicates::prelude::*;
use std::fs;

#[test]
fn version_flag_prints_crate_version() {
    let w = World::bare();
    w.cmd()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn help_lists_every_command() {
    let w = World::bare();
    let out = w.run(&["--help"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    for c in [
        "init",
        "status",
        "diff",
        "apply",
        "pull",
        "add",
        "untrack",
        "undo",
        "scan",
        "completions",
    ] {
        assert!(text.contains(c), "help lacks {c}:\n{text}");
    }
}

#[test]
fn unknown_command_is_usage_error() {
    let w = World::bare();
    assert_eq!(code(&w.run(&["frobnicate"])), 2);
}

#[test]
fn bare_doti_without_a_terminal_exits_2_pointing_at_status() {
    let w = World::new();
    let out = w.cmd().output().expect("run");
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("doti status"), "{}", stderr(&out));
    assert!(stdout(&out).is_empty());
}

#[test]
fn completions_bash_prints_a_script() {
    let w = World::bare();
    let out = w.run(&["completions", "bash"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert!(text.contains("doti"));
    assert!(text.len() > 200);
}

#[test]
fn completions_unknown_shell_is_usage_error() {
    let w = World::bare();
    assert_eq!(code(&w.run(&["completions", "tcsh9"])), 2);
}

// ---- init (audit H7) ------------------------------------------------------

#[test]
fn h7_init_stores_absolute_canonical_path_for_relative_argument() {
    let w = World::bare();
    fs::create_dir_all(w.home.join("dots")).unwrap();
    let out = w.cmd().args(["init", "dots"]).output().unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let config = fs::read_to_string(w.config_path()).unwrap();
    // `~/dots` or the absolute path, never the bare relative `dots`.
    assert!(
        config.contains("path = \"~/dots\"")
            || config.contains(&w.home.join("dots").display().to_string()),
        "{config}"
    );
    assert!(!config.contains("path = \"dots\""), "{config}");
    assert!(w.home.join("dots/home").is_dir(), "home/ is created");
}

#[test]
fn init_makes_following_commands_work_from_anywhere() {
    let w = World::bare();
    let out = w.run(&["init", &w.repo.display().to_string()]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    w.repo_file(".bashrc", "x");
    let out = w.cmd_in(&w.root).args(["status"]).output().unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains("~/.bashrc"), "{}", stdout(&out));
}

#[test]
fn init_expands_tilde() {
    let w = World::bare();
    fs::create_dir_all(w.home.join("dotfiles")).unwrap();
    assert_eq!(code(&w.run(&["init", "~/dotfiles"])), 0);
    assert!(w.home.join("dotfiles/home").is_dir());
}

#[test]
fn init_missing_directory_is_usage_error() {
    let w = World::bare();
    let out = w.run(&["init", "does-not-exist"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).starts_with("error:"), "{}", stderr(&out));
    assert!(!w.config_path().exists());
}

#[test]
fn init_without_path_and_without_terminal_is_usage_error() {
    let w = World::bare();
    let out = w.run(&["init"]);
    assert_eq!(code(&out), 2);
    assert!(!w.config_path().exists());
}

#[test]
fn init_does_not_overwrite_existing_config_without_yes_on_non_tty() {
    let w = World::new();
    let before = fs::read_to_string(w.config_path()).unwrap();
    let other = w.extra_repo("other");
    let out = w.run(&["init", &other.display().to_string()]);
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert_eq!(fs::read_to_string(w.config_path()).unwrap(), before);
}

#[test]
fn init_yes_overwrites_existing_config() {
    let w = World::new();
    let other = w.extra_repo("other");
    let out = w.run(&["init", "--yes", &other.display().to_string()]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let config = fs::read_to_string(w.config_path()).unwrap();
    assert!(config.contains("other"), "{config}");
}

// ---- repo resolution (audit M6) ------------------------------------------

/// Three repos, each with one distinguishing tracked file.
fn three_repos(w: &World) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let cfg = w.extra_repo("cfg-repo");
    let env = w.extra_repo("env-repo");
    let flag = w.extra_repo("flag-repo");
    for (r, name) in [
        (&cfg, ".from-config"),
        (&env, ".from-env"),
        (&flag, ".from-flag"),
    ] {
        fs::write(r.join("home").join(name), "x").unwrap();
    }
    w.write_config(&cfg);
    (cfg, env, flag)
}

#[test]
fn m6_flag_beats_env_beats_config() {
    let w = World::bare();
    let (_cfg, env, flag) = three_repos(&w);

    let out = w.run(&["status", "--all"]);
    assert!(stdout(&out).contains(".from-config"), "{}", stdout(&out));

    let out = w
        .cmd()
        .env("DOTI_REPO", &env)
        .args(["status", "--all"])
        .output()
        .unwrap();
    assert!(stdout(&out).contains(".from-env"), "{}", stdout(&out));

    let out = w
        .cmd()
        .env("DOTI_REPO", &env)
        .args(["--repo", &flag.display().to_string(), "status", "--all"])
        .output()
        .unwrap();
    assert!(stdout(&out).contains(".from-flag"), "{}", stdout(&out));
}

#[test]
fn m6_repo_flag_is_global_and_works_after_the_subcommand() {
    let w = World::bare();
    let (_cfg, _env, flag) = three_repos(&w);
    let out = w.run(&["status", "--all", "--repo", &flag.display().to_string()]);
    assert!(stdout(&out).contains(".from-flag"), "{}", stdout(&out));
}

#[test]
fn m6_config_beats_cwd_detection() {
    let w = World::bare();
    let (_cfg, _env, _flag) = three_repos(&w);
    let cwd_repo = w.extra_repo("cwd-repo");
    fs::write(cwd_repo.join("home/.from-cwd"), "x").unwrap();
    let out = w
        .cmd_in(&cwd_repo)
        .args(["status", "--all"])
        .output()
        .unwrap();
    assert!(stdout(&out).contains(".from-config"), "{}", stdout(&out));
}

#[test]
fn m6_cwd_detection_is_the_last_resort() {
    let w = World::bare();
    let cwd_repo = w.extra_repo("cwd-repo");
    fs::create_dir_all(cwd_repo.join("sub/dir")).unwrap();
    fs::write(cwd_repo.join("home/.from-cwd"), "x").unwrap();
    let out = w
        .cmd_in(&cwd_repo.join("sub/dir"))
        .args(["status", "--all"])
        .output()
        .unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(stdout(&out).contains(".from-cwd"), "{}", stdout(&out));
}

#[test]
fn no_repo_anywhere_is_usage_error_with_init_hint() {
    let w = World::bare();
    let out = w.cmd_in(&w.root).args(["status"]).output().unwrap();
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("doti init"), "{}", stderr(&out));
}

#[test]
fn missing_repo_directory_is_usage_error() {
    let w = World::bare();
    let out = w.run(&["--repo", "/definitely/not/here", "status"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).starts_with("error:"));
}

#[test]
fn broken_config_is_usage_error_naming_the_key() {
    let w = World::bare();
    fs::create_dir_all(w.config_path().parent().unwrap()).unwrap();
    fs::write(w.config_path(), "bogus_key = 1\n").unwrap();
    let out = w.run(&["status"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("bogus_key"), "{}", stderr(&out));
}
