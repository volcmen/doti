//! `insta` snapshots of rendered `TestBackend` buffers. Every snapshot is the
//! screen text followed by the styled runs (selection, colours, dimming), built
//! from real temp-dir worlds through the same worker code the UI uses.

use crossterm::event::KeyCode;

use super::state::{Busy, Level, Phase};
use super::testkit::*;
use super::theme::Theme;
use super::update::Msg;
use crate::testsupport::Fixture;

const KITTY: &str = "font_family JetBrains Mono\nfont_size 11\nbackground #101010\nforeground #d0d0d0\ncursor_blink_interval 0.5\nscrollback_lines 5000\nenable_audio_bell no\nwindow_padding_width 8\nconfirm_os_window_close 0\n";

fn both(fx: Fixture, rel: &str, content: &str) -> Fixture {
    fx.repo(rel, content).system(rel, content)
}

fn scene() -> Harness {
    let mut fx = Fixture::new();
    fx = both(fx, ".bashrc", "export EDITOR=nvim\nalias ll='ls -l'\n");
    fx = both(
        fx,
        ".gitconfig",
        "[user]\n\tname = Ada\n\temail = ada@example.org\n",
    );
    fx = both(fx, ".config/kitty/kitty.conf", KITTY);
    fx = both(fx, ".config/kitty/themes/dark.conf", "background #000000\n");
    fx = both(fx, ".config/nvim/init.lua", "vim.opt.number = true\n");
    fx = both(fx, ".config/nvim/lua/plugins.lua", "return {}\n");
    fx = both(fx, ".config/git/config", "[pull]\n\trebase = true\n");
    fx = both(fx, ".config/git-cliff/cliff.toml", "[changelog]\n");
    fx = fx
        .repo(".zshrc", "setopt autocd\n")
        .repo(".ssh/config", "Host *\n  ForwardAgent no\n")
        .symlink(".ssh/config", "../elsewhere")
        .system(".profile", "export PATH=$HOME/bin:$PATH\n")
        .system(".inputrc", "set bell-style none\n")
        .system(".config/htop/htoprc", "hide_kernel_threads=1\n")
        .system(".config/fish/config.fish", "set -g fish_greeting\n")
        .system(
            ".config/fish/functions/ll.fish",
            "function ll\n  ls -l $argv\nend\n",
        )
        .system(".local/share/applications/x.desktop", "[Desktop Entry]\n")
        .system("Documents/note.txt", "hello\n");
    let mut h = Harness::new(fx);
    h.write_system(
        ".config/kitty/kitty.conf",
        &KITTY
            .replace("font_size 11", "font_size 13")
            .replace("background #101010\n", "")
            .replace("5000", "10000"),
    );
    h.write_repo(
        ".config/nvim/init.lua",
        "vim.opt.number = true\nvim.opt.relativenumber = true\n",
    );
    h.rescan();
    h.select(".config/kitty/kitty.conf");
    h
}

/// Batch ids carry a timestamp; everything else in a screen is deterministic.
fn normalise(s: String) -> String {
    let re = regex::Regex::new(r"\d{8}-\d{6}-\d{3}").expect("regex");
    re.replace_all(&s, "<batch-id>").into_owned()
}

fn dump(h: &Harness, w: u16, hgt: u16) -> String {
    normalise(buffer_dump(&h.render(w, hgt, Theme::new(true, false))))
}

#[test]
fn tracked_wide_with_diff() {
    insta::assert_snapshot!(dump(&scene(), 120, 30));
}

#[test]
fn tracked_narrow_stacked() {
    insta::assert_snapshot!(dump(&scene(), 80, 24));
}

#[test]
fn tracked_collapsed_marked_and_scrolled_selection() {
    let mut h = scene();
    h.select(".config/nvim");
    h.key('h');
    h.select(".config/kitty/themes/dark.conf");
    h.key(' ');
    h.select(".zshrc");
    h.key(' ');
    h.select(".ssh");
    insta::assert_snapshot!(dump(&h, 120, 30));
}

#[test]
fn repo_changed_diff_and_directory_summary() {
    let mut h = scene();
    h.select(".config/nvim/init.lua");
    let a = dump(&h, 120, 18);
    h.select(".config/nvim");
    let b = dump(&h, 120, 18);
    insta::assert_snapshot!(format!("{a}\n=====\n{b}"));
}

