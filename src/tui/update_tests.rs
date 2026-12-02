//! `update()` behaviour with synthetic key events, against real temp worlds.

use std::sync::atomic::Ordering;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::state::{ConfirmKind, Focus, Level, Mode, NOTICE_MS, Phase, PreviewBody, Tab};
use super::testkit::*;
use super::update::{Effect, Msg};
use crate::testsupport::Fixture;

fn world() -> Harness {
    Harness::new(
        Fixture::new()
            .repo(".bashrc", "export A=1\n")
            .system(".bashrc", "export A=1\n")
            .repo(".zshrc", "setopt x\n")
            .repo(".config/git/config", "[user]\n name = a\n")
            .system(".config/git/config", "[user]\n name = b\n")
            .repo(".config/git/ignore", "*.o\n")
            .system(".config/git/ignore", "*.o\n")
            .repo(".config/git-cliff/cliff.toml", "x = 1\n")
            .system(".config/git-cliff/cliff.toml", "x = 1\n")
            .repo(".config/kitty/kitty.conf", "font_size 12\n")
            .system(".config/kitty/kitty.conf", "font_size 11\n")
            .system(".profile", "# profile\n")
            .system("Documents/note.txt", "hi\n")
            .system(".config/htop/htoprc", "a=1\n"),
    )
}

fn has_effect(fx: &[Effect], name: &str) -> bool {
    fx.iter().any(|e| effect_name(e).starts_with(name))
}

fn confirm(h: &Harness) -> &super::state::ConfirmState {
    match &h.state.mode {
        Mode::Confirm(c) => c,
        _ => panic!("expected the confirm dialog"),
    }
}

#[test]
fn initial_scan_fills_the_tree_and_selects_the_first_row() {
    let h = world();
    assert!(h.state.loaded && !h.state.scanning);
    assert_eq!(h.selected(), ".bashrc");
    assert_eq!(
        h.visible(),
        [
            ".bashrc",
            ".config",
            ".config/git",
            ".config/git/config",
            ".config/git/ignore",
            ".config/git-cliff",
            ".config/git-cliff/cliff.toml",
            ".config/kitty",
            ".config/kitty/kitty.conf",
            ".zshrc"
        ]
    );
    assert!(
        h.state.preview.shown.is_some(),
        "the selected file is previewed"
    );
}

#[test]
fn navigation_moves_by_row_and_clamps() {
    let mut h = world();
    h.key('j');
    assert_eq!(h.selected(), ".config");
    h.key('k');
    h.key('k');
    assert_eq!(h.selected(), ".bashrc");
    h.key('G');
    assert_eq!(h.selected(), ".zshrc");
    h.key('j');
    assert_eq!(h.selected(), ".zshrc");
    h.key('g');
    assert_eq!(h.selected(), ".bashrc");
    h.code(KeyCode::Down);
    assert_eq!(h.selected(), ".config");
    h.ctrl('d');
    assert!(h.state.view().index().unwrap() > 1);
    h.ctrl('u');
    assert_eq!(h.selected(), ".bashrc");
}

#[test]
fn l_on_a_file_never_acts() {
    let mut h = world();
    for code in [KeyCode::Right, KeyCode::Char('l'), KeyCode::Char('h')] {
        let fx = h.raw(Msg::Key(press(code)));
        assert!(!has_effect(&fx, "BuildPlan") && !has_effect(&fx, "Execute"));
    }
    assert!(h.state.busy.is_none());
    assert!(h.state.mode.is_normal());
}

#[test]
fn h5_collapse_hides_exactly_the_descendants() {
    let mut h = world();
    h.select(".config/git");
    h.key('h');
    let v = h.visible();
    assert!(v.contains(&".config/git".to_string()));
    assert!(!v.contains(&".config/git/config".to_string()));
    assert!(!v.contains(&".config/git/ignore".to_string()));
    // the sibling that merely shares a name prefix stays visible
    assert!(v.contains(&".config/git-cliff".to_string()));
    assert!(v.contains(&".config/git-cliff/cliff.toml".to_string()));
    assert_eq!(h.selected(), ".config/git");
    h.key('l');
    assert!(h.visible().contains(&".config/git/config".to_string()));
}

#[test]
fn h5_go_to_parent_and_sibling_order() {
    let mut h = world();
    h.select(".config/git-cliff/cliff.toml");
    h.key('h');
    assert_eq!(h.selected(), ".config/git-cliff");
    h.select(".config/git/ignore");
    h.code(KeyCode::Left);
    assert_eq!(h.selected(), ".config/git");
    // l on an open directory steps into it
    h.key('l');
    assert_eq!(h.selected(), ".config/git/config");
}

#[test]
fn enter_toggles_directories() {
    let mut h = world();
    h.select(".config/kitty");
    h.code(KeyCode::Enter);
    assert!(
        !h.visible()
            .contains(&".config/kitty/kitty.conf".to_string())
    );
    h.code(KeyCode::Enter);
    assert!(
        h.visible()
            .contains(&".config/kitty/kitty.conf".to_string())
    );
    assert!(
        h.state.mode.is_normal(),
        "Enter on a directory never opens the menu"
    );
}

