//! Plans: what an action would do, computed from a `Snapshot` without writing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, bail};

use super::walk::{IgnoreSet, collect_files};
use crate::config::Config;
use crate::env::Env;
use crate::model::relpath::RelPath;
use crate::model::snapshot::{Entry, Snapshot};
use crate::model::status::{Blocked, Drift, FileKind, Fingerprint, Status};
use crate::secrets::{AllowList, scan_text};
use crate::util::open_regular;

/// Files up to this size are scanned for secrets when planning Pull/Add.
pub const SCAN_LIMIT: u64 = 1024 * 1024;
const BINARY_SNIFF: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpKind {
    /// repo -> system
    Apply,
    /// system -> repo
    Pull,
    /// system -> repo, new file
    Add,
    /// remove the repo file
    Untrack,
}

impl OpKind {
    pub fn label(self) -> &'static str {
        match self {
            OpKind::Apply => "apply",
            OpKind::Pull => "pull",
            OpKind::Add => "add",
            OpKind::Untrack => "untrack",
        }
    }
}

/// One file operation with the fingerprints it was planned against.
///
/// * `Apply`: `src` = repo file, `dst` = system file (`None`: must still be missing).
/// * `Pull`: `src` = system file, `dst` = repo file.
/// * `Add`: `src` = system file, `dst` = `None` (the repo path must still be missing).
/// * `Untrack`: `src` = the repo file that will be removed; `dst` is `None` and unused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedOp {
    pub kind: OpKind,
    pub rel: RelPath,
    pub src: Fingerprint,
    pub dst: Option<Fingerprint>,
    /// An existing destination file will be replaced.
    pub overwrites: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Warning {
    Secret {
        rel: RelPath,
        rule: String,
        line: usize,
    },
    Large {
        rel: RelPath,
        bytes: u64,
    },
    Binary {
        rel: RelPath,
    },
    NotScanned {
        rel: RelPath,
    },
    /// Apply where drift is SystemChanged, Both or Unknown. `unknown` is set
    /// when there is no sync history, so nobody can tell which side changed.
    OverwritesSystemEdits {
        rel: RelPath,
        unknown: bool,
    },
    /// Pull where drift is RepoChanged, Both or Unknown (see above).
    OverwritesRepoEdits {
        rel: RelPath,
        unknown: bool,
    },
    /// Untrack of an Absent entry: the repo holds the only copy.
    OnlyCopy {
        rel: RelPath,
    },
    Skipped {
        rel: RelPath,
        reason: String,
    },
}

impl Warning {
    pub fn rel(&self) -> &RelPath {
        match self {
            Warning::Secret { rel, .. }
            | Warning::Large { rel, .. }
            | Warning::Binary { rel }
            | Warning::NotScanned { rel }
            | Warning::OverwritesSystemEdits { rel, .. }
            | Warning::OverwritesRepoEdits { rel, .. }
            | Warning::OnlyCopy { rel }
            | Warning::Skipped { rel, .. } => rel,
        }
    }

