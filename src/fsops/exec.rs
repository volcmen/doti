//! Executing a plan: re-check fingerprints, back up, write, record state.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::backup::{Action, BackupBatch, Side};
use super::plan::{OpKind, Plan, PlannedOp, SCAN_LIMIT};
use super::replace::{ReplaceError, ReplaceOpts, is_sensitive_path, replace_file};
use crate::config::Config;
use crate::env::Env;
use crate::model::relpath::RelPath;
use crate::model::status::Fingerprint;
use crate::model::synced::SyncState;
use crate::secrets::scan_text;
use crate::util::{hash_file, open_regular};

const CHANGED: &str = "changed since planned";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Skipped(String),
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Id of the backup batch created by this run, if anything was saved or created.
    pub backup_id: Option<String>,
    pub results: Vec<(RelPath, OpKind, Outcome)>,
    /// Problems outside any single op (manifest or sync-state writes).
    pub errors: Vec<String>,
    /// The cancel flag stopped the run early.
    pub cancelled: bool,
}

impl Report {
    fn count(&self, f: impl Fn(&Outcome) -> bool) -> usize {
        self.results.iter().filter(|(_, _, o)| f(o)).count()
    }

    pub fn done(&self) -> usize {
        self.count(|o| matches!(o, Outcome::Done))
    }

    pub fn skipped(&self) -> usize {
        self.count(|o| matches!(o, Outcome::Skipped(_)))
    }

    pub fn failed(&self) -> usize {
        self.count(|o| matches!(o, Outcome::Failed(_)))
    }

    /// Skipped because the file changed after planning.
    pub fn changed_since_planned(&self) -> usize {
        self.count(|o| matches!(o, Outcome::Skipped(r) if r == CHANGED))
    }
}

/// Remove now-empty directories along `rel`'s own ancestor chain, nearest first,
/// stopping at `root` or at the first directory that is not empty.
pub(crate) fn remove_empty_parents(root: &Path, rel: &RelPath) {
    for ancestor in rel.ancestors() {
        if fs::remove_dir(root.join(&ancestor)).is_err() {
            break;
        }
    }
}

fn content_has_secret(path: &Path, name: Option<&str>) -> bool {
    let Ok((file, meta)) = open_regular(path) else {
        return false;
    };
    if meta.len() > SCAN_LIMIT {
        return false;
    }
    let mut buf = Vec::new();
    if file.take(SCAN_LIMIT).read_to_end(&mut buf).is_err() {
        return false;
    }
    !scan_text(&String::from_utf8_lossy(&buf), name).is_empty()
}

/// Run every op in order. One failure never aborts the batch. Each op's
/// fingerprints are re-checked first; a mismatch is `Skipped("changed since planned")`.
/// `sync` is updated and persisted when it changed.
pub fn execute(
    env: &Env,
    config: &Config,
    sync: &mut SyncState,
    plan: &Plan,
    cancel: Option<&AtomicBool>,
) -> Report {
    execute_with_hook(env, config, sync, plan, cancel, &mut |_| {})
}

/// [`execute`] with a callback after each op (index into `plan.ops`); lets
/// tests flip the cancel flag at an exact point.
fn execute_with_hook(
    env: &Env,
    config: &Config,
    sync: &mut SyncState,
    plan: &Plan,
    cancel: Option<&AtomicBool>,
    after_op: &mut dyn FnMut(usize),
) -> Report {
    let mut report = Report::default();
    let mut batch = BackupBatch::new(env);
    for (i, op) in plan.ops.iter().enumerate() {
        if report.cancelled || cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            report.cancelled = true;
            report.results.push((
                op.rel.clone(),
                op.kind,
                Outcome::Skipped("cancelled".into()),
            ));
            continue;
        }
        let outcome = run_op(env, op, &mut batch, sync, &mut report.errors);
        report.results.push((op.rel.clone(), op.kind, outcome));
        after_op(i);
    }
    report.backup_id = batch.commit(config.backup.keep);
    if sync.is_dirty()
        && let Err(e) = sync.save(env)
    {
        report.errors.push(format!("cannot save sync state: {e}"));
    }
    report
}