#[test]
fn selection_is_restored_by_path_after_a_rescan() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    // New rows appear above the selection: the index changes, the path must not.
    h.write_repo(".aaa", "1\n");
    h.write_repo(".config/a/b", "1\n");
    h.key('r');
    assert_eq!(h.selected(), ".config/kitty/kitty.conf");
    assert!(h.visible().contains(&".aaa".to_string()));
}

#[test]
fn selection_falls_back_to_the_next_surviving_row() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    std::fs::remove_file(h.fx.env().repo_home.join(".config/kitty/kitty.conf")).unwrap();
    h.key('r');
    // the kitty directory vanished too; the first row after it in path order is .zshrc
    assert_eq!(h.selected(), ".zshrc");
    h.select(".zshrc");
    std::fs::remove_file(h.fx.env().repo_home.join(".zshrc")).unwrap();
    h.key('r');
    assert_eq!(
        h.selected(),
        ".config/git-cliff/cliff.toml",
        "falls back to the last row"
    );
}

#[test]
fn c1_repeated_destructive_keys_cannot_bypass_the_confirm_dialog() {
    let mut h = world();
    h.select(".config");
    // First `d` asks the worker for a plan; every further `d` is dropped while busy.
    let first = h.raw_key('d');
    assert!(has_effect(&first, "BuildPlan(untrack)"));
    for _ in 0..6 {
        assert!(h.raw_key('d').is_empty(), "busy: repeated keys are ignored");
    }
    h.pump(first);
    assert!(matches!(h.state.mode, Mode::Confirm(_)));
    assert_eq!(confirm(&h).focus, Focus::Cancel);
    // In the dialog the same key does nothing either.
    for _ in 0..6 {
        h.key('d');
    }
    assert!(matches!(h.state.mode, Mode::Confirm(_)));
    assert!(
        h.read_repo(".config/git/config").is_some(),
        "nothing was deleted"
    );
    h.code(KeyCode::Enter); // focus is on Cancel
    assert!(h.state.mode.is_normal());
    assert!(h.read_repo(".config/git/config").is_some());
    assert!(h.read_repo(".config/kitty/kitty.conf").is_some());
}

#[test]
fn c1_hammering_untrack_with_full_round_trips_removes_nothing() {
    let mut h = world();
    for _ in 0..8 {
        h.key('d');
    }
    assert_eq!(h.state.snapshot.len(), 6);
    assert!(h.read_repo(".bashrc").is_some());
}

#[test]
fn c1_pull_on_a_directory_needs_confirmation() {
    let mut h = world();
    h.select(".config");
    h.key('p');
    let c = confirm(&h);
    match &c.what {
        ConfirmKind::Plan { plan, .. } => {
            assert_eq!(plan.ops.len(), 2, "two files differ below .config")
        }
        _ => panic!("plan expected"),
    }
    assert_eq!(
        h.read_repo(".config/git/config").unwrap(),
        "[user]\n name = a\n"
    );
}

#[test]
fn c2_enter_enter_on_a_synced_file_never_reaches_a_destructive_action() {
    let mut h = world();
    h.select(".bashrc");
    h.code(KeyCode::Enter);
    match &h.state.mode {
        Mode::Menu { items, cursor } => {
            assert_eq!(*cursor, 0);
            assert_ne!(items[*cursor], super::state::MenuItem::Untrack);
        }
        _ => panic!("menu expected"),
    }
    h.code(KeyCode::Enter); // first item: apply -> nothing to do
    assert!(h.state.mode.is_normal());
    assert!(h.read_repo(".bashrc").is_some());
    assert!(h.state.notice.is_some());
    h.code(KeyCode::Enter);
    h.code(KeyCode::Enter);
    assert_eq!(h.read_repo(".bashrc").unwrap(), "export A=1\n");
    assert_eq!(h.state.snapshot.len(), 6);
}

#[test]
fn c2_enter_enter_enter_on_a_differing_file_ends_on_cancel() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    h.code(KeyCode::Enter);
    h.code(KeyCode::Enter); // apply: overwrites, so a dialog
    assert_eq!(confirm(&h).focus, Focus::Cancel);
    h.code(KeyCode::Enter); // third Enter presses Cancel
    assert!(h.state.mode.is_normal());
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "font_size 11\n"
    );
}

#[test]
fn c2_key_release_and_repeat_events_are_ignored() {
    let mut h = world();
    for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
        let ev = KeyEvent::new_with_kind(KeyCode::Char('d'), KeyModifiers::NONE, kind);
        assert!(h.raw(Msg::Key(ev)).is_empty());
        let ev = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind);
        assert!(h.raw(Msg::Key(ev)).is_empty());
    }
    assert!(h.state.busy.is_none() && h.state.mode.is_normal());
}