    pub fn is_overwrite_warning(&self) -> bool {
        matches!(
            self,
            Warning::OverwritesSystemEdits { .. } | Warning::OverwritesRepoEdits { .. }
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub ops: Vec<PlannedOp>,
    pub warnings: Vec<Warning>,
}

impl Plan {
    /// Any overwrite or any Untrack.
    pub fn is_destructive(&self) -> bool {
        self.ops
            .iter()
            .any(|o| o.overwrites || o.kind == OpKind::Untrack)
    }

    /// Only a single warning-free `Add` runs without asking: writing into
    /// `$HOME` (any `Apply`) is never implicit.
    pub fn needs_confirm(&self) -> bool {
        self.is_destructive()
            || !self.warnings.is_empty()
            || self.ops.len() > 1
            || self.ops.iter().any(|o| o.kind == OpKind::Apply)
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Warnings that are not `Skipped` notes.
    pub fn warnings_for<'a>(&'a self, rel: &'a RelPath) -> impl Iterator<Item = &'a Warning> {
        self.warnings.iter().filter(move |w| w.rel() == rel)
    }

    /// CLI `-y` without `--force`: remove every op that carries an
    /// `Overwrites*` warning and report each as `Skipped`. Returns the dropped paths.
    pub fn drop_ops_with_overwrite_warnings(&mut self) -> Vec<RelPath> {
        let flagged: BTreeSet<RelPath> = self
            .warnings
            .iter()
            .filter(|w| w.is_overwrite_warning())
            .map(|w| w.rel().clone())
            .collect();
        self.ops.retain(|o| !flagged.contains(&o.rel));
        self.warnings.retain(|w| !w.is_overwrite_warning());
        let mut dropped = Vec::new();
        for rel in flagged {
            self.warnings.retain(|w| w.rel() != &rel);
            self.warnings.push(Warning::Skipped {
                rel: rel.clone(),
                reason: "would overwrite changes made on the other side (use --force)".into(),
            });
            dropped.push(rel);
        }
        dropped
    }

    fn skip(&mut self, rel: &RelPath, reason: impl Into<String>) {
        self.warnings.push(Warning::Skipped {
            rel: rel.clone(),
            reason: reason.into(),
        });
    }
}

fn op_from_entry(kind: OpKind, e: &Entry) -> PlannedOp {
    match kind {
        OpKind::Apply => PlannedOp {
            kind,
            rel: e.rel.clone(),
            src: e.repo.clone(),
            dst: (!e.system.is_missing()).then(|| e.system.clone()),
            overwrites: !e.system.is_missing(),
        },
        OpKind::Pull => PlannedOp {
            kind,
            rel: e.rel.clone(),
            src: e.system.clone(),
            dst: Some(e.repo.clone()),
            overwrites: true,
        },
        _ => PlannedOp {
            kind,
            rel: e.rel.clone(),
            src: e.repo.clone(),
            dst: None,
            overwrites: false,
        },
    }
}

/// Entries selected by `targets`; targets that match nothing become `Skipped`.
fn select<'a>(
    snapshot: &'a Snapshot,
    targets: &[RelPath],
    plan: &mut Plan,
) -> BTreeMap<&'a RelPath, &'a Entry> {
    let mut out = BTreeMap::new();
    for t in targets {
        let mut any = false;
        for e in snapshot.entries_at_or_under(t) {
            any = true;
            out.insert(&e.rel, e);
        }
        if !any {
            plan.skip(t, "not tracked");
        }
    }
    out
}

/// repo -> system for entries that `Differ` or are `Absent`.
pub fn plan_apply(snapshot: &Snapshot, targets: &[RelPath]) -> Plan {
    let mut plan = Plan::default();
    for (rel, e) in select(snapshot, targets, &mut plan) {
        match &e.status {
            Status::Synced => {}
            Status::Blocked(b) => plan.skip(rel, b.reason()),
            Status::Absent => plan.ops.push(op_from_entry(OpKind::Apply, e)),
            Status::Differs(d) => {
                if matches!(d, Drift::SystemChanged | Drift::Both | Drift::Unknown) {
                    plan.warnings.push(Warning::OverwritesSystemEdits {
                        rel: rel.clone(),
                        unknown: *d == Drift::Unknown,
                    });
                }
                plan.ops.push(op_from_entry(OpKind::Apply, e));
            }
        }
    }
    plan
}

/// system -> repo for entries that `Differ`; scans the incoming content.
pub fn plan_pull(
    env: &Env,
    config: &Config,
    snapshot: &Snapshot,
    targets: &[RelPath],
) -> Result<Plan> {
    let allow = AllowList::from_config(config)?;
    let mut plan = Plan::default();
    for (rel, e) in select(snapshot, targets, &mut plan) {
        match &e.status {
            Status::Synced => {}
            Status::Blocked(b) => plan.skip(rel, b.reason()),
            Status::Absent => plan.skip(rel, "no system file"),
            Status::Differs(d) => {
                if matches!(d, Drift::RepoChanged | Drift::Both | Drift::Unknown) {
                    plan.warnings.push(Warning::OverwritesRepoEdits {
                        rel: rel.clone(),
                        unknown: *d == Drift::Unknown,
                    });
                }
                plan.ops.push(op_from_entry(OpKind::Pull, e));
                scan_incoming(&env.home.join(rel), rel, &allow, false, &mut plan.warnings);
            }
        }
    }
    Ok(plan)
}

/// Remove tracked files from the repo (the system copies are never touched).
pub fn plan_untrack(snapshot: &Snapshot, targets: &[RelPath]) -> Plan {
    let mut plan = Plan::default();
    for (rel, e) in select(snapshot, targets, &mut plan) {
        if !e.repo.kind.is_file() {
            plan.skip(
                rel,
                "repo entry is not a regular file; remove it by hand (e.g. git rm)",
            );
            continue;
        }
        if e.status == Status::Blocked(Blocked::SystemIsRepoFile) {
            plan.skip(
                rel,
                "the system path points into the repo (same file); untracking would delete the only copy",
            );
            continue;
        }
        if e.status == Status::Absent {
            plan.warnings.push(Warning::OnlyCopy { rel: rel.clone() });
        }
        plan.ops.push(op_from_entry(OpKind::Untrack, e));
    }
    plan
}

/// Start tracking untracked system files. Directories expand through
/// `collect_files`; an explicit target bypasses the ignore list for itself only.
pub fn plan_add(
    env: &Env,
    config: &Config,
    snapshot: &Snapshot,
    targets: &[RelPath],
    cancel: Option<&AtomicBool>,
) -> Result<Plan> {
    let allow = AllowList::from_config(config)?;
    let ignore = IgnoreSet::new(&config.untracked.ignore)?;
    let tracked: BTreeSet<RelPath> = snapshot.entries.keys().cloned().collect();
    let max = config.untracked.max_add_files;
    let mut plan = Plan::default();

    let mut files: BTreeSet<RelPath> = BTreeSet::new();
    for t in targets {
        if t.has_component(".git") || t.file_name() == ".gitkeep" {
            plan.skip(t, ".git paths and .gitkeep files are not tracked");
            continue;
        }
        let sys = env.home.join(t);
        if sys.starts_with(&env.repo) || sys.starts_with(&env.state_dir) {
            plan.skip(t, "inside the doti repo or state directory");
            continue;
        }
        let meta = match fs::symlink_metadata(&sys) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                plan.skip(t, "does not exist");
                continue;
            }
            Err(e) => {
                plan.skip(t, format!("cannot read: {e}"));
                continue;
            }
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            plan.skip(t, "symlinks are not added");
        } else if ft.is_dir() {
            let found = collect_files(env, &ignore, &tracked, t, max, cancel)?;
            if found.skipped > 0 {
                plan.skip(t, format!("{} unreadable entries skipped", found.skipped));
            }
            if found.files.is_empty() && found.skipped == 0 {
                plan.skip(
                    t,
                    "no files to add (everything below is already tracked or matches an ignore pattern)",
                );
            }
            files.extend(found.files);
        } else if ft.is_file() {
            files.insert(t.clone());
        } else {
            plan.skip(t, "not a regular file");
        }
        if files.len() > max {
            bail!(
                "refusing to add more than {max} files (found {}+; limit is untracked.max_add_files)",
                files.len()
            );
        }
    }

