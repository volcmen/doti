//! The background worker: every filesystem touch of the TUI happens here.
//! `Core::handle` is synchronous so tests can drive it without a thread.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use super::state::{PreviewBody, PreviewData, PreviewKey, Tab, Tone, human_size, safe};
use super::update::{Effect, Msg};
use crate::config::Config;
use crate::env::Env;
use crate::fsops::{
    IgnoreSet, OpKind, Plan, execute, execute_undo, list_dir, plan_add, plan_apply, plan_pull,
    plan_undo, plan_untrack,
};
use crate::model::{Blocked, Drift, Entry, RelPath, Snapshot, Status, SyncState, scan_tracked};
use crate::text::{self, Content, DiffLine, PREVIEW_CAP, sanitize_line};

pub(crate) struct Core {
    env: Env,
    config: Config,
    ignore: IgnoreSet,
    tracked: BTreeSet<RelPath>,
    cancel: Arc<AtomicBool>,
}

const TAB: usize = 4;

impl Core {
    pub fn new(env: Env, config: Config, ignore: IgnoreSet, cancel: Arc<AtomicBool>) -> Core {
        Core {
            env,
            config,
            ignore,
            tracked: BTreeSet::new(),
            cancel,
        }
    }

    pub fn scan(&mut self) -> Snapshot {
        let mut sync = SyncState::load(&self.env);
        let snap = scan_tracked(&self.env, &mut sync);
        if sync.is_dirty() {
            // Best effort: without the record drift just reads "differs".
            let _ = sync.save(&self.env);
        }
        self.tracked = snap.entries.keys().cloned().collect();
        snap
    }

    /// Run one effect. `OpenEditor` and `Quit` belong to the main thread.
    pub fn handle(&mut self, effect: Effect) -> Option<Msg> {
        Some(match effect {
            Effect::Scan => Msg::Scanned(Arc::new(self.scan())),
            Effect::ListDir { dir, show_all } => {
                let result = list_dir(
                    &self.env,
                    &self.ignore,
                    &self.tracked,
                    dir.as_ref(),
                    show_all,
                )
                .map_err(|e| e.to_string());
                Msg::Listed {
                    dir,
                    show_all,
                    result,
                }
            }
            Effect::Preview {
                key,
                generation,
                entry,
            } => {
                let content = build_preview(&self.env, &key, entry.as_deref());
                Msg::Previewed {
                    key,
                    generation,
                    content,
                }
            }
            Effect::BuildPlan {
                kind,
                targets,
                snapshot,
            } => Msg::Planned(self.build_plan(kind, &targets, &snapshot)),
            Effect::Execute(plan) => {
                let mut sync = SyncState::load(&self.env);
                Msg::Executed(execute(
                    &self.env,
                    &self.config,
                    &mut sync,
                    &plan,
                    Some(&self.cancel),
                ))
            }
            Effect::PlanUndo => {
                Msg::UndoPlanned(plan_undo(&self.env).map_err(|e| format!("{e:#}")))
            }
            Effect::Undo(plan) => {
                let mut sync = SyncState::load(&self.env);
                Msg::Undone(execute_undo(&self.env, &mut sync, &plan))
            }
            Effect::OpenEditor(_) | Effect::Quit => return None,
        })
    }

    fn build_plan(
        &self,
        kind: OpKind,
        targets: &[RelPath],
        snap: &Snapshot,
    ) -> Result<Plan, String> {
        let fmt = |e: anyhow::Error| format!("{e:#}");
        match kind {
            OpKind::Apply => Ok(plan_apply(snap, targets)),
            OpKind::Pull => plan_pull(&self.env, &self.config, snap, targets).map_err(fmt),
            OpKind::Untrack => Ok(plan_untrack(snap, targets)),
            OpKind::Add => {
                plan_add(&self.env, &self.config, snap, targets, Some(&self.cancel)).map_err(fmt)
            }
        }
    }
}