#[test]
fn the_action_menu_runs_the_same_path_as_the_keys() {
    let mut h = world();
    h.select(".config/git/config");
    h.code(KeyCode::Enter);
    h.key('j'); // pull
    h.code(KeyCode::Enter);
    match &confirm(&h).what {
        ConfirmKind::Plan { kind, .. } => assert_eq!(kind.label(), "pull"),
        _ => panic!(),
    }
    h.key('n');
    h.code(KeyCode::Enter);
    h.key('q'); // closes the menu, does not quit
    assert!(h.state.mode.is_normal() && !h.quit);
    h.code(KeyCode::Enter);
    assert!(
        matches!(h.state.mode, Mode::Menu { cursor: 0, .. }),
        "a freshly opened menu starts at the top"
    );
    h.key('j');
    h.key('j');
    h.code(KeyCode::Enter); // edit
    assert_eq!(h.editors.len(), 1);
}

#[test]
fn confirm_apply_writes_the_file_and_creates_a_backup() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    assert_eq!(confirm(&h).focus, Focus::Cancel);
    h.key('y');
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "font_size 12\n"
    );
    assert!(h.fx.env().backups_dir().is_dir());
    assert_eq!(h.state.notice.as_ref().unwrap().level, Level::Success);
    assert!(h.state.busy.is_none());
}

#[test]
fn confirm_buttons_and_cancel_keys() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    for cancel in [KeyCode::Esc, KeyCode::Char('n'), KeyCode::Char('q')] {
        h.key('a');
        h.code(cancel);
        assert!(h.state.mode.is_normal() && !h.quit);
        assert_eq!(
            h.read_system(".config/kitty/kitty.conf").unwrap(),
            "font_size 11\n"
        );
    }
    h.key('a');
    h.code(KeyCode::Tab);
    assert_eq!(confirm(&h).focus, Focus::Confirm);
    h.code(KeyCode::Right);
    assert_eq!(confirm(&h).focus, Focus::Cancel);
    h.code(KeyCode::Left);
    assert_eq!(confirm(&h).focus, Focus::Confirm);
    h.code(KeyCode::Enter);
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "font_size 12\n"
    );
}

#[test]
fn keys_not_listed_for_a_dialog_are_ignored() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    for c in "apdeurz/1*c .".chars() {
        h.key(c);
    }
    assert!(matches!(h.state.mode, Mode::Confirm(_)));
    assert_eq!(h.state.tab, Tab::Tracked);
    assert!(h.state.busy.is_none());
}

#[test]
fn every_apply_asks_for_confirmation_even_for_a_single_new_file() {
    let mut h = world();
    h.select(".zshrc");
    h.key('a');
    assert!(matches!(h.state.mode, Mode::Confirm(_)));
    assert!(h.read_system(".zshrc").is_none(), "nothing written yet");
    h.key('y');
    assert!(h.state.mode.is_normal());
    assert_eq!(h.read_system(".zshrc").unwrap(), "setopt x\n");
}

#[test]
fn empty_plans_show_a_notice_instead_of_a_dialog() {
    let mut h = world();
    h.select(".bashrc");
    h.key('a');
    assert!(h.state.mode.is_normal());
    assert!(
        h.state
            .notice
            .as_ref()
            .unwrap()
            .text
            .contains("nothing to apply")
    );
    h.key('p');
    assert!(
        h.state
            .notice
            .as_ref()
            .unwrap()
            .text
            .contains("nothing to pull")
    );
}

#[test]
fn untracking_the_only_copy_warns() {
    let mut h = world();
    h.select(".zshrc");
    h.key('d');
    match &confirm(&h).what {
        ConfirmKind::Plan { plan, .. } => {
            assert!(
                plan.warnings
                    .iter()
                    .any(|w| matches!(w, crate::fsops::Warning::OnlyCopy { .. }))
            );
        }
        _ => panic!(),
    }
}

#[test]
fn esc_never_quits_and_unwinds_modal_zoom_filter_marks() {
    let mut h = world();
    h.key(' ');
    h.keys("/git");
    h.code(KeyCode::Enter);
    h.key('z');
    h.key('?');
    assert!(matches!(h.state.mode, Mode::Help { .. }));
    h.code(KeyCode::Esc);
    assert!(h.state.mode.is_normal() && h.state.preview.zoom);
    h.code(KeyCode::Esc);
    assert!(!h.state.preview.zoom && h.state.tracked.filter_active());
    h.code(KeyCode::Esc);
    assert!(!h.state.tracked.filter_active() && !h.state.tracked.marked.is_empty());
    h.code(KeyCode::Esc);
    assert!(h.state.tracked.marked.is_empty());
    h.code(KeyCode::Esc);
    assert!(!h.quit);
}

#[test]
fn filter_mode_captures_every_printable_key() {
    let mut h = world();
    h.key('/');
    assert!(matches!(h.state.mode, Mode::Filter));
    for c in "qjk?a d".chars() {
        let fx = h.raw_key(c);
        assert!(
            fx.iter()
                .all(|e| !matches!(e, Effect::Quit | Effect::BuildPlan { .. })),
            "{c}"
        );
    }
    assert_eq!(h.state.tracked.filter, "qjk?a d");
    assert!(h.state.mode_is_filter());
    assert!(!h.quit);
    h.code(KeyCode::Backspace);
    assert_eq!(h.state.tracked.filter, "qjk?a ");
    h.ctrl('u');
    assert_eq!(h.state.tracked.filter, "");
}