    for rel in files {
        if tracked.contains(&rel) {
            plan.skip(&rel, "already tracked");
            continue;
        }
        let repo_path = env.repo_home.join(&rel);
        match fs::symlink_metadata(&repo_path) {
            Ok(_) => {
                plan.skip(&rel, "already exists in the repo");
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                plan.skip(&rel, format!("cannot inspect repo path: {e}"));
                continue;
            }
        }
        let sys = env.home.join(&rel);
        let fp = match Fingerprint::capture(&sys) {
            Ok(fp) if matches!(fp.kind, FileKind::File { .. }) => fp,
            Ok(_) => {
                plan.skip(&rel, "not a regular file");
                continue;
            }
            Err(e) => {
                plan.skip(&rel, format!("cannot read: {e}"));
                continue;
            }
        };
        if fp.len > config.untracked.max_file_bytes {
            plan.warnings.push(Warning::Large {
                rel: rel.clone(),
                bytes: fp.len,
            });
        }
        plan.ops.push(PlannedOp {
            kind: OpKind::Add,
            rel: rel.clone(),
            src: fp,
            dst: None,
            overwrites: false,
        });
        scan_incoming(&sys, &rel, &allow, true, &mut plan.warnings);
    }
    Ok(plan)
}

/// Read up to `SCAN_LIMIT`, then attach `Secret` / `NotScanned` (/ `Binary`) warnings.
fn scan_incoming(
    path: &Path,
    rel: &RelPath,
    allow: &AllowList,
    report_binary: bool,
    warnings: &mut Vec<Warning>,
) {
    let not_scanned = |w: &mut Vec<Warning>| w.push(Warning::NotScanned { rel: rel.clone() });
    let Ok((file, meta)) = open_regular(path) else {
        not_scanned(warnings);
        return;
    };
    if meta.len() > SCAN_LIMIT {
        not_scanned(warnings);
        return;
    }
    let mut buf = Vec::new();
    if file.take(SCAN_LIMIT + 1).read_to_end(&mut buf).is_err() || buf.len() as u64 > SCAN_LIMIT {
        not_scanned(warnings);
        return;
    }
    if crate::text::looks_binary(&buf[..buf.len().min(BINARY_SNIFF)]) {
        if report_binary {
            warnings.push(Warning::Binary { rel: rel.clone() });
        }
        not_scanned(warnings);
        return;
    }
    let text = String::from_utf8_lossy(&buf);
    let name = rel.file_name().to_str();
    for f in scan_text(&text, name) {
        if allow.is_allowed(rel.as_path(), f.rule_id) {
            continue;
        }
        warnings.push(Warning::Secret {
            rel: rel.clone(),
            rule: f.rule_id.to_string(),
            line: f.line,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AllowEntry;
    use crate::testsupport::Fixture;
    use std::os::unix::fs::PermissionsExt;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    fn has<F: Fn(&Warning) -> bool>(p: &Plan, f: F) -> bool {
        p.warnings.iter().any(f)
    }

    const FAKE_GH: &str = concat!("ghp_", "aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6");

    #[test]
    fn plan_types_are_send_clone_debug() {
        fn ok<T: Send + Clone + std::fmt::Debug>() {}
        ok::<Plan>();
        ok::<PlannedOp>();
        ok::<Warning>();
    }

    #[test]
    fn apply_takes_differs_and_absent_drops_synced_skips_blocked() {
        let fx = Fixture::new()
            .repo("synced", "a")
            .system("synced", "a")
            .repo("differs", "a")
            .system("differs", "b")
            .repo("absent", "a")
            .repo("blocked", "a")
            .symlink("blocked", "synced");
        let snap = fx.snapshot();
        let plan = plan_apply(
            &snap,
            &[rp("synced"), rp("differs"), rp("absent"), rp("blocked")],
        );
        let kinds: Vec<_> = plan
            .ops
            .iter()
            .map(|o| (o.rel.display(), o.overwrites, o.dst.is_some()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("absent".into(), false, false),
                ("differs".into(), true, true)
            ]
        );
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Skipped { rel, .. } if rel == &rp("blocked"))
        ));
        assert!(
            !has(&plan, |w| w.rel() == &rp("synced")),
            "synced is silently dropped"
        );
        assert!(plan.is_destructive() && plan.needs_confirm());
    }

    #[test]
    fn every_apply_needs_confirmation_but_a_clean_single_add_does_not() {
        let fx = Fixture::new().repo("f", "a");
        let plan = plan_apply(&fx.snapshot(), &[rp("f")]);
        assert_eq!(plan.ops.len(), 1);
        assert!(!plan.is_destructive());
        assert!(plan.needs_confirm(), "writing into $HOME is never implicit");
        let fx = Fixture::new().system("n", "a");
        let cfg = Config::default();
        let plan = plan_add(&fx.env(), &cfg, &fx.snapshot(), &[rp("n")], None).unwrap();
        assert_eq!(plan.ops.len(), 1);
        assert!(!plan.needs_confirm());
        let fx = Fixture::new().repo("f", "a").repo("g", "a");
        let plan = plan_apply(&fx.snapshot(), &[rp("f"), rp("g")]);
        assert!(plan.needs_confirm(), "more than one op");
    }

    #[test]
    fn directories_expand_to_tracked_entries_beneath_with_h5_scoping() {
        let fx = Fixture::new()
            .repo(".config/git/config", "a")
            .repo(".config/git-cliff/cliff.toml", "a")
            .repo(".config/git.bak", "a");
        let plan = plan_apply(&fx.snapshot(), &[rp(".config/git")]);
        let got: Vec<_> = plan.ops.iter().map(|o| o.rel.display()).collect();
        assert_eq!(got, [".config/git/config"]);
    }

    #[test]
    fn overlapping_targets_are_deduplicated() {
        let fx = Fixture::new().repo("d/a", "x").repo("d/b", "x");
        let plan = plan_apply(&fx.snapshot(), &[rp("d"), rp("d/a"), rp("d")]);
        assert_eq!(plan.ops.len(), 2);
    }

    #[test]
    fn untracked_target_is_reported_not_silently_dropped() {
        let fx = Fixture::new().repo("f", "x");
        let plan = plan_apply(&fx.snapshot(), &[rp("nope")]);
        assert!(plan.ops.is_empty());
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Skipped { reason, .. } if reason == "not tracked")
        ));
    }

    #[test]
    fn plan_copies_fingerprints_from_the_snapshot_without_restat() {
        let fx = Fixture::new().repo("f", "aaa").system("f", "bbb");
        let snap = fx.snapshot();
        let env = fx.env();
        // change the file after the snapshot: the plan must carry the OLD fingerprint
        fs::write(env.home.join("f"), "changed after scan, longer").unwrap();
        let plan = plan_apply(&snap, &[rp("f")]);
        assert_eq!(
            plan.ops[0].dst.as_ref().unwrap(),
            &snap.get(&rp("f")).unwrap().system
        );
        assert_ne!(
            plan.ops[0].dst.as_ref().unwrap(),
            &Fingerprint::capture(&env.home.join("f")).unwrap()
        );
    }

    #[test]
    fn overwrite_warnings_follow_drift() {
        use crate::model::synced::SyncState;
        let fx = Fixture::new().repo("f", "R2").system("f", "S2");
        let env = fx.env();
        let scan = |recorded: Option<&[u8]>| {
            let mut sync = SyncState::new();
            if let Some(r) = recorded {
                sync.record(&rp("f"), blake3::hash(r));
            }
            crate::model::snapshot::scan_tracked(&env, &mut sync)
        };
        let cfg = Config::default();
        // recorded == repo content: only the system changed
        let snap = scan(Some(b"R2"));
        assert!(has(&plan_apply(&snap, &[rp("f")]), |w| matches!(
            w,
            Warning::OverwritesSystemEdits { .. }
        )));
        let p = plan_pull(&env, &cfg, &snap, &[rp("f")]).unwrap();
        assert!(!has(&p, |w| matches!(
            w,
            Warning::OverwritesRepoEdits { .. }
        )));
        // recorded == system content: only the repo changed
        let snap = scan(Some(b"S2"));
        assert!(!has(&plan_apply(&snap, &[rp("f")]), |w| matches!(
            w,
            Warning::OverwritesSystemEdits { .. }
        )));
        let p = plan_pull(&env, &cfg, &snap, &[rp("f")]).unwrap();
        assert!(has(&p, |w| matches!(
            w,
            Warning::OverwritesRepoEdits { .. }
        )));
        // both
        let snap = scan(Some(b"old"));
        assert!(has(&plan_apply(&snap, &[rp("f")]), |w| matches!(
            w,
            Warning::OverwritesSystemEdits { .. }
        )));
        let p = plan_pull(&env, &cfg, &snap, &[rp("f")]).unwrap();
        assert!(has(&p, |w| matches!(
            w,
            Warning::OverwritesRepoEdits { .. }
        )));
        // unknown
        let snap = scan(None);
        assert!(has(&plan_apply(&snap, &[rp("f")]), |w| matches!(
            w,
            Warning::OverwritesSystemEdits { unknown: true, .. }
        )));
        let p = plan_pull(&env, &cfg, &snap, &[rp("f")]).unwrap();
        assert!(has(&p, |w| matches!(
            w,
            Warning::OverwritesRepoEdits { unknown: true, .. }
        )));
    }

    #[test]
    fn drop_ops_with_overwrite_warnings_turns_them_into_skips() {
        let fx = Fixture::new()
            .repo("f", "R2")
            .system("f", "S2")
            .repo("g", "x");
        let env = fx.env();
        let mut sync = crate::model::synced::SyncState::new();
        sync.record(&rp("f"), blake3::hash(b"R2"));
        let snap = crate::model::snapshot::scan_tracked(&env, &mut sync);
        let mut plan = plan_apply(&snap, &[rp("f"), rp("g")]);
        let dropped = plan.drop_ops_with_overwrite_warnings();
        assert_eq!(dropped, [rp("f")]);
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].rel, rp("g"));
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Skipped { rel, reason } if rel == &rp("f") && reason.contains("--force"))
        ));
        assert!(!has(&plan, |w| w.is_overwrite_warning()));
    }

    #[test]
    fn pull_takes_differs_only_skips_absent_and_blocked() {
        let fx = Fixture::new()
            .repo("differs", "a")
            .system("differs", "b")
            .repo("synced", "a")
            .system("synced", "a")
            .repo("absent", "a")
            .repo("blocked", "a")
            .symlink("blocked", "synced");
        let env = fx.env();
        let plan = plan_pull(
            &env,
            &Config::default(),
            &fx.snapshot(),
            &[rp("differs"), rp("synced"), rp("absent"), rp("blocked")],
        )
        .unwrap();
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].kind, OpKind::Pull);
        assert_eq!(
            plan.ops[0].src,
            fx.snapshot().get(&rp("differs")).unwrap().system
        );
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Skipped { rel, reason } if rel == &rp("absent") && reason == "no system file")
        ));
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Skipped { rel, .. } if rel == &rp("blocked"))
        ));
    }

    #[test]
    fn pull_attaches_secret_warning_with_rule_id_and_line_but_never_the_secret() {
        let content = format!("# conf\ntoken = {FAKE_GH}\n");
        let fx = Fixture::new().repo("f", "clean").system("f", &content);
        let plan = plan_pull(&fx.env(), &Config::default(), &fx.snapshot(), &[rp("f")]).unwrap();
        assert!(
            has(
                &plan,
                |w| matches!(w, Warning::Secret { rule, line: 2, .. } if rule == "github-token")
            ),
            "{:?}",
            plan.warnings
        );
        assert!(!format!("{plan:?}").contains(FAKE_GH));
    }

    #[test]
    fn pull_secret_allow_list_suppresses_by_rule_and_path() {
        let content = format!("token = {FAKE_GH}\n");
        let fx = Fixture::new().repo("f", "clean").system("f", &content);
        let mut cfg = Config::default();
        cfg.secrets.allow.push(AllowEntry {
            path: "f".into(),
            rule: "github-token".into(),
        });
        let plan = plan_pull(&fx.env(), &cfg, &fx.snapshot(), &[rp("f")]).unwrap();
        assert!(!has(&plan, |w| matches!(w, Warning::Secret { .. })));
        cfg.secrets.allow[0].rule = "other-rule".into();
        let plan = plan_pull(&fx.env(), &cfg, &fx.snapshot(), &[rp("f")]).unwrap();
        assert!(has(&plan, |w| matches!(w, Warning::Secret { .. })));
        cfg.secrets.allow[0] = AllowEntry {
            path: "*".into(),
            rule: "*".into(),
        };
        let plan = plan_pull(&fx.env(), &cfg, &fx.snapshot(), &[rp("f")]).unwrap();
        assert!(!has(&plan, |w| matches!(w, Warning::Secret { .. })));
    }

    #[test]
    fn pull_not_scanned_for_binary_and_oversized() {
        let big = vec![b'a'; (SCAN_LIMIT + 10) as usize];
        let fx = Fixture::new()
            .repo("bin", "x")
            .system_bytes("bin", &[1, 0, 2])
            .repo("big", "x")
            .system_bytes("big", &big);
        let plan = plan_pull(
            &fx.env(),
            &Config::default(),
            &fx.snapshot(),
            &[rp("bin"), rp("big")],
        )
        .unwrap();
        assert!(has(
            &plan,
            |w| matches!(w, Warning::NotScanned { rel } if rel == &rp("bin"))
        ));
        assert!(has(
            &plan,
            |w| matches!(w, Warning::NotScanned { rel } if rel == &rp("big"))
        ));
        assert!(
            !has(&plan, |w| matches!(w, Warning::Binary { .. })),
            "Binary is an Add-only warning"
        );
    }

    #[test]
    fn untrack_is_always_destructive_and_warns_for_absent() {
        let fx = Fixture::new()
            .repo("synced", "a")
            .system("synced", "a")
            .repo("absent", "a");
        let plan = plan_untrack(&fx.snapshot(), &[rp("synced"), rp("absent")]);
        assert_eq!(plan.ops.len(), 2);
        assert!(
            plan.ops
                .iter()
                .all(|o| o.kind == OpKind::Untrack && !o.overwrites)
        );
        assert!(plan.is_destructive());
        assert!(has(
            &plan,
            |w| matches!(w, Warning::OnlyCopy { rel } if rel == &rp("absent"))
        ));
        assert!(!has(
            &plan,
            |w| matches!(w, Warning::OnlyCopy { rel } if rel == &rp("synced"))
        ));
        let single = plan_untrack(&fx.snapshot(), &[rp("synced")]);
        assert!(single.needs_confirm());
    }

    #[test]
    fn untrack_skips_entries_whose_system_path_is_the_repo_file() {
        let fx = Fixture::new().repo(".config/x/f", "only copy");
        let target = fx.env().repo_home.join(".config/x");
        let fx = fx.symlink(".config/x", target.to_str().unwrap());
        let plan = plan_untrack(&fx.snapshot(), &[rp(".config/x/f")]);
        assert!(plan.ops.is_empty(), "{plan:?}");
        assert!(has(&plan, |w| matches!(
            w,
            Warning::Skipped { reason, .. } if reason.contains("points into the repo")
        )));
        assert!(
            plan_apply(&fx.snapshot(), &[rp(".config/x/f")])
                .ops
                .is_empty()
        );
    }

    #[test]
    fn untrack_skips_repo_entries_that_are_not_regular_files() {
        let fx = Fixture::new().repo_symlink("l", "x");
        let plan = plan_untrack(&fx.snapshot(), &[rp("l")]);
        assert!(plan.ops.is_empty());
        assert!(has(&plan, |w| matches!(w, Warning::Skipped { .. })));
    }

    #[test]
    fn add_plans_untracked_files_and_never_overwrites() {
        let fx = Fixture::new()
            .system(".bashrc", "x")
            .system(".zshrc", "x")
            .repo(".zshrc", "already here but untracked? no, tracked");
        let env = fx.env();
        let plan = plan_add(
            &env,
            &Config::default(),
            &fx.snapshot(),
            &[rp(".bashrc"), rp(".zshrc")],
            None,
        )
        .unwrap();
        assert_eq!(plan.ops.len(), 1);
        assert_eq!(plan.ops[0].kind, OpKind::Add);
        assert_eq!(plan.ops[0].rel, rp(".bashrc"));
        assert!(plan.ops[0].dst.is_none() && !plan.ops[0].overwrites);
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Skipped { rel, .. } if rel == &rp(".zshrc"))
        ));
        assert!(!plan.is_destructive());
    }

    #[test]
    fn add_skips_when_repo_path_exists_even_if_not_in_snapshot() {
        let fx = Fixture::new().system("f", "x");
        let env = fx.env();
        let snap = fx.snapshot();
        fs::write(env.repo_home.join("f"), "appeared after scan").unwrap();
        let plan = plan_add(&env, &Config::default(), &snap, &[rp("f")], None).unwrap();
        assert!(plan.ops.is_empty());
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Skipped { reason, .. } if reason.contains("exists"))
        ));
    }

    #[test]
    fn add_directory_expands_filters_and_ignores_symlinks_and_git() {
        let fx = Fixture::new()
            .system(".config/app/a.conf", "x")
            .system(".config/app/sub/b.conf", "x")
            .system(".config/app/node_modules/x.js", "x")
            .system(".config/app/.git/HEAD", "x")
            .system("elsewhere/secret", "x")
            .symlink(".config/app/link", "../../elsewhere");
        let env = fx.env();
        let plan = plan_add(
            &env,
            &Config::default(),
            &fx.snapshot(),
            &[rp(".config/app")],
            None,
        )
        .unwrap();
        let got: Vec<_> = plan.ops.iter().map(|o| o.rel.display()).collect();
        assert_eq!(got, [".config/app/a.conf", ".config/app/sub/b.conf"]);
    }

    #[test]
    fn add_explicit_target_bypasses_ignore_for_itself_only() {
        let fx = Fixture::new()
            .system(".cache/f", "x")
            .system(".cache/d/g", "x")
            .system(".cache/d/node_modules/dep", "x")
            .system("proj/node_modules/only", "x");
        let env = fx.env();
        let plan = plan_add(
            &env,
            &Config::default(),
            &fx.snapshot(),
            &[rp(".cache/f")],
            None,
        )
        .unwrap();
        assert_eq!(
            plan.ops.len(),
            1,
            "explicit file in an ignored dir is addable"
        );
        let plan = plan_add(
            &env,
            &Config::default(),
            &fx.snapshot(),
            &[rp(".cache")],
            None,
        )
        .unwrap();
        let got: Vec<_> = plan.ops.iter().map(|o| o.rel.display()).collect();
        assert_eq!(
            got,
            [".cache/d/g", ".cache/f"],
            "an explicitly named ignored directory is added; deeper patterns still filter"
        );
        // a directory whose whole content is ignored below it is never a silent no-op
        let fx = Fixture::new().system("d/node_modules/x", "x");
        let plan = plan_add(
            &fx.env(),
            &Config::default(),
            &fx.snapshot(),
            &[rp("d")],
            None,
        )
        .unwrap();
        assert!(plan.ops.is_empty());
        assert!(
            has(
                &plan,
                |w| matches!(w, Warning::Skipped { reason, .. } if reason.contains("no files to add"))
            ),
            "{plan:?}"
        );
    }

    #[test]
    fn h6_add_limit_is_an_error_naming_the_limit_not_a_truncated_plan() {
        let mut fx = Fixture::new();
        for i in 0..6 {
            fx = fx.system(&format!("bulk/f{i}"), "x");
        }
        let mut cfg = Config::default();
        cfg.untracked.max_add_files = 5;
        let err = plan_add(&fx.env(), &cfg, &fx.snapshot(), &[rp("bulk")], None)
            .unwrap_err()
            .to_string();
        assert!(err.contains('5'), "{err}");
    }

    #[test]
    fn h6_add_refuses_the_repo_itself_the_state_dir_and_git_paths() {
        // A repo under ~/.config used to be addable, copying repo/home/** and
        // .git/objects back into the repo.
        let fx = Fixture::new_repo_in_home(".config/dotfiles")
            .repo(".bashrc", "x")
            .system(".config/other", "1");
        let env = fx.env();
        let snap = fx.snapshot();
        let cfg = Config::default();
        let plan = plan_add(&env, &cfg, &snap, &[rp(".config/dotfiles")], None).unwrap();
        assert!(plan.ops.is_empty(), "{plan:?}");
        let plan = plan_add(
            &env,
            &cfg,
            &snap,
            &[rp(".config/dotfiles/home/.bashrc")],
            None,
        )
        .unwrap();
        assert!(plan.ops.is_empty());
        // adding the parent expands everything except the repo
        let plan = plan_add(&env, &cfg, &snap, &[rp(".config")], None).unwrap();
        let got: Vec<_> = plan.ops.iter().map(|o| o.rel.display()).collect();
        assert_eq!(got, [".config/other"]);
        // state dir
        let mut env2 = env.clone();
        env2.state_dir = env.home.join(".mystate");
        let plan = plan_add(&env2, &cfg, &snap, &[rp(".mystate/x")], None).unwrap();
        assert!(plan.ops.is_empty());
        // .git paths and .gitkeep
        let plan = plan_add(
            &env,
            &cfg,
            &snap,
            &[rp(".git/config"), rp("a/.gitkeep")],
            None,
        )
        .unwrap();
        assert!(plan.ops.is_empty());
        assert_eq!(plan.warnings.len(), 2);
    }

    #[test]
    fn add_skips_symlinks_special_files_and_missing_targets() {
        let fx = Fixture::new().system("t", "x").symlink("l", "t").fifo("p");
        let plan = plan_add(
            &fx.env(),
            &Config::default(),
            &fx.snapshot(),
            &[rp("l"), rp("p"), rp("missing")],
            None,
        )
        .unwrap();
        assert!(plan.ops.is_empty());
        assert_eq!(plan.warnings.len(), 3);
    }

    #[test]
    fn add_warns_large_binary_and_secret() {
        let content = format!("password = \"Xk29vLq0pZr81mNw\"\ntoken={FAKE_GH}\n");
        let fx = Fixture::new()
            .system("sec", &content)
            .system_bytes("bin", &[0, 1, 2, 3])
            .system_bytes("large", &[b'a'; 200]);
        let mut cfg = Config::default();
        cfg.untracked.max_file_bytes = 100;
        let plan = plan_add(
            &fx.env(),
            &cfg,
            &fx.snapshot(),
            &[rp("sec"), rp("bin"), rp("large")],
            None,
        )
        .unwrap();
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Secret { rel, rule, .. } if rel == &rp("sec") && rule == "generic-secret")
        ));
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Secret { rule, .. } if rule == "github-token")
        ));
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Binary { rel } if rel == &rp("bin"))
        ));
        assert!(has(
            &plan,
            |w| matches!(w, Warning::NotScanned { rel } if rel == &rp("bin"))
        ));
        assert!(has(
            &plan,
            |w| matches!(w, Warning::Large { rel, bytes: 200 } if rel == &rp("large"))
        ));
        assert!(!format!("{plan:?}").contains("Xk29vLq0pZr81mNw"));
    }

    #[test]
    fn add_op_fingerprints_the_source_at_plan_time() {
        let fx = Fixture::new().system("f", "x");
        let env = fx.env();
        let plan = plan_add(&env, &Config::default(), &fx.snapshot(), &[rp("f")], None).unwrap();
        assert_eq!(
            plan.ops[0].src,
            Fingerprint::capture(&env.home.join("f")).unwrap()
        );
        let _ = fs::metadata(&env.home).unwrap().permissions().mode();
    }
}