/// Start the worker thread. Superseded preview requests are dropped so holding
/// a movement key never builds a backlog.
pub(crate) fn spawn(mut core: Core) -> std::io::Result<(Sender<Effect>, Receiver<Msg>)> {
    let (etx, erx) = mpsc::channel::<Effect>();
    let (mtx, mrx) = mpsc::channel::<Msg>();
    thread::Builder::new()
        .name("doti-worker".into())
        .spawn(move || {
            let mut queue: VecDeque<Effect> = VecDeque::new();
            loop {
                if queue.is_empty() {
                    match erx.recv() {
                        Ok(e) => queue.push_back(e),
                        Err(_) => break,
                    }
                }
                while let Ok(e) = erx.try_recv() {
                    queue.push_back(e);
                }
                drop_superseded_previews(&mut queue);
                let Some(effect) = queue.pop_front() else {
                    continue;
                };
                if let Some(msg) = core.handle(effect)
                    && mtx.send(msg).is_err()
                {
                    break;
                }
            }
        })?;
    Ok((etx, mrx))
}

/// Keep only the newest `Preview` request (older ones are stale by definition).
fn drop_superseded_previews(queue: &mut VecDeque<Effect>) {
    let last = queue
        .iter()
        .rposition(|e| matches!(e, Effect::Preview { .. }));
    let mut i = 0;
    queue.retain(|e| {
        let keep = !matches!(e, Effect::Preview { .. }) || Some(i) == last;
        i += 1;
        keep
    });
}

// ---- previews ----------------------------------------------------------------------

fn drift_label(d: Drift) -> &'static str {
    match d {
        Drift::SystemChanged => "system changed",
        Drift::RepoChanged => "repo changed",
        Drift::Both => "both changed",
        Drift::Unknown => "differs",
    }
}

fn blocked_advice(b: &Blocked) -> Vec<&'static str> {
    match b {
        Blocked::SystemSymlink(_) => vec![
            "doti never writes through symlinks.",
            "Replace the link with a regular file to manage it here,",
            "or untrack this entry (d).",
        ],
        Blocked::SystemNotRegular => vec![
            "The system path is a directory or a special file.",
            "Move it away to manage this file, or untrack it (d).",
        ],
        Blocked::SystemHardlinked => vec![
            "Replacing it would break the hard link: the other names",
            "would keep the old content. Break the link first",
            "(copy the file over itself), then rescan (r).",
        ],
        Blocked::RepoNotRegular => vec![
            "The repo entry is a symlink or a special file; doti does not follow it.",
            "Remove it by hand (for example `git rm`).",
        ],
        Blocked::SystemIsRepoFile => vec![
            "The system path leads into the repo (a parent directory is a",
            "symlink to it), so both names are one file. doti will not copy",
            "or untrack it. Replace the link with a real directory to manage it.",
        ],
        Blocked::Unreadable(_) => vec!["Check the permissions of both files, then rescan (r)."],
    }
}

fn body_of(content: Content, cap: usize) -> (PreviewBody, Option<String>) {
    match content {
        Content::Binary { len } => (
            PreviewBody::Notice(vec![(
                Tone::Dim,
                format!("binary file, {}", human_size(len)),
            )]),
            Some(human_size(len)),
        ),
        Content::Text {
            text,
            truncated,
            lossy,
            len,
        } => {
            if text.is_empty() && len == 0 {
                return (
                    PreviewBody::Notice(vec![(Tone::Dim, "empty file".to_string())]),
                    Some("empty".to_string()),
                );
            }
            let lines: Vec<String> = text.lines().map(|l| sanitize_line(l, TAB)).collect();
            let mut notes = Vec::new();
            if truncated {
                notes.push(format!(
                    "truncated: showing the first {} of {}",
                    human_size(cap as u64),
                    human_size(len)
                ));
            }
            if lossy {
                notes.push("invalid UTF-8 shown with replacement characters".to_string());
            }
            let note = (!notes.is_empty()).then(|| notes.join("; "));
            (PreviewBody::Text { lines, note }, Some(human_size(len)))
        }
    }
}

fn read_preview(path: &Path, label: &'static str, detail: Option<String>) -> PreviewData {
    match text::sniff(path, PREVIEW_CAP) {
        Ok(content) => {
            let (body, size) = body_of(content, PREVIEW_CAP);
            let detail = match (detail, size) {
                (Some(d), Some(s)) => Some(format!("{d}, {s}")),
                (d, s) => d.or(s),
            };
            PreviewData {
                label,
                detail,
                body,
            }
        }
        Err(e) => PreviewData::notice(
            "Preview",
            vec![(Tone::Bad, format!("cannot read: {}", safe(&e.to_string())))],
        ),
    }
}