#[test]
fn filter_matches_paths_case_insensitively_and_enter_keeps_it() {
    let mut h = world();
    h.keys("/KITTY");
    assert_eq!(
        h.visible(),
        [".config", ".config/kitty", ".config/kitty/kitty.conf"]
    );
    h.code(KeyCode::Enter);
    assert!(h.state.mode.is_normal());
    assert_eq!(h.state.tracked.filter, "KITTY");
    assert_eq!(h.visible().len(), 3);
    h.code(KeyCode::Esc);
    assert_eq!(h.visible().len(), 10);
    // Esc while typing clears and leaves
    h.keys("/zzz");
    assert!(h.visible().is_empty());
    h.code(KeyCode::Esc);
    assert!(h.state.mode.is_normal());
    assert_eq!(h.visible().len(), 10);
}

#[test]
fn marks_toggle_move_down_and_drive_actions() {
    let mut h = world();
    h.select(".config/git/config");
    h.key(' ');
    assert_eq!(h.selected(), ".config/git/ignore");
    h.select(".config/kitty/kitty.conf");
    h.key(' ');
    assert_eq!(h.state.tracked.marked.len(), 2);
    h.select(".bashrc"); // the selection is irrelevant once something is marked
    h.key('p');
    match &confirm(&h).what {
        ConfirmKind::Plan { plan, .. } => {
            let ops: Vec<String> = plan.ops.iter().map(|o| o.rel.display()).collect();
            assert_eq!(ops, [".config/git/config", ".config/kitty/kitty.conf"]);
        }
        _ => panic!(),
    }
    h.key('y');
    assert!(
        h.state.tracked.marked.is_empty(),
        "marks are cleared after a successful run"
    );
    assert_eq!(
        h.read_repo(".config/git/config").unwrap(),
        "[user]\n name = b\n"
    );
}

#[test]
fn star_marks_and_unmarks_all_visible_files() {
    let mut h = world();
    h.key('*');
    assert_eq!(h.state.tracked.marked.len(), 6);
    h.key('*');
    assert!(h.state.tracked.marked.is_empty());
    h.keys("/git");
    h.code(KeyCode::Enter);
    h.key('*');
    assert_eq!(h.state.tracked.marked.len(), 3, "only visible files");
}

#[test]
fn changed_only_hides_synced_files_and_empty_directories() {
    let mut h = world();
    h.key('c');
    assert_eq!(
        h.visible(),
        [
            ".config",
            ".config/git",
            ".config/git/config",
            ".config/kitty",
            ".config/kitty/kitty.conf",
            ".zshrc"
        ]
    );
    h.key('c');
    assert_eq!(h.visible().len(), 10);
}

#[test]
fn stale_preview_results_are_dropped() {
    let mut h = world();
    h.select(".bashrc");
    let fx1 = h.raw_key('j'); // .config: local directory summary
    assert!(fx1.is_empty());
    h.select(".zshrc");
    let fx_a = h.raw_key('k');
    let (key_a, gen_a) = match &fx_a[0] {
        Effect::Preview {
            key, generation, ..
        } => (key.clone(), *generation),
        _ => panic!("preview expected"),
    };
    let fx_b = h.raw_key('G');
    let gen_b = match &fx_b[0] {
        Effect::Preview { generation, .. } => *generation,
        _ => panic!(),
    };
    assert!(gen_b > gen_a);
    let content =
        super::worker::build_preview(&h.fx.env(), &key_a, h.state.snapshot.get(&key_a.rel));
    let before = h.state.preview.shown.as_ref().map(|(k, _)| k.clone());
    h.raw(Msg::Previewed {
        key: key_a.clone(),
        generation: gen_a,
        content: content.clone(),
    });
    assert_eq!(
        h.state.preview.shown.as_ref().map(|(k, _)| k.clone()),
        before,
        "stale answer dropped"
    );
    h.raw(Msg::Previewed {
        key: key_a.clone(),
        generation: gen_b,
        content,
    });
    assert_eq!(h.state.preview.shown.as_ref().unwrap().0, key_a);
}

#[test]
fn m2_moving_the_selection_never_reads_files_on_the_ui_thread() {
    let mut h = world();
    h.select(".bashrc");
    let before = h.state.preview.shown.as_ref().map(|(k, _)| k.clone());
    let fx = h.raw_key('G'); // .zshrc
    assert!(
        matches!(fx.as_slice(), [Effect::Preview { .. }]),
        "work is delegated"
    );
    assert_eq!(
        h.state.preview.shown.as_ref().map(|(k, _)| k.clone()),
        before,
        "old content stays until the worker answers"
    );
}

#[test]
fn busy_state_gates_actions_but_not_navigation() {
    let mut h = world();
    h.select(".config/git/config");
    let plan_fx = h.raw_key('p');
    assert!(h.state.busy.is_some());
    for c in "apdeur".chars() {
        assert!(h.raw_key(c).is_empty(), "{c} must be ignored while busy");
    }
    let fx = h.raw_key('j');
    assert!(has_effect(&fx, "Preview"), "navigation still works");
    h.pump(plan_fx);
    assert!(h.state.busy.is_none());
}