fn replace_outcome(e: ReplaceError) -> Outcome {
    match e {
        ReplaceError::SourceChanged(_) | ReplaceError::DestinationChanged(_) => {
            Outcome::Skipped(CHANGED.into())
        }
        other => Outcome::Failed(other.to_string()),
    }
}

fn capture(path: &Path) -> Result<Fingerprint, Outcome> {
    Fingerprint::capture(path).map_err(|e| Outcome::Failed(format!("{}: {e}", path.display())))
}

fn run_op(
    env: &Env,
    op: &PlannedOp,
    batch: &mut BackupBatch,
    sync: &mut SyncState,
    errors: &mut Vec<String>,
) -> Outcome {
    let (src, dst, dst_side) = match op.kind {
        OpKind::Apply => (
            env.repo_home.join(&op.rel),
            env.home.join(&op.rel),
            Side::System,
        ),
        OpKind::Pull | OpKind::Add => (
            env.home.join(&op.rel),
            env.repo_home.join(&op.rel),
            Side::Repo,
        ),
        OpKind::Untrack => {
            let p = env.repo_home.join(&op.rel);
            return run_untrack(env, op, &p, batch, sync, errors);
        }
    };

    match capture(&src) {
        Ok(fp) if fp == op.src => {}
        Ok(_) => return Outcome::Skipped(CHANGED.into()),
        Err(o) => return o,
    }
    match (capture(&dst), &op.dst) {
        (Ok(fp), Some(planned)) if fp == *planned => {}
        (Ok(fp), None) if fp.is_missing() => {}
        (Ok(_), _) => return Outcome::Skipped(CHANGED.into()),
        (Err(o), _) => return o,
    }

    let creating = op.dst.is_none();
    // Recorded with the entry so undo can recognise a write whose finish
    // record was lost in a crash. `src` is pinned by its fingerprint.
    let intended = hash_file(&src).ok();
    let entry = if creating {
        batch.begin_created_with(dst_side, &op.rel, intended)
    } else {
        batch.begin_save_with(
            dst_side,
            &op.rel,
            Action::Overwritten,
            &dst,
            op.dst.as_ref(),
            intended,
        )
    };
    let idx = match entry {
        Ok(i) => i,
        Err(e) => return Outcome::Failed(format!("backup failed, nothing changed: {e}")),
    };

    let sensitive = creating
        && (is_sensitive_path(&op.rel) || content_has_secret(&src, op.rel.file_name().to_str()));
    let opts = ReplaceOpts {
        expect_src: Some(&op.src),
        expect_dst: Some(op.dst.as_ref()),
        sensitive,
        mode: None,
    };
    match replace_file(&src, &dst, &opts) {
        Ok(hash) => {
            if let Err(e) = batch.finish(idx, Some(hash)) {
                errors.push(format!("{}: cannot update backup manifest: {e}", op.rel));
            }
            sync.record(&op.rel, hash);
            Outcome::Done
        }
        Err(e) => {
            batch.abandon(idx);
            replace_outcome(e)
        }
    }
}