#[test]
fn changed_only() {
    let mut h = scene();
    h.key('c');
    insta::assert_snapshot!(dump(&h, 120, 22));
}

#[test]
fn blocked_and_absent_previews() {
    let mut h = scene();
    h.select(".ssh/config");
    let a = dump(&h, 100, 16);
    h.select(".zshrc");
    let b = dump(&h, 100, 16);
    insta::assert_snapshot!(format!("{a}\n=====\n{b}"));
}

#[test]
fn text_preview_with_tabs_and_line_numbers() {
    let mut h = scene();
    h.select(".gitconfig");
    insta::assert_snapshot!(dump(&h, 120, 16));
}

#[test]
fn untracked_tab_expanded_marked() {
    let mut h = scene();
    h.key('2');
    h.select(".config");
    h.key('l');
    h.select(".config/fish");
    h.key('l');
    h.select(".config/fish/config.fish");
    h.key(' ');
    h.select(".inputrc");
    insta::assert_snapshot!(dump(&h, 120, 30));
}

#[test]
fn untracked_all_entries_and_symlink() {
    let mut h = Harness::new(
        Fixture::new()
            .system(".profile", "x\n")
            .system("Documents/note.txt", "hello\n")
            .system("notes.md", "# notes\n")
            .symlink(".vimrc", "elsewhere"),
    );
    h.key('2');
    h.key('.');
    h.select(".vimrc");
    insta::assert_snapshot!(dump(&h, 100, 18));
}

#[test]
fn diff_preview_full_screen() {
    let mut h = scene();
    h.key('z');
    insta::assert_snapshot!(dump(&h, 100, 24));
}

#[test]
fn long_lines_scroll_sideways_with_a_scrollbar() {
    let long: String = (1..=60)
        .map(|i| format!("line {i:02} {}\n", "0123456789 ".repeat(12)))
        .collect();
    let mut h = Harness::new(
        Fixture::new()
            .repo("long.txt", &long)
            .system("long.txt", &long),
    );
    for _ in 0..3 {
        h.key('J');
    }
    for _ in 0..3 {
        h.key('L');
    }
    insta::assert_snapshot!(dump(&h, 100, 16));
}

#[test]
fn confirm_dialog_with_warnings() {
    let mut fx = Fixture::new();
    fx = both(
        fx,
        ".aws/credentials",
        concat!("[default]\naws_access_key_id = AKIA", "Q7XJ2K9LM4NP8RST\n"),
    );
    fx = both(fx, ".bashrc", "export A=1\n");
    fx = both(fx, ".config/git/config", "[pull]\n\trebase = false\n");
    fx = fx.repo(".zshrc", "setopt autocd\n");
    let mut h = Harness::new(fx);
    h.write_system(
        ".aws/credentials",
        concat!(
            "[default]\naws_access_key_id = AKIA",
            "Q7XJ2K9LM4NP8RST\nregion = eu\n"
        ),
    );
    h.write_repo(
        ".aws/credentials",
        concat!("[default]\naws_access_key_id = AKIA", "OLDOLDOLDOLD0000\n"),
    );
    h.write_repo(".bashrc", "export A=2\n");
    h.write_system(".config/git/config", "[pull]\n\trebase = true\n");
    h.rescan();
    h.key('*');
    h.key('p');
    insta::assert_snapshot!(dump(&h, 120, 30));
}

#[test]
fn confirm_dialog_focus_on_confirm_and_scrolling_list() {
    let mut fx = Fixture::new();
    for i in 0..14 {
        fx = fx
            .repo(&format!(".config/app/f{i:02}"), "new\n")
            .system(&format!(".config/app/f{i:02}"), "old\n");
    }
    let mut h = Harness::new(fx);
    h.select(".config");
    h.key('a');
    h.code(KeyCode::Tab);
    h.key('j');
    h.key('j');
    insta::assert_snapshot!(dump(&h, 100, 20));
}

#[test]
fn confirm_untrack() {
    let mut h = scene();
    h.select(".zshrc");
    h.key('d');
    insta::assert_snapshot!(dump(&h, 100, 20));
}