#[test]
fn a_plan_that_arrives_while_another_dialog_is_open_is_discarded() {
    let mut h = world();
    h.select(".config/git/config");
    let plan_fx = h.raw_key('p');
    h.key('?');
    h.pump(plan_fx);
    assert!(
        matches!(h.state.mode, Mode::Help { .. }),
        "no dialog replaced the help"
    );
    assert!(h.state.busy.is_none());
}

#[test]
fn quit_keys_quit() {
    let mut h = world();
    assert!(has_effect(&h.raw_key('q'), "Quit"));
    let fx = h.raw(Msg::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert!(has_effect(&fx, "Quit"));
}

#[test]
fn quit_while_executing_waits_for_the_worker_and_sets_the_cancel_flag() {
    let mut h = world();
    // Emulate "execute in flight": build the state by hand.
    h.state.busy = Some(super::state::Busy {
        phase: Phase::Executing,
        label: "applying".into(),
    });
    h.state.cancel.store(false, Ordering::Relaxed);
    let fx = h.raw_key('q');
    assert!(fx.is_empty(), "does not quit mid-operation");
    assert!(h.state.quitting);
    assert!(h.state.cancel.load(Ordering::Relaxed));
    assert!(
        h.raw_key('j').is_empty(),
        "keys are ignored while finishing"
    );
    let report = crate::fsops::Report::default();
    let fx = h.raw(Msg::Executed(report));
    assert!(has_effect(&fx, "Quit"));
}

#[test]
fn m5_top_level_dotfiles_are_reachable_in_untracked_and_addable() {
    let mut h = world();
    h.key('2');
    assert_eq!(h.state.tab, Tab::Untracked);
    let v = h.visible();
    assert!(v.contains(&".profile".to_string()), "{v:?}");
    assert!(
        !v.contains(&"Documents".to_string()),
        "non-dot entries are hidden by default"
    );
    h.select(".profile");
    h.key('a');
    assert_eq!(h.read_repo(".profile").unwrap(), "# profile\n");
    assert!(h.state.snapshot.get(&rp(".profile")).is_some());
    assert!(
        !h.visible().contains(&".profile".to_string()),
        "now tracked, no longer untracked"
    );
}

#[test]
fn the_dot_key_toggles_non_dot_top_level_entries() {
    let mut h = world();
    h.key('2');
    h.key('.');
    assert!(h.visible().contains(&"Documents".to_string()));
    h.key('.');
    assert!(!h.visible().contains(&"Documents".to_string()));
}

#[test]
fn untracked_directories_expand_lazily_and_add_recursively() {
    let mut h = world();
    h.key('2');
    h.select(".config");
    let fx = h.raw_key('l');
    assert!(
        has_effect(&fx, "ListDir(.config)"),
        "expansion asks the worker"
    );
    h.pump(fx);
    assert!(h.visible().contains(&".config/htop".to_string()));
    h.select(".config/htop");
    h.key('l');
    assert!(h.visible().contains(&".config/htop/htoprc".to_string()));
    h.select(".config/htop");
    h.key('a');
    // one new file without warnings: no dialog needed
    assert_eq!(h.read_repo(".config/htop/htoprc").unwrap(), "a=1\n");
}

#[test]
fn adding_several_files_asks_first() {
    let mut h = world();
    h.write_system(".config/multi/a", "1\n");
    h.write_system(".config/multi/b", "2\n");
    h.key('2');
    h.select(".config");
    h.key('l');
    h.select(".config/multi");
    h.key('a');
    match &confirm(&h).what {
        ConfirmKind::Plan { plan, .. } => assert_eq!(plan.ops.len(), 2),
        _ => panic!(),
    }
    h.key('y');
    assert!(h.read_repo(".config/multi/a").is_some() && h.read_repo(".config/multi/b").is_some());
}

#[test]
fn untracked_filter_only_searches_loaded_rows() {
    let mut h = world();
    h.key('2');
    h.keys("/prof");
    assert_eq!(h.visible(), [".profile"]);
    h.code(KeyCode::Esc);
    assert!(h.visible().len() >= 2);
}

#[test]
fn tabs_switch_with_every_documented_key() {
    let mut h = world();
    h.code(KeyCode::Tab);
    assert_eq!(h.state.tab, Tab::Untracked);
    h.key('[');
    assert_eq!(h.state.tab, Tab::Tracked);
    h.key(']');
    assert_eq!(h.state.tab, Tab::Untracked);
    h.key('1');
    assert_eq!(h.state.tab, Tab::Tracked);
    h.key('2');
    assert_eq!(h.state.tab, Tab::Untracked);
    // Tracked-only keys do nothing on the Untracked tab
    let fx = h.raw_key('d');
    assert!(fx.is_empty());
    let fx = h.raw_key('p');
    assert!(fx.is_empty());
}

#[test]
fn undo_always_asks_and_restores_the_previous_content() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    h.key('y');
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "font_size 12\n"
    );
    h.msg(Msg::Tick(500)); // past the post-operation action lock
    h.key('u');
    assert!(matches!(confirm(&h).what, ConfirmKind::Undo(_)));
    assert_eq!(confirm(&h).focus, Focus::Cancel);
    h.code(KeyCode::Enter);
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "font_size 12\n",
        "cancel changes nothing"
    );
    h.key('u');
    h.key('y');
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "font_size 11\n"
    );
    // the batch is spent: undoing again has nothing to do
    h.msg(Msg::Tick(2000)); // past the post-operation action lock
    h.key('u');
    assert!(h.state.mode.is_normal());
    assert!(
        h.state
            .notice
            .as_ref()
            .unwrap()
            .text
            .contains("nothing to undo")
    );
}