fn run_untrack(
    env: &Env,
    op: &PlannedOp,
    path: &Path,
    batch: &mut BackupBatch,
    sync: &mut SyncState,
    errors: &mut Vec<String>,
) -> Outcome {
    match capture(path) {
        Ok(fp) if fp == op.src && fp.kind.is_file() => {}
        Ok(_) => return Outcome::Skipped(CHANGED.into()),
        Err(o) => return o,
    }
    let idx = match batch.begin_save(Side::Repo, &op.rel, Action::Removed, path, Some(&op.src)) {
        Ok(i) => i,
        Err(e) => return Outcome::Failed(format!("backup failed, nothing removed: {e}")),
    };
    match fs::remove_file(path) {
        Ok(()) => {
            if let Err(e) = batch.finish(idx, None) {
                errors.push(format!("{}: cannot update backup manifest: {e}", op.rel));
            }
            remove_empty_parents(&env.repo_home, &op.rel);
            sync.remove(&op.rel);
            Outcome::Done
        }
        Err(e) => {
            batch.abandon(idx);
            Outcome::Failed(format!("{}: {e}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::backup::{batch_ids, execute_undo, plan_undo};
    use crate::fsops::plan::{plan_add, plan_apply, plan_pull, plan_untrack};
    use crate::model::snapshot::scan_tracked;
    use crate::testsupport::Fixture;
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    struct Ctx {
        _fx: Fixture,
        env: Env,
        cfg: Config,
        sync: SyncState,
    }

    fn ctx(fx: Fixture) -> Ctx {
        let env = fx.env();
        Ctx {
            _fx: fx,
            env,
            cfg: Config::default(),
            sync: SyncState::new(),
        }
    }

    impl Ctx {
        fn snap(&mut self) -> crate::model::snapshot::Snapshot {
            scan_tracked(&self.env, &mut self.sync)
        }

        fn run(&mut self, plan: &Plan) -> Report {
            execute(&self.env, &self.cfg, &mut self.sync, plan, None)
        }

        fn read(&self, side: Side, rel: &str) -> String {
            fs::read_to_string(side.path(&self.env, &rp(rel))).unwrap()
        }
    }

    #[test]
    fn apply_overwrites_backs_up_records_state_and_keeps_mode() {
        let mut c = ctx(Fixture::new()
            .repo(".netrc", "NEW")
            .system(".netrc", "OLD")
            .mode(".netrc", 0o600));
        fs::set_permissions(
            c.env.repo_home.join(".netrc"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let snap = c.snap();
        let rep = c.run(&plan_apply(&snap, &[rp(".netrc")]));
        assert_eq!(
            (rep.done(), rep.skipped(), rep.failed()),
            (1, 0, 0),
            "{rep:?}"
        );
        assert_eq!(c.read(Side::System, ".netrc"), "NEW");
        assert_eq!(
            mode(&c.env.home.join(".netrc")),
            0o600,
            "H1: 600 target stays 600"
        );
        let id = rep.backup_id.unwrap();
        let saved = c.env.backups_dir().join(&id).join("system/.netrc");
        assert_eq!(fs::read_to_string(saved).unwrap(), "OLD");
        assert_eq!(c.sync.get(&rp(".netrc")), Some(&blake3::hash(b"NEW")));
        assert_eq!(
            SyncState::load(&c.env).get(&rp(".netrc")),
            Some(&blake3::hash(b"NEW")),
            "persisted"
        );
    }

    #[test]
    fn apply_to_absent_creates_and_records_created_batch() {
        let mut c = ctx(Fixture::new().repo("d/new", "x"));
        let snap = c.snap();
        let rep = c.run(&plan_apply(&snap, &[rp("d/new")]));
        assert_eq!(rep.done(), 1);
        assert_eq!(c.read(Side::System, "d/new"), "x");
        assert!(
            rep.backup_id.is_some(),
            "created-only batch is still written"
        );
        assert_eq!(c.sync.get(&rp("d/new")), Some(&blake3::hash(b"x")));
    }

    #[test]
    fn new_sensitive_files_are_created_private() {
        let mut c = ctx(Fixture::new()
            .repo(".ssh/config", "Host x")
            .repo(".config/app/plain", "nothing secret")
            .repo(
                ".config/app/with-secret",
                concat!("token = ghp_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6\n"),
            )
            .repo(".npmrc", "registry=x"));
        for r in [
            ".ssh/config",
            ".config/app/plain",
            ".config/app/with-secret",
            ".npmrc",
        ] {
            fs::set_permissions(c.env.repo_home.join(r), fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        let snap = c.snap();
        let all = [rp(".ssh"), rp(".config"), rp(".npmrc")];
        let rep = c.run(&plan_apply(&snap, &all));
        assert_eq!(rep.done(), 4, "{rep:?}");
        assert_eq!(mode(&c.env.home.join(".ssh/config")), 0o600);
        assert_eq!(mode(&c.env.home.join(".ssh")), 0o700);
        assert_eq!(mode(&c.env.home.join(".npmrc")), 0o600);
        assert_eq!(mode(&c.env.home.join(".config/app/with-secret")), 0o600);
        assert_eq!(mode(&c.env.home.join(".config/app/plain")), 0o644);
    }

    #[test]
    fn m7_backups_live_in_the_state_dir_never_next_to_the_original() {
        // The old `X.bak` next to the original was overwritten by the next
        // backup, picked up by include globs and listed as untracked.
        let mut c = ctx(Fixture::new()
            .repo("d/f", "NEW")
            .system("d/f", "OLD")
            .repo("g", "NEW")
            .system("g", "OLD"));
        let snap = c.snap();
        let rep1 = c.run(&plan_apply(&snap, &[rp("d/f")]));
        fs::write(c.env.repo_home.join("d/f"), "NEWER").unwrap();
        let snap = c.snap();
        let rep2 = c.run(&plan_apply(&snap, &[rp("d/f")]));
        let snap = c.snap();
        let plan = plan_pull(&c.env, &c.cfg, &snap, &[rp("g")]).unwrap();
        let rep3 = c.run(&plan);
        for root in [&c.env.home, &c.env.repo_home] {
            for e in walkdir::WalkDir::new(root) {
                let name = e.unwrap().file_name().to_string_lossy().into_owned();
                assert!(!name.ends_with(".bak") && !name.contains("doti"), "{name}");
            }
        }
        let ids = [rep1.backup_id, rep2.backup_id, rep3.backup_id];
        assert!(
            ids.iter().all(Option::is_some),
            "pull and apply both back up"
        );
        assert_eq!(
            ids.iter().flatten().collect::<BTreeSet<_>>().len(),
            3,
            "each run keeps its own batch"
        );
        let first = c
            .env
            .backups_dir()
            .join(ids[0].as_ref().unwrap())
            .join("system/d/f");
        assert_eq!(
            fs::read_to_string(first).unwrap(),
            "OLD",
            "an older backup is not overwritten"
        );
    }

    #[test]
    fn pull_overwrites_repo_and_backs_up_the_repo_side() {
        let mut c = ctx(Fixture::new()
            .repo("f", "old repo")
            .system("f", "new system"));
        let snap = c.snap();
        let plan = plan_pull(&c.env, &c.cfg, &snap, &[rp("f")]).unwrap();
        let rep = c.run(&plan);
        assert_eq!(rep.done(), 1);
        assert_eq!(c.read(Side::Repo, "f"), "new system");
        let saved = c
            .env
            .backups_dir()
            .join(rep.backup_id.unwrap())
            .join("repo/f");
        assert_eq!(fs::read_to_string(saved).unwrap(), "old repo");
        assert!(matches!(
            c.snap().get(&rp("f")).unwrap().status,
            crate::model::Status::Synced
        ));
    }

    #[test]
    fn add_copies_into_repo_and_undo_removes_it() {
        let mut c = ctx(Fixture::new().system(".config/new/a.conf", "A"));
        let snap = c.snap();
        let plan = plan_add(&c.env, &c.cfg, &snap, &[rp(".config/new")], None).unwrap();
        let rep = c.run(&plan);
        assert_eq!(rep.done(), 1);
        assert_eq!(c.read(Side::Repo, ".config/new/a.conf"), "A");
        assert!(c.sync.get(&rp(".config/new/a.conf")).is_some());
        let up = plan_undo(&c.env).unwrap();
        let ur = execute_undo(&c.env, &mut c.sync, &up);
        assert_eq!(ur.done(), 1);
        assert!(
            !c.env.repo_home.join(".config/new").exists(),
            "empty repo dirs cleaned"
        );
        assert!(c.env.repo_home.exists());
        assert_eq!(
            c.read(Side::System, ".config/new/a.conf"),
            "A",
            "system copy untouched"
        );
    }

    #[test]
    fn add_never_overwrites_a_repo_file_that_appeared_after_planning() {
        let mut c = ctx(Fixture::new().system("f", "S"));
        let snap = c.snap();
        let plan = plan_add(&c.env, &c.cfg, &snap, &[rp("f")], None).unwrap();
        fs::write(c.env.repo_home.join("f"), "someone else's").unwrap();
        let rep = c.run(&plan);
        assert_eq!(rep.skipped(), 1);
        assert_eq!(c.read(Side::Repo, "f"), "someone else's");
        assert!(rep.backup_id.is_none());
    }

    #[test]
    fn untrack_removes_only_own_empty_ancestors_and_backs_up_first() {
        // M8: the old bulk delete removed every empty dir under repo/home.
        let mut c = ctx(Fixture::new()
            .repo("a/b/only", "1")
            .repo("a/keep", "1")
            .repo("x/y/only2", "1"));
        fs::create_dir_all(c.env.repo_home.join("unrelated/empty")).unwrap();
        let snap = c.snap();
        let rep = c.run(&plan_untrack(&snap, &[rp("a/b/only"), rp("x/y/only2")]));
        assert_eq!(rep.done(), 2);
        assert!(!c.env.repo_home.join("a/b").exists());
        assert!(c.env.repo_home.join("a/keep").exists());
        assert!(!c.env.repo_home.join("x").exists());
        assert!(
            c.env.repo_home.join("unrelated/empty").is_dir(),
            "M8: unrelated empty dir untouched"
        );
        assert!(c.env.repo_home.is_dir(), "stops at repo_home");
        let id = rep.backup_id.unwrap();
        assert_eq!(
            fs::read_to_string(c.env.backups_dir().join(id).join("repo/a/b/only")).unwrap(),
            "1"
        );
        assert!(c.sync.get(&rp("a/b/only")).is_none());
    }

    #[test]
    fn m8_untrack_does_not_follow_symlinked_directories() {
        let mut c = ctx(Fixture::new().repo("d/f", "1").system("outside/keep", "x"));
        // an empty real directory reached only through a symlink must survive
        fs::create_dir_all(c.env.home.join("outside/empty")).unwrap();
        std::os::unix::fs::symlink(c.env.home.join("outside"), c.env.repo_home.join("link"))
            .unwrap();
        let snap = c.snap();
        let rep = c.run(&plan_untrack(&snap, &[rp("d/f")]));
        assert_eq!(rep.done(), 1);
        assert!(c.env.home.join("outside/empty").is_dir());
        assert!(
            fs::symlink_metadata(c.env.repo_home.join("link"))
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn untrack_then_undo_restores_content_and_mode() {
        let mut c = ctx(Fixture::new()
            .repo("dir/f", "precious")
            .repo_mode("dir/f", 0o640));
        let snap = c.snap();
        let rep = c.run(&plan_untrack(&snap, &[rp("dir")]));
        assert_eq!(rep.done(), 1);
        assert!(!c.env.repo_home.join("dir").exists());
        let up = plan_undo(&c.env).unwrap();
        let ur = execute_undo(&c.env, &mut c.sync, &up);
        assert_eq!(ur.done(), 1, "{ur:?}");
        assert_eq!(c.read(Side::Repo, "dir/f"), "precious");
        assert_eq!(mode(&c.env.repo_home.join("dir/f")), 0o640);
    }

    #[test]
    fn m4_toctou_system_edit_after_plan_is_skipped_not_overwritten() {
        let mut c = ctx(Fixture::new().repo("f", "repo").system("f", "sys"));
        let snap = c.snap();
        let plan = plan_apply(&snap, &[rp("f")]);
        fs::write(
            c.env.home.join("f"),
            "user edit made after the diff was shown",
        )
        .unwrap();
        let rep = c.run(&plan);
        assert_eq!(rep.changed_since_planned(), 1);
        assert_eq!(
            c.read(Side::System, "f"),
            "user edit made after the diff was shown"
        );
        assert!(rep.backup_id.is_none());
    }

    #[test]
    fn m4_toctou_repo_edit_after_plan_is_skipped_for_apply_and_pull() {
        let mut c = ctx(Fixture::new().repo("f", "repo").system("f", "sys"));
        let snap = c.snap();
        let apply = plan_apply(&snap, &[rp("f")]);
        let pull = plan_pull(&c.env, &c.cfg, &snap, &[rp("f")]).unwrap();
        fs::write(c.env.repo_home.join("f"), "repo edited").unwrap();
        assert_eq!(c.run(&apply).changed_since_planned(), 1);
        assert_eq!(c.run(&pull).changed_since_planned(), 1);
        assert_eq!(c.read(Side::System, "f"), "sys");
        assert_eq!(c.read(Side::Repo, "f"), "repo edited");
    }

    #[test]
    fn m4_toctou_dst_appearing_where_absent_was_planned_is_skipped() {
        let mut c = ctx(Fixture::new().repo("f", "repo"));
        let snap = c.snap();
        let plan = plan_apply(&snap, &[rp("f")]);
        fs::write(c.env.home.join("f"), "appeared").unwrap();
        assert_eq!(c.run(&plan).changed_since_planned(), 1);
        assert_eq!(c.read(Side::System, "f"), "appeared");
    }

    #[test]
    fn m4_toctou_untrack_of_a_file_edited_since_is_skipped() {
        let mut c = ctx(Fixture::new().repo("f", "v1"));
        let snap = c.snap();
        let plan = plan_untrack(&snap, &[rp("f")]);
        fs::write(c.env.repo_home.join("f"), "v2 uncommitted work").unwrap();
        assert_eq!(c.run(&plan).changed_since_planned(), 1);
        assert_eq!(c.read(Side::Repo, "f"), "v2 uncommitted work");
    }

    #[test]
    fn c1_executing_the_same_plan_twice_cannot_do_it_again() {
        // Key repeat on a destructive action: the second run finds changed files.
        let mut c = ctx(Fixture::new()
            .repo("a", "1")
            .repo("b", "2")
            .system("a", "x")
            .system("b", "y"));
        let snap = c.snap();
        let plan = plan_untrack(&snap, &[rp("a"), rp("b")]);
        assert_eq!(c.run(&plan).done(), 2);
        let again = c.run(&plan);
        assert_eq!(again.done(), 0);
        assert_eq!(again.skipped(), 2);
        let apply = plan_apply(&c.snap(), &[]);
        assert!(apply.ops.is_empty());
    }

    #[test]
    fn c1_untrack_of_absent_entry_is_backed_up_and_undoable() {
        // The repo file was the only copy; the old code `remove_file`d it with no backup.
        let mut c = ctx(Fixture::new().repo("only-copy", "irreplaceable"));
        let snap = c.snap();
        let plan = plan_untrack(&snap, &[rp("only-copy")]);
        assert!(
            plan.warnings
                .iter()
                .any(|w| matches!(w, crate::fsops::Warning::OnlyCopy { .. }))
        );
        c.run(&plan);
        assert!(!c.env.repo_home.join("only-copy").exists());
        execute_undo(&c.env, &mut c.sync, &plan_undo(&c.env).unwrap());
        assert_eq!(c.read(Side::Repo, "only-copy"), "irreplaceable");
    }

    #[test]
    fn h1_symlink_swapped_in_after_plan_is_not_written_through() {
        let mut c = ctx(Fixture::new()
            .repo("f", "repo")
            .system("f", "sys")
            .system("victim", "precious"));
        let snap = c.snap();
        let plan = plan_apply(&snap, &[rp("f")]);
        fs::remove_file(c.env.home.join("f")).unwrap();
        std::os::unix::fs::symlink(c.env.home.join("victim"), c.env.home.join("f")).unwrap();
        let rep = c.run(&plan);
        assert_eq!(rep.done(), 0);
        assert_eq!(c.read(Side::System, "victim"), "precious");
    }

    #[test]
    fn h1_forged_plan_pointing_at_a_symlink_still_fails_in_replace_file() {
        // Defence in depth: even if the fingerprint matches, replace_file refuses.
        let mut c = ctx(Fixture::new()
            .repo("f", "repo")
            .system("victim", "precious")
            .symlink("f", "victim"));
        let mut plan = Plan::default();
        plan.ops.push(PlannedOp {
            kind: OpKind::Apply,
            rel: rp("f"),
            src: Fingerprint::capture(&c.env.repo_home.join("f")).unwrap(),
            dst: Some(Fingerprint::capture(&c.env.home.join("f")).unwrap()),
            overwrites: true,
        });
        let rep = c.run(&plan);
        assert_eq!(rep.failed(), 1, "{rep:?}");
        assert_eq!(c.read(Side::System, "victim"), "precious");
        assert!(rep.backup_id.is_none(), "failed op leaves no batch behind");
        assert!(batch_ids(&c.env).is_empty());
    }

    #[test]
    fn one_failure_does_not_abort_the_batch() {
        let mut c = ctx(Fixture::new()
            .repo("a", "1")
            .repo("blocker/f", "2")
            .repo("c", "3"));
        let snap = c.snap();
        let plan = plan_apply(&snap, &[rp("a"), rp("blocker"), rp("c")]);
        // make the middle destination impossible after planning
        fs::write(c.env.home.join("blocker"), "i am a file").unwrap();
        let rep = c.run(&plan);
        assert_eq!(rep.done(), 2, "{rep:?}");
        assert_eq!(rep.failed(), 1);
        let failed = rep
            .results
            .iter()
            .find(|r| matches!(r.2, Outcome::Failed(_)))
            .unwrap();
        assert_eq!(failed.0, rp("blocker/f"));
        assert_eq!(c.read(Side::System, "c"), "3");
    }

    #[test]
    fn cancel_flag_stops_before_the_next_op() {
        let mut c = ctx(Fixture::new().repo("a", "1").repo("b", "2"));
        let snap = c.snap();
        let plan = plan_apply(&snap, &[rp("a"), rp("b")]);
        let flag = AtomicBool::new(true);
        let rep = execute(&c.env, &c.cfg, &mut c.sync, &plan, Some(&flag));
        assert!(rep.cancelled);
        assert_eq!(rep.skipped(), 2);
        assert!(!c.env.home.join("a").exists());
    }

    #[test]
    fn cancelling_mid_run_stops_before_the_next_op_and_the_manifest_lists_what_ran() {
        let mut c = ctx(Fixture::new()
            .repo("a", "1")
            .system("a", "old-a")
            .repo("b", "2")
            .system("b", "old-b")
            .repo("c", "3")
            .system("c", "old-c"));
        let snap = c.snap();
        let plan = plan_apply(&snap, &[rp("a"), rp("b"), rp("c")]);
        assert_eq!(plan.ops.len(), 3);
        let flag = AtomicBool::new(false);
        let rep = execute_with_hook(&c.env, &c.cfg, &mut c.sync, &plan, Some(&flag), &mut |i| {
            if i == 0 {
                flag.store(true, Ordering::Relaxed);
            }
        });
        assert!(rep.cancelled);
        assert_eq!((rep.done(), rep.skipped(), rep.failed()), (1, 2, 0));
        assert_eq!(c.read(Side::System, "a"), "1");
        assert_eq!(c.read(Side::System, "b"), "old-b", "never started");
        assert_eq!(c.read(Side::System, "c"), "old-c", "never started");
        // every completed op is recorded, and undoing restores exactly that
        let up = plan_undo(&c.env).unwrap();
        assert_eq!(up.batch_id, rep.backup_id.clone().unwrap());
        assert_eq!(up.items.len(), 1);
        assert_eq!(up.items[0].rel, rp("a"));
        assert_eq!(up.restorable(), 1);
        // no temp files anywhere
        for dir in [&c.env.home, &c.env.repo_home, &c.env.backups_dir()] {
            let mut stack = vec![dir.to_path_buf()];
            while let Some(d) = stack.pop() {
                for e in fs::read_dir(&d).unwrap().flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    assert!(!name.starts_with(".doti-tmp"), "leftover {name} in {d:?}");
                    if e.file_type().unwrap().is_dir() {
                        stack.push(e.path());
                    }
                }
            }
        }
    }

    #[test]
    fn nothing_saved_and_nothing_created_means_no_batch() {
        let mut c = ctx(Fixture::new().repo("f", "x").system("f", "x"));
        let snap = c.snap();
        let rep = c.run(&plan_apply(&snap, &[rp("f")]));
        assert!(rep.results.is_empty());
        assert!(rep.backup_id.is_none());
        assert!(batch_ids(&c.env).is_empty());
    }

    #[test]
    fn no_temp_files_are_left_anywhere_after_a_mixed_run() {
        let mut c = ctx(Fixture::new()
            .repo("a/x", "1")
            .repo("a/y", "2")
            .system("a/x", "old"));
        let snap = c.snap();
        c.run(&plan_apply(&snap, &[rp("a")]));
        for root in [&c.env.home, &c.env.repo_home] {
            for e in walkdir::WalkDir::new(root) {
                let e = e.unwrap();
                assert!(
                    !e.file_name().to_string_lossy().starts_with(".doti-tmp-"),
                    "{:?}",
                    e.path()
                );
            }
        }
    }

    #[test]
    fn apply_round_trip_with_undo_restores_overwritten_and_removes_created() {
        let mut c = ctx(Fixture::new()
            .repo("over", "NEW")
            .system("over", "OLD")
            .repo("fresh", "F"));
        let snap = c.snap();
        let rep = c.run(&plan_apply(&snap, &[rp("over"), rp("fresh")]));
        assert_eq!(rep.done(), 2);
        let up = plan_undo(&c.env).unwrap();
        assert_eq!(up.batch_id, rep.backup_id.clone().unwrap());
        let ur = execute_undo(&c.env, &mut c.sync, &up);
        assert_eq!((ur.done(), ur.skipped(), ur.failed()), (2, 0, 0), "{ur:?}");
        assert_eq!(c.read(Side::System, "over"), "OLD");
        assert!(!c.env.home.join("fresh").exists());
        assert!(c.sync.get(&rp("over")).is_none());
        assert!(c.sync.get(&rp("fresh")).is_none());
        assert!(plan_undo(&c.env).is_err(), "single level per batch");
    }

    #[test]
    fn report_helpers_and_send() {
        fn ok<T: Send + Clone + std::fmt::Debug>() {}
        ok::<Report>();
        let r = Report {
            results: vec![
                (rp("a"), OpKind::Apply, Outcome::Done),
                (rp("b"), OpKind::Apply, Outcome::Skipped(CHANGED.into())),
                (rp("c"), OpKind::Pull, Outcome::Failed("x".into())),
            ],
            ..Report::default()
        };
        assert_eq!(
            (r.done(), r.skipped(), r.failed(), r.changed_since_planned()),
            (1, 1, 1, 1)
        );
        let _ = &Fixture::new();
    }
}