fn clean_diff(lines: Vec<DiffLine>) -> Vec<DiffLine> {
    lines
        .into_iter()
        .map(|mut l| {
            l.text = sanitize_line(&l.text, TAB);
            l
        })
        .collect()
}

/// Everything a preview shows, built off the UI thread.
pub(crate) fn build_preview(env: &Env, key: &PreviewKey, entry: Option<&Entry>) -> PreviewData {
    match (key.tab, entry) {
        (Tab::Tracked, Some(e)) => {
            let repo = env.repo_home.join(&e.rel);
            let system = env.home.join(&e.rel);
            match &e.status {
                Status::Differs(d) => match text::diff_files(&system, &repo, 3) {
                    Ok(lines) => PreviewData {
                        label: "Diff",
                        detail: Some(drift_label(*d).to_string()),
                        body: PreviewBody::Diff(clean_diff(lines)),
                    },
                    Err(err) => PreviewData::notice(
                        "Diff",
                        vec![(
                            Tone::Bad,
                            format!("cannot diff: {}", safe(&err.to_string())),
                        )],
                    ),
                },
                Status::Synced => read_preview(&repo, "Preview", Some("in sync".into())),
                Status::Absent => {
                    read_preview(&repo, "Repo file", Some("not on the system yet".into()))
                }
                Status::Blocked(b) => {
                    let mut lines =
                        vec![(Tone::Bad, safe(&b.reason())), (Tone::Plain, String::new())];
                    lines.extend(
                        blocked_advice(b)
                            .into_iter()
                            .map(|t| (Tone::Plain, t.to_string())),
                    );
                    PreviewData::notice("Blocked", lines)
                }
            }
        }
        (Tab::Tracked, None) => {
            PreviewData::notice("Preview", vec![(Tone::Dim, "not tracked".to_string())])
        }
        (Tab::Untracked, _) => {
            let path = env.home.join(&key.rel);
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.file_type().is_symlink() => {
                    let target = std::fs::read_link(&path)
                        .map(|t| safe(&t.to_string_lossy()))
                        .unwrap_or_else(|_| "?".into());
                    PreviewData::notice(
                        "Symlink",
                        vec![
                            (Tone::Plain, format!("points to {target}")),
                            (Tone::Plain, String::new()),
                            (
                                Tone::Dim,
                                "doti does not follow or add symlinks".to_string(),
                            ),
                        ],
                    )
                }
                Ok(m) if m.is_file() => read_preview(&path, "Preview", Some("untracked".into())),
                Ok(_) => PreviewData::notice(
                    "Preview",
                    vec![(Tone::Dim, "not a regular file".to_string())],
                ),
                Err(e) => PreviewData::notice(
                    "Preview",
                    vec![(Tone::Bad, format!("cannot read: {}", safe(&e.to_string())))],
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;
    use crate::tui::state::Tab;
    use crate::tui::testkit::rp;

    fn preview_effect(rel: &str, generation: u64) -> Effect {
        Effect::Preview {
            key: PreviewKey {
                tab: Tab::Tracked,
                rel: rp(rel),
            },
            generation,
            entry: None,
        }
    }

    fn core_for(fx: &Fixture) -> Core {
        Core::new(
            fx.env(),
            Config::default(),
            IgnoreSet::new(&[]).unwrap(),
            Arc::new(AtomicBool::new(false)),
        )
    }

    #[test]
    fn only_the_newest_preview_request_survives() {
        let mut q: VecDeque<Effect> = VecDeque::new();
        q.push_back(preview_effect("a", 1));
        q.push_back(Effect::Scan);
        q.push_back(preview_effect("b", 2));
        q.push_back(preview_effect("c", 3));
        drop_superseded_previews(&mut q);
        let names: Vec<String> = q.iter().map(crate::tui::testkit::effect_name).collect();
        assert_eq!(names, ["Scan", "Preview(c)"]);
    }

    #[test]
    fn the_worker_thread_answers_scans_and_listings() {
        let fx = Fixture::new()
            .repo(".bashrc", "x\n")
            .system(".bashrc", "x\n")
            .system(".profile", "p\n");
        let (tx, rx) = spawn(core_for(&fx)).unwrap();
        tx.send(Effect::Scan).unwrap();
        tx.send(Effect::ListDir {
            dir: None,
            show_all: false,
        })
        .unwrap();
        let first = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let second = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        match (first, second) {
            (Msg::Scanned(snap), Msg::Listed { result, .. }) => {
                assert_eq!(snap.len(), 1);
                let kids = result.unwrap();
                assert!(kids.iter().any(|c| c.rel == rp(".profile")));
                assert!(
                    kids.iter().all(|c| c.rel != rp(".bashrc")),
                    "tracked files are not untracked"
                );
            }
            _ => panic!("unexpected message order"),
        }
        drop(tx);
    }

    #[test]
    fn m3_differing_non_utf8_files_are_not_shown_as_identical() {
        let fx = Fixture::new()
            .repo_bytes("bin.cfg", b"caf\xe9 one\n")
            .system_bytes("bin.cfg", b"caf\xe9 two\n");
        let mut core = core_for(&fx);
        let snap = core.scan();
        let entry = snap.get(&rp("bin.cfg")).unwrap();
        let key = PreviewKey {
            tab: Tab::Tracked,
            rel: rp("bin.cfg"),
        };
        let data = build_preview(&fx.env(), &key, Some(entry));
        match data.body {
            PreviewBody::Diff(lines) => {
                assert!(
                    lines.iter().any(|l| l.text.contains("one"))
                        && lines.iter().any(|l| l.text.contains("two"))
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn binary_and_empty_and_large_files_get_one_line_notices() {
        let big = "x".repeat(300 * 1024);
        let fx = Fixture::new()
            .system_bytes("blob", &[0u8, 1, 2, 3])
            .system("empty", "")
            .system("big.txt", &big);
        let core = core_for(&fx);
        let _ = core;
        let key = |r: &str| PreviewKey {
            tab: Tab::Untracked,
            rel: rp(r),
        };
        match build_preview(&fx.env(), &key("blob"), None).body {
            PreviewBody::Notice(l) => assert!(l[0].1.contains("binary")),
            other => panic!("{other:?}"),
        }
        match build_preview(&fx.env(), &key("empty"), None).body {
            PreviewBody::Notice(l) => assert!(l[0].1.contains("empty")),
            other => panic!("{other:?}"),
        }
        match build_preview(&fx.env(), &key("big.txt"), None).body {
            PreviewBody::Text { note, .. } => assert!(note.unwrap().contains("truncated")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn untracked_symlinks_and_fifos_are_never_opened() {
        let fx = Fixture::new().symlink(".vimrc", "elsewhere").fifo("pipe");
        let key = |r: &str| PreviewKey {
            tab: Tab::Untracked,
            rel: rp(r),
        };
        match build_preview(&fx.env(), &key(".vimrc"), None).body {
            PreviewBody::Notice(l) => assert!(l[0].1.contains("elsewhere")),
            other => panic!("{other:?}"),
        }
        // Would hang forever if the FIFO were opened for reading.
        match build_preview(&fx.env(), &key("pipe"), None).body {
            PreviewBody::Notice(_) => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn plans_are_built_by_kind() {
        let fx = Fixture::new()
            .repo("a", "1\n")
            .system("a", "2\n")
            .system("new", "n\n");
        let mut core = core_for(&fx);
        let snap = Arc::new(core.scan());
        let build = |core: &mut Core, kind, rel: &str| match core.handle(Effect::BuildPlan {
            kind,
            targets: vec![rp(rel)],
            snapshot: snap.clone(),
        }) {
            Some(Msg::Planned(p)) => p.unwrap(),
            _ => panic!(),
        };
        assert_eq!(build(&mut core, OpKind::Apply, "a").ops.len(), 1);
        assert_eq!(build(&mut core, OpKind::Pull, "a").ops.len(), 1);
        assert_eq!(build(&mut core, OpKind::Untrack, "a").ops.len(), 1);
        assert_eq!(build(&mut core, OpKind::Add, "new").ops.len(), 1);
    }
}