#[test]
fn a_file_changed_after_planning_is_reported_in_a_result_dialog() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    h.write_system(".config/kitty/kitty.conf", "edited meanwhile, longer\n");
    h.key('y');
    match &h.state.mode {
        Mode::Result(r) => {
            assert_eq!(r.lines.len(), 1);
            assert!(r.lines[0].2.contains("changed since planned"));
        }
        _ => panic!("result dialog expected"),
    }
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "edited meanwhile, longer\n"
    );
    h.code(KeyCode::Esc);
    assert!(h.state.mode.is_normal());
}

#[test]
fn edit_targets_the_repo_copy_when_tracked_and_the_system_file_when_untracked() {
    let mut h = world();
    h.select(".bashrc");
    h.key('e');
    assert_eq!(h.editors[0], h.fx.env().repo_home.join(".bashrc"));
    h.key('2');
    h.select(".profile");
    h.key('e');
    assert_eq!(h.editors[1], h.fx.env().home.join(".profile"));
    h.key('1');
    h.select(".config");
    let fx = h.raw_key('e');
    assert!(fx.is_empty(), "directories cannot be edited");
    let fx = h.raw(Msg::EditorClosed(None));
    assert!(
        has_effect(&fx, "Scan"),
        "the editor may have changed anything"
    );
    h.pump(fx);
    let fx = h.raw(Msg::EditorClosed(Some("boom".into())));
    assert!(has_effect(&fx, "Scan"));
    assert_eq!(h.state.notice.as_ref().unwrap().level, Level::Error);
}

#[test]
fn focus_gained_rescans() {
    let mut h = world();
    let fx = h.raw(Msg::FocusGained);
    assert!(has_effect(&fx, "Scan"));
    // a second request while scanning is coalesced
    let fx = h.raw(Msg::FocusGained);
    assert!(fx.is_empty());
    assert!(h.state.rescan_again);
}

#[test]
fn notices_expire_and_errors_persist_until_the_next_key() {
    let mut h = world();
    h.state.set_notice(Level::Success, "done");
    h.raw(Msg::Tick(NOTICE_MS - 1));
    assert!(h.state.notice.is_some());
    h.raw(Msg::Tick(NOTICE_MS + 1));
    assert!(h.state.notice.is_none());
    h.state.set_notice(Level::Error, "bad");
    h.raw(Msg::Tick(10 * NOTICE_MS));
    assert!(h.state.notice.is_some(), "errors do not expire");
    h.key('j');
    assert!(h.state.notice.is_none(), "the next key clears them");
}

#[test]
fn help_scrolls_within_bounds_and_closes() {
    let mut h = world();
    h.key('?');
    h.key('k');
    match &h.state.mode {
        Mode::Help { scroll } => assert_eq!(*scroll, 0),
        _ => panic!(),
    }
    h.key('G');
    let max = match &h.state.mode {
        Mode::Help { scroll } => *scroll,
        _ => panic!(),
    };
    assert!(max > 0);
    h.key('j');
    match &h.state.mode {
        Mode::Help { scroll } => assert_eq!(*scroll, max),
        _ => panic!(),
    }
    h.key('?');
    assert!(h.state.mode.is_normal());
    h.key('?');
    h.key('q');
    assert!(h.state.mode.is_normal() && !h.quit);
}

#[test]
fn preview_scrolls_vertically_and_sideways_within_bounds() {
    let mut h = Harness::new(
        Fixture::new()
            .repo(
                "long.txt",
                &(0..200)
                    .map(|i| format!("line {i} {}\n", "x".repeat(150)))
                    .collect::<String>(),
            )
            .system("long.txt", "short\n"),
    );
    assert_eq!(h.state.preview.scroll_y, 0);
    h.key('J');
    assert_eq!(h.state.preview.scroll_y, 1);
    h.key('K');
    h.key('K');
    assert_eq!(h.state.preview.scroll_y, 0);
    h.code(KeyCode::PageDown);
    assert!(h.state.preview.scroll_y > 10);
    for _ in 0..100 {
        h.code(KeyCode::PageDown);
    }
    let end = h.state.preview.scroll_y;
    h.code(KeyCode::PageDown);
    assert_eq!(h.state.preview.scroll_y, end, "clamped at the end");
    h.key('L');
    assert!(h.state.preview.scroll_x > 0);
    for _ in 0..100 {
        h.key('L');
    }
    let right = h.state.preview.scroll_x;
    h.key('L');
    assert_eq!(h.state.preview.scroll_x, right);
    h.key('H');
    assert!(h.state.preview.scroll_x < right);
    // a new selection starts at the top again
    h.key('z');
    assert!(h.state.preview.zoom);
}