#[test]
fn action_menu() {
    let mut h = scene();
    h.select(".config/git/config");
    h.code(KeyCode::Enter);
    insta::assert_snapshot!(dump(&h, 100, 20));
}

#[test]
fn action_menu_with_marks() {
    let mut h = scene();
    h.key('*');
    h.code(KeyCode::Enter);
    h.key('j');
    insta::assert_snapshot!(dump(&h, 100, 20));
}

#[test]
fn undo_dialog() {
    let mut h = scene();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    h.key('y');
    h.msg(Msg::Tick(500)); // past the post-operation action lock
    h.key('u');
    insta::assert_snapshot!(dump(&h, 100, 20));
}

#[test]
fn result_dialog_lists_skipped_files() {
    let mut h = scene();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    h.write_system(
        ".config/kitty/kitty.conf",
        "changed behind our back, much longer than before\n",
    );
    h.key('y');
    insta::assert_snapshot!(dump(&h, 100, 20));
}

#[test]
fn help_overlay() {
    let mut h = scene();
    h.key('?');
    insta::assert_snapshot!(dump(&h, 120, 40));
}

#[test]
fn help_overlay_scrolled_in_a_small_terminal() {
    let mut h = scene();
    h.key('?');
    for _ in 0..6 {
        h.key('j');
    }
    insta::assert_snapshot!(dump(&h, 80, 24));
}

#[test]
fn filter_being_typed() {
    let mut h = scene();
    h.keys("/git");
    insta::assert_snapshot!(dump(&h, 120, 24));
}

#[test]
fn filter_kept_and_empty_result() {
    let mut h = scene();
    h.keys("/nvim");
    h.code(KeyCode::Enter);
    let a = dump(&h, 100, 14);
    h.keys("/zzz");
    h.code(KeyCode::Enter);
    let b = dump(&h, 100, 14);
    insta::assert_snapshot!(format!("{a}\n=====\n{b}"));
}

#[test]
fn empty_states() {
    let tracked = Harness::new(Fixture::new());
    let mut untracked = Harness::new(Fixture::new());
    untracked.key('2');
    let mut synced = Harness::new(both(Fixture::new(), ".bashrc", "x\n"));
    synced.key('c');
    insta::assert_snapshot!(format!(
        "{}\n=====\n{}\n=====\n{}",
        dump(&tracked, 100, 12),
        dump(&untracked, 100, 12),
        dump(&synced, 100, 12)
    ));
}

#[test]
fn too_small_terminal() {
    let h = scene();
    insta::assert_snapshot!(format!("{}\n=====\n{}", dump(&h, 39, 12), dump(&h, 60, 9)));
}

#[test]
fn smallest_supported_terminal() {
    insta::assert_snapshot!(dump(&scene(), 40, 10));
}

#[test]
fn busy_spinner_notices_and_finishing() {
    let mut h = scene();
    h.state.busy = Some(Busy {
        phase: Phase::Planning,
        label: "planning".into(),
    });
    let a = dump(&h, 100, 6 + 4);
    h.state.busy = None;
    h.state.set_notice(Level::Success, "Applied 3 files");
    let b = dump(&h, 100, 10);
    h.state
        .set_notice(Level::Error, "1 failed: .bashrc: permission denied");
    let c = dump(&h, 100, 10);
    h.state.notice = None;
    h.state.quitting = true;
    let d = dump(&h, 100, 10);
    insta::assert_snapshot!(format!("{a}\n=====\n{b}\n=====\n{c}\n=====\n{d}"));
}

#[test]
fn no_color_keeps_everything_legible() {
    let h = scene();
    insta::assert_snapshot!(buffer_dump(&h.render(100, 22, Theme::new(false, false))));
}

#[test]
fn ascii_glyphs_and_borders() {
    let mut h = scene();
    h.select(".config/nvim/init.lua");
    insta::assert_snapshot!(buffer_dump(&h.render(100, 22, Theme::new(true, true))));
}

#[test]
fn wide_characters_stay_aligned() {
    let h = Harness::new(
        both(Fixture::new(), "日本語/設定ファイル.conf", "名前 = 値\n")
            .repo("emoji🙂.txt", "a\n")
            .system("emoji🙂.txt", "b\n"),
    );
    insta::assert_snapshot!(dump(&h, 80, 14));
}