#[test]
fn m3_control_characters_never_reach_the_screen() {
    let mut h = Harness::new(
        Fixture::new()
            .repo("tabs.mk", "all:\n\tcc \u{1b}[31mred\u{7}\n\tcc -o x\n")
            .system("tabs.mk", "all:\n\tcc\n")
            .repo("odd\u{1b}[2Jname", "x\n"),
    );
    h.select("tabs.mk");
    let text = h.screen(120, 30);
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "raw control char on screen"
    );
    assert!(text.contains("␛[31mred"), "escape shown visibly");
    let text = h.screen(120, 30);
    assert!(text.contains("odd␛[2Jname"), "{text}");
    let row = h
        .state
        .tracked
        .rows
        .iter()
        .find(|r| r.name.contains("odd"))
        .unwrap();
    assert!(!row.name.chars().any(char::is_control));
}

#[test]
fn m3_tabs_expand_to_tab_stops_in_previews() {
    let h = Harness::new(
        Fixture::new()
            .repo("Makefile", "a:\n\tb\n")
            .system("Makefile", "a:\n\tb\n"),
    );
    match &h.state.preview.shown.as_ref().unwrap().1.body {
        PreviewBody::Text { lines, .. } => assert_eq!(lines[1], "    b"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn blocked_entries_explain_themselves_and_refuse_actions() {
    let mut h = Harness::new(
        Fixture::new()
            .repo(".ssh/config", "Host a\n")
            .symlink(".ssh/config", "elsewhere"),
    );
    h.select(".ssh/config");
    match &h.state.preview.shown.as_ref().unwrap().1.body {
        PreviewBody::Notice(l) => assert!(l.iter().any(|(_, t)| t.contains("symlink"))),
        other => panic!("{other:?}"),
    }
    h.key('a');
    assert!(h.state.mode.is_normal());
    assert!(h.state.notice.as_ref().unwrap().text.contains("skipped"));
}

#[test]
fn empty_repo_shows_the_hint_state_and_selection_is_none() {
    let h = Harness::new(Fixture::new());
    assert!(h.state.tracked.rows.is_empty());
    assert!(h.state.tracked.selected.is_none());
    assert!(h.screen(120, 30).contains("No tracked files yet"));
}

#[test]
fn resize_reclamps_the_preview() {
    let mut h = Harness::new(
        Fixture::new()
            .repo("f", &(0..100).map(|i| format!("{i}\n")).collect::<String>())
            .system("f", "x\n"),
    );
    for _ in 0..50 {
        h.code(KeyCode::PageDown);
    }
    let big = h.state.preview.scroll_y;
    h.msg(Msg::Resize(200, 60));
    assert!(h.state.preview.scroll_y <= big);
    assert!(h.state.preview.scroll_y + 50 <= 100 + 10);
}

// ---- F6: action keys are ignored right after an operation finished -----------

fn untracked_world() -> Harness {
    let mut h = Harness::new(
        Fixture::new()
            .system(".a", "1\n")
            .system(".b", "2\n")
            .system(".c", "3\n"),
    );
    h.key('2');
    h
}

#[test]
fn a_held_add_key_adds_one_file_then_waits_out_the_lock() {
    let mut h = untracked_world();
    h.msg(Msg::Tick(1000));
    h.select(".a");
    h.key('a');
    assert_eq!(h.read_repo(".a").as_deref(), Some("1\n"));
    // key auto-repeat: presses 100 ms apart, each on the next file
    for (t, rel) in [(1100, ".b"), (1200, ".b"), (1300, ".b")] {
        h.msg(Msg::Tick(t));
        h.select(rel);
        h.key('a');
        assert!(h.read_repo(rel).is_none(), "{rel} added at {t} ms");
    }
    assert!(h.state.mode.is_normal() && h.state.busy.is_none());
    // navigation is never locked
    let before = h.selected();
    h.key('j');
    assert_ne!(h.selected(), before);
    // each swallowed press renews the lock (last one at 1300 -> until 1700)
    h.msg(Msg::Tick(1699));
    h.select(".b");
    h.key('a');
    assert!(h.read_repo(".b").is_none(), "still repeating");
    // a real pause of 400 ms ends it
    h.msg(Msg::Tick(2100));
    h.key('a');
    assert_eq!(h.read_repo(".b").as_deref(), Some("2\n"));
}

#[test]
fn the_lock_ends_400_ms_after_the_operation_when_nothing_else_is_pressed() {
    let mut h = untracked_world();
    h.msg(Msg::Tick(1000));
    h.select(".a");
    h.key('a'); // finished at 1000, locked until 1400
    h.msg(Msg::Tick(1399));
    h.select(".b");
    h.key('a');
    assert!(h.read_repo(".b").is_none());
    h.msg(Msg::Tick(1800)); // the swallowed press renewed it to 1799
    h.key('a');
    assert_eq!(h.read_repo(".b").as_deref(), Some("2\n"));
}

#[test]
fn the_lock_also_covers_the_action_menu_and_undo_but_not_edit() {
    let mut h = untracked_world();
    h.msg(Msg::Tick(5000));
    h.select(".a");
    h.key('a');
    h.msg(Msg::Tick(5100));
    h.select(".b");
    h.code(KeyCode::Enter); // menu
    h.code(KeyCode::Enter); // first item: add
    assert!(h.read_repo(".b").is_none(), "menu add ignored while locked");
    h.key('u');
    assert!(h.state.busy.is_none(), "undo ignored while locked");
    assert!(!matches!(h.state.mode, Mode::Confirm(_)));
    h.msg(Msg::Tick(5600)); // swallowed presses renewed the lock to 5500
    h.select(".b");
    h.code(KeyCode::Enter);
    h.code(KeyCode::Enter);
    assert_eq!(h.read_repo(".b").as_deref(), Some("2\n"));
}

#[test]
fn quit_while_planning_quits_at_once_but_while_undoing_waits_for_the_worker() {
    let mut h = world();
    h.state.busy = Some(super::state::Busy {
        phase: Phase::Planning,
        label: "planning".into(),
    });
    let fx = h.raw_key('q');
    assert!(
        has_effect(&fx, "Quit"),
        "nothing is being written: quit now"
    );
    assert!(h.state.cancel.load(Ordering::Relaxed));

    let mut h = world();
    h.state.busy = Some(super::state::Busy {
        phase: Phase::Undoing,
        label: "undoing".into(),
    });
    assert!(
        h.raw_key('q').is_empty(),
        "never exit in the middle of an undo"
    );
    assert!(h.state.quitting);
    let report = crate::fsops::UndoReport {
        batch_id: "x".into(),
        results: Vec::new(),
        marked_undone: false,
        errors: Vec::new(),
    };
    assert!(has_effect(&h.raw(Msg::Undone(report)), "Quit"));
}

#[test]
fn undo_after_a_fully_skipped_batch_explains_and_keeps_the_batch() {
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    h.key('y');
    // the user edits the file after doti wrote it: undo may not touch it
    h.write_system(".config/kitty/kitty.conf", "my own edit\n");
    h.msg(Msg::Tick(1000));
    h.key('u');
    h.key('y');
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "my own edit\n"
    );
    let n = h.state.notice.as_ref().unwrap();
    assert_eq!(n.level, Level::Error);
    assert!(n.text.contains("Nothing was reverted"), "{}", n.text);
    match &h.state.mode {
        Mode::Result(r) => assert!(
            r.lines.iter().any(|l| l.2.contains("changed since batch")),
            "{:?}",
            r.lines
        ),
        _ => panic!("the result modal lists the reasons"),
    }
    // the batch is still there: once the edit is gone, undo works
    h.code(KeyCode::Esc);
    h.write_system(".config/kitty/kitty.conf", "font_size 12\n");
    h.msg(Msg::Tick(2000));
    h.key('u');
    h.key('y');
    assert_eq!(
        h.read_system(".config/kitty/kitty.conf").unwrap(),
        "font_size 11\n"
    );
}

#[test]
fn a_termination_signal_quits_like_the_quit_key_and_never_interrupts_an_operation() {
    let mut h = world();
    assert!(has_effect(&h.raw(Msg::Terminate), "Quit"));
    assert!(h.state.cancel.load(Ordering::Relaxed));

    let mut h = world();
    h.state.busy = Some(super::state::Busy {
        phase: Phase::Executing,
        label: "applying".into(),
    });
    assert!(h.raw(Msg::Terminate).is_empty(), "no exit mid-operation");
    assert!(h.state.quitting);
    assert!(has_effect(
        &h.raw(Msg::Executed(crate::fsops::Report::default())),
        "Quit"
    ));

    // also from inside a dialog
    let mut h = world();
    h.select(".config/kitty/kitty.conf");
    h.key('a');
    assert!(matches!(h.state.mode, Mode::Confirm(_)));
    assert!(has_effect(&h.raw(Msg::Terminate), "Quit"));
}

#[test]
fn a_system_path_that_is_the_repo_file_is_blocked_with_an_explanation() {
    let fx = Fixture::new().repo(".config/x/f", "only copy\n");
    let target = fx.env().repo_home.join(".config/x");
    let mut h = Harness::new(fx.symlink(".config/x", target.to_str().unwrap()));
    h.select(".config/x/f");
    match &h.state.preview.shown.as_ref().unwrap().1.body {
        PreviewBody::Notice(l) => assert!(
            l.iter().any(|(_, t)| t.contains("points into the repo")),
            "{l:?}"
        ),
        other => panic!("{other:?}"),
    }
    h.key('d');
    assert!(
        !matches!(h.state.mode, Mode::Confirm(_)),
        "untrack must not even offer to delete it"
    );
    assert_eq!(h.read_repo(".config/x/f").unwrap(), "only copy\n");
}
