//! Backup batches (`state/backups/<id>/`) and guarded undo.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use blake3::Hash;
use serde::{Deserialize, Serialize};

use super::exec::Outcome;
use super::replace::{ReplaceOpts, replace_file, write_atomic};
use crate::env::Env;
use crate::model::relpath::RelPath;
use crate::model::status::Fingerprint;
use crate::model::synced::SyncState;
use crate::util::{hash_file, hex_to_os, os_to_hex};

const UNDONE_SUFFIX: &str = ".undone";
const MANIFEST: &str = "manifest.toml";
/// Append-only record of a batch in progress; compacted into `manifest.toml` on commit.
const JOURNAL: &str = "journal.log";
const MANIFEST_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    System,
    Repo,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::System => "system",
            Side::Repo => "repo",
        }
    }

    fn parse(s: &str) -> Option<Side> {
        match s {
            "system" => Some(Side::System),
            "repo" => Some(Side::Repo),
            _ => None,
        }
    }

    /// Absolute path of `rel` on this side.
    pub fn path(self, env: &Env, rel: &RelPath) -> PathBuf {
        match self {
            Side::System => env.home.join(rel),
            Side::Repo => env.repo_home.join(rel),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Overwritten,
    Removed,
    Created,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Overwritten => "overwritten",
            Action::Removed => "removed",
            Action::Created => "created",
        }
    }

    fn parse(s: &str) -> Option<Action> {
        match s {
            "overwritten" => Some(Action::Overwritten),
            "removed" => Some(Action::Removed),
            "created" => Some(Action::Created),
            _ => None,
        }
    }
}

// ---- manifest ---------------------------------------------------------------

#[derive(Clone, Debug)]
struct Entry {
    side: Side,
    rel: RelPath,
    action: Action,
    /// Mode bits of the saved copy (overwritten/removed).
    mode: Option<u32>,
    /// blake3 of what doti wrote (overwritten/created); `None` while pending.
    written_hash: Option<Hash>,
    /// blake3 of the content doti is about to write, recorded before the
    /// destination is touched. Lets undo recognise a write whose finish record
    /// was lost in a crash.
    intended_hash: Option<Hash>,
    abandoned: bool,
}

#[derive(Serialize, Deserialize)]
struct RawManifest {
    version: u32,
    repo: String,
    repo_hex: String,
    home: String,
    home_hex: String,
    #[serde(default)]
    ops: Vec<RawOp>,
}

#[derive(Serialize, Deserialize)]
struct RawOp {
    side: String,
    /// Lossy, for humans; `rel_hex` is authoritative.
    rel: String,
    rel_hex: String,
    action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    intended_hash: Option<String>,
}

struct Manifest {
    repo_hex: String,
    home_hex: String,
    entries: Vec<Entry>,
}

/// Read a batch: the compacted manifest if there is one, otherwise the journal
/// of a batch that never reached its commit (crash).
fn read_manifest(dir: &Path) -> Result<Manifest> {
    let path = dir.join(MANIFEST);
    if !path.exists() && dir.join(JOURNAL).exists() {
        return read_journal(dir);
    }
    let text =
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let raw: RawManifest =
        toml::from_str(&text).with_context(|| format!("corrupt manifest {}", path.display()))?;
    if raw.version != MANIFEST_VERSION {
        bail!("unsupported manifest version {}", raw.version);
    }
    let mut entries = Vec::new();
    for op in raw.ops {
        let side = Side::parse(&op.side).ok_or_else(|| anyhow!("bad side {:?}", op.side))?;
        let action =
            Action::parse(&op.action).ok_or_else(|| anyhow!("bad action {:?}", op.action))?;
        let rel = hex_to_os(&op.rel_hex)
            .ok_or_else(|| anyhow!("bad rel_hex"))
            .and_then(|o| RelPath::new(o).map_err(|e| anyhow!("bad rel in manifest: {e}")))?;
        let hash = |h: Option<String>| -> Result<Option<Hash>> {
            h.map(|h| Hash::from_hex(&h).map_err(|e| anyhow!("bad hash: {e}")))
                .transpose()
        };
        entries.push(Entry {
            side,
            rel,
            action,
            mode: op.mode,
            written_hash: hash(op.written_hash)?,
            intended_hash: hash(op.intended_hash)?,
            abandoned: false,
        });
    }
    Ok(Manifest {
        repo_hex: raw.repo_hex,
        home_hex: raw.home_hex,
        entries,
    })
}

fn write_manifest(dir: &Path, env: &Env, entries: &[Entry]) -> io::Result<()> {
    let raw = RawManifest {
        version: MANIFEST_VERSION,
        repo: env.repo.to_string_lossy().into_owned(),
        repo_hex: os_to_hex(env.repo.as_os_str()),
        home: env.home.to_string_lossy().into_owned(),
        home_hex: os_to_hex(env.home.as_os_str()),
        ops: entries
            .iter()
            .filter(|e| !e.abandoned)
            .map(|e| RawOp {
                side: e.side.as_str().into(),
                rel: e.rel.display(),
                rel_hex: os_to_hex(e.rel.as_path().as_os_str()),
                action: e.action.as_str().into(),
                mode: e.mode,
                written_hash: e.written_hash.map(|h| h.to_hex().to_string()),
                intended_hash: e.intended_hash.map(|h| h.to_hex().to_string()),
            })
            .collect(),
    };
    let text = toml::to_string_pretty(&raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    write_atomic(&dir.join(MANIFEST), text.as_bytes(), 0o600)
}

// ---- journal ------------------------------------------------------------------
//
// One tab-separated record per line:
//   H 1 <repo_hex> <home_hex>                                   header
//   B <idx> <side> <action> <rel_hex> <mode|-> <intended|->     entry begun
//   F <idx> <hash|->                                            entry finished
//   A <idx>                                                     entry abandoned

fn opt_hex(h: Option<Hash>) -> String {
    h.map_or_else(|| "-".to_string(), |h| h.to_hex().to_string())
}

fn parse_opt_hash(s: &str) -> Result<Option<Hash>> {
    if s == "-" {
        return Ok(None);
    }
    Hash::from_hex(s)
        .map(Some)
        .map_err(|e| anyhow!("bad hash in journal: {e}"))
}

fn read_journal(dir: &Path) -> Result<Manifest> {
    let path = dir.join(JOURNAL);
    let bytes = fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let text =
        String::from_utf8(bytes).map_err(|_| anyhow!("corrupt journal {}", path.display()))?;
    // A crash can tear the final line; it is ignored (its destination was not
    // touched yet, because a begin record is synced before the destination is).
    let complete = match text.rfind('\n') {
        Some(i) => &text[..=i],
        None => "",
    };
    let mut manifest: Option<Manifest> = None;
    for (n, line) in complete.lines().enumerate() {
        let f: Vec<&str> = line.split('\t').collect();
        let bad = || anyhow!("corrupt journal {} (line {})", path.display(), n + 1);
        match (f.first().copied(), manifest.as_mut()) {
            (Some("H"), None) if f.len() == 4 && f[1] == "1" => {
                manifest = Some(Manifest {
                    repo_hex: f[2].to_string(),
                    home_hex: f[3].to_string(),
                    entries: Vec::new(),
                });
            }
            (Some("B"), Some(m)) if f.len() == 7 => {
                if f[1].parse::<usize>().ok() != Some(m.entries.len()) {
                    return Err(bad());
                }
                let rel = hex_to_os(f[4])
                    .ok_or_else(bad)
                    .and_then(|o| RelPath::new(o).map_err(|_| bad()))?;
                m.entries.push(Entry {
                    side: Side::parse(f[2]).ok_or_else(bad)?,
                    rel,
                    action: Action::parse(f[3]).ok_or_else(bad)?,
                    mode: if f[5] == "-" {
                        None
                    } else {
                        Some(f[5].parse().map_err(|_| bad())?)
                    },
                    written_hash: None,
                    intended_hash: parse_opt_hash(f[6])?,
                    abandoned: false,
                });
            }
            (Some("F"), Some(m)) if f.len() == 3 => {
                let idx: usize = f[1].parse().map_err(|_| bad())?;
                let e = m.entries.get_mut(idx).ok_or_else(bad)?;
                e.written_hash = parse_opt_hash(f[2])?;
            }
            (Some("A"), Some(m)) if f.len() == 2 => {
                let idx: usize = f[1].parse().map_err(|_| bad())?;
                m.entries.get_mut(idx).ok_or_else(bad)?.abandoned = true;
            }
            _ => return Err(bad()),
        }
    }
    let mut m = manifest.ok_or_else(|| anyhow!("empty journal {}", path.display()))?;
    m.entries.retain(|e| !e.abandoned);
    Ok(m)
}

// ---- ids --------------------------------------------------------------------

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYYMMDD-HHMMSS-mmm` (UTC) for a unix time in milliseconds.
fn id_from_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let milli = ms.rem_euclid(1000);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let tod = secs.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}-{milli:03}",
        tod / 3600,
        tod % 3600 / 60,
        tod % 60
    )
}

fn millis_from_id(id: &str) -> Option<i64> {
    let b = id.as_bytes();
    if b.len() != 19 || b[8] != b'-' || b[15] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let s = id.get(r)?;
        if !s.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    let (y, mo, d) = (num(0..4)?, num(4..6)?, num(6..8)?);
    let (h, mi, s, ms) = (num(9..11)?, num(11..13)?, num(13..15)?, num(16..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    Some((days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s) * 1000 + ms)
}

/// `(id, undone)` for every batch directory, newest first.
fn list_batches(backups: &Path) -> Vec<(String, bool)> {
    let Ok(rd) = fs::read_dir(backups) else {
        return Vec::new();
    };
    let mut out: Vec<(String, bool)> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let (id, undone) = match name.strip_suffix(UNDONE_SUFFIX) {
                Some(id) => (id.to_string(), true),
                None => (name, false),
            };
            millis_from_id(&id).map(|_| (id, undone))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Delete all but the `keep` newest batches (undone ones count).
/// Only directories whose names are well-formed batch ids are ever removed.
pub fn prune(env: &Env, keep: usize) -> io::Result<usize> {
    let backups = env.backups_dir();
    let mut removed = 0;
    for (id, undone) in list_batches(&backups).into_iter().skip(keep) {
        let name = if undone {
            format!("{id}{UNDONE_SUFFIX}")
        } else {
            id
        };
        fs::remove_dir_all(backups.join(name))?;
        removed += 1;
    }
    Ok(removed)
}

// ---- writing a batch ----------------------------------------------------------

/// One backup batch under construction. The directory is created lazily on
/// the first entry, and every entry is in `manifest.toml` before the file it
/// describes is touched.
#[derive(Debug)]
pub struct BackupBatch {
    env: Env,
    id: Option<String>,
    dir: PathBuf,
    entries: Vec<Entry>,
    journal: Option<File>,
}

impl BackupBatch {
    pub fn new(env: &Env) -> BackupBatch {
        BackupBatch {
            env: env.clone(),
            id: None,
            dir: PathBuf::new(),
            entries: Vec::new(),
            journal: None,
        }
    }

    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    fn ensure_dir(&mut self) -> io::Result<()> {
        if self.id.is_some() {
            return Ok(());
        }
        self.env.ensure_state_dir()?;
        let backups = self.env.backups_dir();
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&backups)?;
        let newest = list_batches(&backups)
            .first()
            .and_then(|(id, _)| millis_from_id(id))
            .map_or(i64::MIN, |m| m + 1);
        let mut ms = now_millis().max(newest);
        loop {
            let id = id_from_millis(ms);
            let dir = backups.join(&id);
            let undone = backups.join(format!("{id}{UNDONE_SUFFIX}"));
            if !undone.exists() {
                match DirBuilder::new().mode(0o700).create(&dir) {
                    Ok(()) => {
                        self.id = Some(id);
                        self.dir = dir;
                        return Ok(());
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            ms += 1;
        }
    }

    /// Append one record to the journal (creating it, with its header, first).
    /// `durable` records are fsynced before this returns.
    fn append(&mut self, record: &str, durable: bool) -> io::Result<()> {
        if self.journal.is_none() {
            let path = self.dir.join(JOURNAL);
            let mut f = OpenOptions::new()
                .create_new(true)
                .append(true)
                .mode(0o600)
                .open(&path)?;
            let header = format!(
                "H\t1\t{}\t{}\n",
                os_to_hex(self.env.repo.as_os_str()),
                os_to_hex(self.env.home.as_os_str())
            );
            f.write_all(header.as_bytes())?;
            f.sync_all()?;
            if let Ok(d) = File::open(&self.dir) {
                let _ = d.sync_all();
            }
            self.journal = Some(f);
        }
        let Some(f) = self.journal.as_mut() else {
            return Err(io::Error::other("journal not open"));
        };
        f.write_all(record.as_bytes())?;
        if durable {
            f.sync_data()?;
        }
        Ok(())
    }

    fn begin_record(&mut self, idx: usize) -> io::Result<()> {
        let e = &self.entries[idx];
        let rec = format!(
            "B\t{idx}\t{}\t{}\t{}\t{}\t{}\n",
            e.side.as_str(),
            e.action.as_str(),
            os_to_hex(e.rel.as_path().as_os_str()),
            e.mode.map_or_else(|| "-".to_string(), |m| m.to_string()),
            opt_hex(e.intended_hash),
        );
        self.append(&rec, true)
    }

    /// Save the current content of `path` (which doti is about to overwrite or
    /// remove) and register it. Returns the entry index for [`finish`](Self::finish).
    pub fn begin_save(
        &mut self,
        side: Side,
        rel: &RelPath,
        action: Action,
        path: &Path,
        expect: Option<&Fingerprint>,
    ) -> io::Result<usize> {
        self.begin_save_with(side, rel, action, path, expect, None)
    }

    /// Like [`begin_save`](Self::begin_save), also recording the hash of the
    /// content doti is about to write (`intended`), durably, before the
    /// destination is touched.
    pub fn begin_save_with(
        &mut self,
        side: Side,
        rel: &RelPath,
        action: Action,
        path: &Path,
        expect: Option<&Fingerprint>,
        intended: Option<Hash>,
    ) -> io::Result<usize> {
        debug_assert!(action != Action::Created);
        self.ensure_dir()?;
        let saved = self.dir.join(side.as_str()).join(rel);
        let opts = ReplaceOpts {
            expect_src: expect,
            ..ReplaceOpts::default()
        };
        replace_file(path, &saved, &opts).map_err(|e| io::Error::other(e.to_string()))?;
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&saved)?.permissions().mode() & 0o777
        };
        self.entries.push(Entry {
            side,
            rel: rel.clone(),
            action,
            mode: Some(mode),
            written_hash: None,
            intended_hash: intended,
            abandoned: false,
        });
        let idx = self.entries.len() - 1;
        self.begin_record(idx)?;
        Ok(idx)
    }

    /// Register a file that doti is about to create.
    pub fn begin_created(&mut self, side: Side, rel: &RelPath) -> io::Result<usize> {
        self.begin_created_with(side, rel, None)
    }

    /// Like [`begin_created`](Self::begin_created) with the intended content hash.
    pub fn begin_created_with(
        &mut self,
        side: Side,
        rel: &RelPath,
        intended: Option<Hash>,
    ) -> io::Result<usize> {
        self.ensure_dir()?;
        self.entries.push(Entry {
            side,
            rel: rel.clone(),
            action: Action::Created,
            mode: None,
            written_hash: None,
            intended_hash: intended,
            abandoned: false,
        });
        let idx = self.entries.len() - 1;
        self.begin_record(idx)?;
        Ok(idx)
    }

    /// Record the hash doti wrote for entry `idx`.
    pub fn finish(&mut self, idx: usize, written: Option<Hash>) -> io::Result<()> {
        self.entries[idx].written_hash = written;
        self.append(&format!("F\t{idx}\t{}\n", opt_hex(written)), false)
    }

    /// The operation failed before changing anything: drop the entry and its saved copy.
    pub fn abandon(&mut self, idx: usize) {
        let e = &mut self.entries[idx];
        e.abandoned = true;
        if e.action != Action::Created {
            let saved = self.dir.join(e.side.as_str()).join(&e.rel);
            let _ = fs::remove_file(saved);
        }
        let _ = self.append(&format!("A\t{idx}\n"), false);
    }

    /// Finish the batch: prune old batches and return its id, or remove the
    /// (empty) directory and return `None` when nothing was recorded.
    pub fn commit(self, keep: usize) -> Option<String> {
        let id = self.id.clone()?;
        if self.entries.iter().all(|e| e.abandoned) {
            let _ = fs::remove_dir_all(&self.dir);
            return None;
        }
        // Compact the journal into the final manifest (atomic, fsynced), then
        // drop the journal. A crash in between leaves both; the manifest wins.
        if write_manifest(&self.dir, &self.env, &self.entries).is_ok() {
            let _ = fs::remove_file(self.dir.join(JOURNAL));
        }
        let _ = prune(&self.env, keep);
        Some(id)
    }
}

// ---- undo ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoKind {
    /// Put the saved copy back (overwritten / removed entries).
    Restore,
    /// Delete a file doti created.
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoItem {
    pub side: Side,
    pub rel: RelPath,
    pub action: Action,
    pub kind: UndoKind,
    /// Set when the guard already says this item will not be undone.
    pub skip: Option<String>,
    saved: Option<PathBuf>,
    mode: Option<u32>,
    /// What doti is known to have written: the recorded hash, or, when the
    /// finish record was lost in a crash, the hash it intended to write.
    expected_hash: Option<Hash>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoPlan {
    pub batch_id: String,
    pub items: Vec<UndoItem>,
    batch_dir: PathBuf,
}

impl UndoPlan {
    pub fn restorable(&self) -> usize {
        self.items.iter().filter(|i| i.skip.is_none()).count()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoResult {
    pub side: Side,
    pub rel: RelPath,
    pub action: Action,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoReport {
    pub batch_id: String,
    pub results: Vec<UndoResult>,
    /// The batch directory was renamed to `<id>.undone`.
    pub marked_undone: bool,
    /// Problems saving the sync state or renaming the batch.
    pub errors: Vec<String>,
}

impl UndoReport {
    pub fn done(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.outcome == Outcome::Done)
            .count()
    }

    pub fn skipped(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r.outcome, Outcome::Skipped(_)))
            .count()
    }

    pub fn failed(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r.outcome, Outcome::Failed(_)))
            .count()
    }
}

const CHANGED: &str = "changed since batch";

/// Check the guard for one entry; `Ok(fingerprint of dest)` or the skip reason.
fn guard(env: &Env, e: &UndoItemSource<'_>) -> std::result::Result<Fingerprint, String> {
    let dest = e.side.path(env, e.rel);
    let fp = Fingerprint::capture(&dest).map_err(|err| format!("unreadable: {err}"))?;
    let missing = fp.is_missing();
    if !missing && !fp.kind.is_file() {
        return Err(CHANGED.into());
    }
    let current = if missing {
        None
    } else {
        Some(hash_file(&dest).map_err(|err| format!("unreadable: {err}"))?)
    };
    match e.action {
        Action::Removed => {
            if !missing {
                return Err(CHANGED.into());
            }
        }
        Action::Overwritten => {
            if !missing && (e.expected_hash.is_none() || current != e.expected_hash) {
                return Err(CHANGED.into());
            }
        }
        Action::Created => {
            if missing || e.expected_hash.is_none() || current != e.expected_hash {
                return Err(CHANGED.into());
            }
        }
    }
    if e.action != Action::Created && !e.saved.is_some_and(|p| p.is_file()) {
        return Err("backup copy is missing".into());
    }
    Ok(fp)
}

struct UndoItemSource<'a> {
    side: Side,
    rel: &'a RelPath,
    action: Action,
    saved: Option<&'a PathBuf>,
    expected_hash: Option<Hash>,
}

impl<'a> UndoItemSource<'a> {
    fn of(i: &'a UndoItem) -> Self {
        UndoItemSource {
            side: i.side,
            rel: &i.rel,
            action: i.action,
            saved: i.saved.as_ref(),
            expected_hash: i.expected_hash,
        }
    }
}

/// Describe what undoing the newest not-yet-undone batch would do.
pub fn plan_undo(env: &Env) -> Result<UndoPlan> {
    let backups = env.backups_dir();
    let (id, _) = list_batches(&backups)
        .into_iter()
        .find(|(_, undone)| !undone)
        .ok_or_else(|| anyhow!("nothing to undo: no backup batches"))?;
    let dir = backups.join(&id);
    let manifest = read_manifest(&dir)?;
    if manifest.repo_hex != os_to_hex(env.repo.as_os_str())
        || manifest.home_hex != os_to_hex(env.home.as_os_str())
    {
        bail!("backup batch {id} belongs to a different repo or home directory; refusing to undo");
    }
    let mut items = Vec::new();
    for e in manifest.entries {
        let saved = (e.action != Action::Created).then(|| dir.join(e.side.as_str()).join(&e.rel));
        let mut item = UndoItem {
            side: e.side,
            rel: e.rel,
            action: e.action,
            kind: if e.action == Action::Created {
                UndoKind::Delete
            } else {
                UndoKind::Restore
            },
            skip: None,
            saved,
            mode: e.mode,
            expected_hash: e.written_hash.or(e.intended_hash),
        };
        item.skip = guard(env, &UndoItemSource::of(&item)).err();
        items.push(item);
    }
    Ok(UndoPlan {
        batch_id: id,
        items,
        batch_dir: dir,
    })
}

/// Carry out an [`UndoPlan`]. Guards are re-checked per item, so content that
/// doti did not write is never overwritten or deleted; consequently undo
/// creates no backup batch of its own.
pub fn execute_undo(env: &Env, sync: &mut SyncState, plan: &UndoPlan) -> UndoReport {
    let mut report = UndoReport {
        batch_id: plan.batch_id.clone(),
        results: Vec::new(),
        marked_undone: false,
        errors: Vec::new(),
    };
    for item in &plan.items {
        let outcome = run_undo_item(env, item);
        if outcome == Outcome::Done {
            sync.remove(&item.rel);
        }
        report.results.push(UndoResult {
            side: item.side,
            rel: item.rel.clone(),
            action: item.action,
            outcome,
        });
    }
    if sync.is_dirty()
        && let Err(e) = sync.save(env)
    {
        report.errors.push(format!("cannot save sync state: {e}"));
    }
    // A batch that restored nothing (everything skipped) or hit a failure stays
    // available, so the user can fix the cause and try again.
    if report.failed() == 0 && report.done() >= 1 {
        let undone = plan
            .batch_dir
            .with_file_name(format!("{}{UNDONE_SUFFIX}", plan.batch_id));
        match fs::rename(&plan.batch_dir, &undone) {
            Ok(()) => report.marked_undone = true,
            Err(e) => report.errors.push(format!(
                "cannot mark batch {} as undone: {e}",
                plan.batch_id
            )),
        }
    }
    report
}

fn run_undo_item(env: &Env, item: &UndoItem) -> Outcome {
    if let Some(reason) = &item.skip {
        return Outcome::Skipped(reason.clone());
    }
    let dest_fp = match guard(env, &UndoItemSource::of(item)) {
        Ok(fp) => fp,
        Err(reason) => return Outcome::Skipped(reason),
    };
    let dest = item.side.path(env, &item.rel);
    match item.kind {
        UndoKind::Restore => {
            let Some(saved) = &item.saved else {
                return Outcome::Failed("no backup copy recorded".into());
            };
            let opts = ReplaceOpts {
                expect_dst: Some(if dest_fp.is_missing() {
                    None
                } else {
                    Some(&dest_fp)
                }),
                mode: item.mode,
                ..ReplaceOpts::default()
            };
            match replace_file(saved, &dest, &opts) {
                Ok(_) => Outcome::Done,
                Err(e) => Outcome::Failed(e.to_string()),
            }
        }
        UndoKind::Delete => match fs::remove_file(&dest) {
            Ok(()) => {
                if item.side == Side::Repo {
                    super::exec::remove_empty_parents(&env.repo_home, &item.rel);
                }
                Outcome::Done
            }
            Err(e) => Outcome::Failed(format!("{}: {e}", dest.display())),
        },
    }
}

/// Test/CLI helper: ids of all batches, newest first, with their undone flag.
pub fn batch_ids(env: &Env) -> Vec<(String, bool)> {
    list_batches(&env.backups_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testsupport::Fixture;

    fn rp(s: &str) -> RelPath {
        RelPath::new(s).unwrap()
    }

    #[test]
    fn public_types_are_send_clone_debug() {
        fn ok<T: Send + Clone + std::fmt::Debug>() {}
        ok::<UndoPlan>();
        ok::<UndoReport>();
        fn send<T: Send>() {}
        send::<BackupBatch>();
    }

    #[test]
    fn id_format_roundtrip_and_known_value() {
        // 2024-02-29 12:34:56.789 UTC
        let ms = 1_709_210_096_789;
        assert_eq!(id_from_millis(ms), "20240229-123456-789");
        assert_eq!(millis_from_id("20240229-123456-789"), Some(ms));
        for ms in [0, 951_782_400_000, 4_102_444_800_000, now_millis()] {
            assert_eq!(millis_from_id(&id_from_millis(ms)), Some(ms));
        }
        assert_eq!(millis_from_id("nonsense"), None);
        assert_eq!(millis_from_id("20241301-000000-000"), None);
        assert_eq!(millis_from_id("2024022é-123456-789"), None);
    }

    fn make_batch(env: &Env, rel: &str, content_before: &str, content_after: &str) -> String {
        let r = rp(rel);
        let path = env.home.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content_before).unwrap();
        let mut b = BackupBatch::new(env);
        let idx = b
            .begin_save(Side::System, &r, Action::Overwritten, &path, None)
            .unwrap();
        fs::write(&path, content_after).unwrap();
        b.finish(idx, Some(blake3::hash(content_after.as_bytes())))
            .unwrap();
        b.commit(20).unwrap()
    }

    #[test]
    fn batch_layout_manifest_and_modes() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        let env = fx.env();
        let id = make_batch(&env, ".netrc", "old", "new");
        let dir = env.backups_dir().join(&id);
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::read(dir.join("system/.netrc")).unwrap(), b"old");
        let m = read_manifest(&dir).unwrap();
        assert_eq!(m.entries.len(), 1);
        assert_eq!(m.entries[0].action, Action::Overwritten);
        assert_eq!(m.entries[0].written_hash, Some(blake3::hash(b"new")));
        let text = fs::read_to_string(dir.join("manifest.toml")).unwrap();
        assert!(text.contains("rel = \".netrc\""), "{text}");
    }

    #[test]
    fn saved_copy_preserves_mode() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new().system("k", "secret").mode("k", 0o600);
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        b.begin_save(
            Side::System,
            &rp("k"),
            Action::Removed,
            &env.home.join("k"),
            None,
        )
        .unwrap();
        let id = b.commit(20).unwrap();
        let saved = env.backups_dir().join(id).join("system/k");
        assert_eq!(
            fs::metadata(saved).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn empty_batch_leaves_nothing_behind() {
        let fx = Fixture::new();
        let env = fx.env();
        let b = BackupBatch::new(&env);
        assert_eq!(b.commit(20), None);
        assert!(batch_ids(&env).is_empty());
        // an abandoned entry also leaves nothing
        fs::write(env.home.join("f"), "x").unwrap();
        let mut b = BackupBatch::new(&env);
        let i = b
            .begin_save(
                Side::System,
                &rp("f"),
                Action::Overwritten,
                &env.home.join("f"),
                None,
            )
            .unwrap();
        b.abandon(i);
        assert_eq!(b.commit(20), None);
        assert!(batch_ids(&env).is_empty());
    }

    #[test]
    fn created_only_batch_is_written() {
        let fx = Fixture::new();
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        let i = b.begin_created(Side::Repo, &rp("n")).unwrap();
        b.finish(i, Some(blake3::hash(b"x"))).unwrap();
        let id = b.commit(20).unwrap();
        let m = read_manifest(&env.backups_dir().join(id)).unwrap();
        assert_eq!(m.entries[0].action, Action::Created);
        assert_eq!(m.entries[0].side, Side::Repo);
    }

    #[test]
    fn manifest_is_written_before_destination_is_touched() {
        // 8.4: a crash after begin_save must leave a manifest that lists the saved file.
        let fx = Fixture::new().system("f", "orig");
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        b.begin_save(
            Side::System,
            &rp("f"),
            Action::Overwritten,
            &env.home.join("f"),
            None,
        )
        .unwrap();
        let id = b.id().unwrap().to_string();
        // (no finish/commit: simulated crash)
        assert!(env.backups_dir().join(&id).join(JOURNAL).is_file());
        let m = read_manifest(&env.backups_dir().join(&id)).unwrap();
        assert_eq!(m.entries.len(), 1);
        assert_eq!(m.entries[0].written_hash, None);
        assert_eq!(
            fs::read(env.backups_dir().join(id).join("system/f")).unwrap(),
            b"orig"
        );
    }

    #[test]
    fn ids_are_unique_and_monotonic() {
        let fx = Fixture::new();
        let env = fx.env();
        let ids: Vec<String> = (0..5)
            .map(|i| make_batch(&env, &format!("f{i}"), "a", "b"))
            .collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, ids, "unique and increasing");
    }

    #[test]
    fn prune_keeps_newest_n_and_counts_undone() {
        let fx = Fixture::new();
        let env = fx.env();
        let ids: Vec<String> = (0..5)
            .map(|i| make_batch(&env, &format!("f{i}"), "a", "b"))
            .collect();
        // mark the 2nd as undone
        let d = env.backups_dir();
        fs::rename(d.join(&ids[1]), d.join(format!("{}.undone", ids[1]))).unwrap();
        // foreign directories are never pruned
        fs::create_dir(d.join("not-a-batch")).unwrap();
        prune(&env, 3).unwrap();
        let left: Vec<String> = batch_ids(&env).into_iter().map(|(i, _)| i).collect();
        assert_eq!(left, [ids[4].clone(), ids[3].clone(), ids[2].clone()]);
        assert!(d.join("not-a-batch").exists());
    }

    #[test]
    fn commit_prunes_to_keep() {
        let fx = Fixture::new();
        let env = fx.env();
        for i in 0..4 {
            let p = env.home.join(format!("f{i}"));
            fs::write(&p, "x").unwrap();
            let mut b = BackupBatch::new(&env);
            b.begin_save(
                Side::System,
                &rp(&format!("f{i}")),
                Action::Overwritten,
                &p,
                None,
            )
            .unwrap();
            b.commit(2).unwrap();
        }
        assert_eq!(batch_ids(&env).len(), 2);
    }

    #[test]
    fn undo_restores_overwritten_content_and_mode_and_marks_undone() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new().system(".netrc", "old").mode(".netrc", 0o600);
        let env = fx.env();
        let p = env.home.join(".netrc");
        let mut b = BackupBatch::new(&env);
        let i = b
            .begin_save(Side::System, &rp(".netrc"), Action::Overwritten, &p, None)
            .unwrap();
        fs::write(&p, "new").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        b.finish(i, Some(blake3::hash(b"new"))).unwrap();
        let id = b.commit(20).unwrap();

        let plan = plan_undo(&env).unwrap();
        assert_eq!(plan.batch_id, id);
        assert_eq!(plan.restorable(), 1);
        let mut sync = SyncState::new();
        sync.record(&rp(".netrc"), blake3::hash(b"new"));
        let rep = execute_undo(&env, &mut sync, &plan);
        assert_eq!((rep.done(), rep.skipped(), rep.failed()), (1, 0, 0));
        assert_eq!(fs::read(&p).unwrap(), b"old");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(rep.marked_undone);
        assert!(sync.get(&rp(".netrc")).is_none(), "sync record dropped");
        assert_eq!(batch_ids(&env), [(id, true)]);
        // single level per batch
        assert!(plan_undo(&env).is_err());
    }

    #[test]
    fn undo_walks_further_back_batch_by_batch() {
        let fx = Fixture::new();
        let env = fx.env();
        let p = env.home.join("f");
        fs::write(&p, "v1").unwrap();
        let mut ids = vec![];
        for v in ["v2", "v3"] {
            let mut b = BackupBatch::new(&env);
            let i = b
                .begin_save(Side::System, &rp("f"), Action::Overwritten, &p, None)
                .unwrap();
            fs::write(&p, v).unwrap();
            b.finish(i, Some(blake3::hash(v.as_bytes()))).unwrap();
            ids.push(b.commit(20).unwrap());
        }
        let mut sync = SyncState::new();
        assert_eq!(plan_undo(&env).unwrap().batch_id, ids[1]);
        execute_undo(&env, &mut sync, &plan_undo(&env).unwrap());
        assert_eq!(fs::read(&p).unwrap(), b"v2");
        assert_eq!(plan_undo(&env).unwrap().batch_id, ids[0]);
        execute_undo(&env, &mut sync, &plan_undo(&env).unwrap());
        assert_eq!(fs::read(&p).unwrap(), b"v1");
        assert!(plan_undo(&env).is_err());
    }

    #[test]
    fn undo_guard_skips_overwritten_file_edited_since() {
        let fx = Fixture::new();
        let env = fx.env();
        make_batch(&env, "f", "old", "doti-wrote-this");
        fs::write(env.home.join("f"), "user edited afterwards").unwrap();
        let plan = plan_undo(&env).unwrap();
        assert_eq!(plan.items[0].skip.as_deref(), Some("changed since batch"));
        let rep = execute_undo(&env, &mut SyncState::new(), &plan);
        assert_eq!(rep.skipped(), 1);
        assert_eq!(
            fs::read(env.home.join("f")).unwrap(),
            b"user edited afterwards"
        );
    }

    #[test]
    fn undo_guard_rechecks_at_execution_time() {
        let fx = Fixture::new();
        let env = fx.env();
        make_batch(&env, "f", "old", "new");
        let plan = plan_undo(&env).unwrap();
        assert!(plan.items[0].skip.is_none());
        fs::write(env.home.join("f"), "edited between plan and execute").unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan);
        assert_eq!(rep.skipped(), 1);
        assert_eq!(
            fs::read(env.home.join("f")).unwrap(),
            b"edited between plan and execute"
        );
    }

    #[test]
    fn undo_restores_overwritten_file_that_was_deleted_since() {
        let fx = Fixture::new();
        let env = fx.env();
        make_batch(&env, "d/f", "old", "new");
        fs::remove_file(env.home.join("d/f")).unwrap();
        fs::remove_dir(env.home.join("d")).unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan_undo(&env).unwrap());
        assert_eq!(rep.done(), 1);
        assert_eq!(fs::read(env.home.join("d/f")).unwrap(), b"old");
    }

    #[test]
    fn undo_removed_entry_restored_only_if_destination_missing() {
        let fx = Fixture::new().repo("keep", "repo-copy").repo("other", "o");
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        for r in ["keep", "other"] {
            b.begin_save(
                Side::Repo,
                &rp(r),
                Action::Removed,
                &env.repo_home.join(r),
                None,
            )
            .unwrap();
            fs::remove_file(env.repo_home.join(r)).unwrap();
        }
        b.commit(20).unwrap();
        fs::write(env.repo_home.join("other"), "recreated by someone").unwrap();
        let plan = plan_undo(&env).unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan);
        assert_eq!((rep.done(), rep.skipped()), (1, 1));
        assert_eq!(fs::read(env.repo_home.join("keep")).unwrap(), b"repo-copy");
        assert_eq!(
            fs::read(env.repo_home.join("other")).unwrap(),
            b"recreated by someone"
        );
    }

    #[test]
    fn undo_created_deleted_only_if_hash_matches() {
        let fx = Fixture::new();
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        for (r, c) in [("mine", "doti"), ("edited", "doti")] {
            fs::write(env.home.join(r), c).unwrap();
            let i = b.begin_created(Side::System, &rp(r)).unwrap();
            b.finish(i, Some(blake3::hash(c.as_bytes()))).unwrap();
        }
        b.commit(20).unwrap();
        fs::write(env.home.join("edited"), "user changed").unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan_undo(&env).unwrap());
        assert_eq!((rep.done(), rep.skipped()), (1, 1));
        assert!(!env.home.join("mine").exists());
        assert_eq!(fs::read(env.home.join("edited")).unwrap(), b"user changed");
    }

    #[test]
    fn undo_created_in_repo_removes_empty_parent_dirs_only() {
        let fx = Fixture::new();
        let env = fx.env();
        fs::create_dir_all(env.repo_home.join("a/b")).unwrap();
        fs::write(env.repo_home.join("a/b/f"), "x").unwrap();
        fs::write(env.repo_home.join("a/sibling"), "x").unwrap();
        let mut b = BackupBatch::new(&env);
        let i = b.begin_created(Side::Repo, &rp("a/b/f")).unwrap();
        b.finish(i, Some(blake3::hash(b"x"))).unwrap();
        b.commit(20).unwrap();
        execute_undo(&env, &mut SyncState::new(), &plan_undo(&env).unwrap());
        assert!(!env.repo_home.join("a/b").exists());
        assert!(env.repo_home.join("a/sibling").exists());
        assert!(env.repo_home.exists());
    }

    #[test]
    fn interrupted_entry_without_written_hash_is_never_undone_blindly() {
        let fx = Fixture::new().system("f", "orig");
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        b.begin_save(
            Side::System,
            &rp("f"),
            Action::Overwritten,
            &env.home.join("f"),
            None,
        )
        .unwrap();
        // crash: destination already replaced, manifest has no written hash
        fs::write(env.home.join("f"), "partially applied").unwrap();
        let plan = plan_undo(&env).unwrap();
        assert!(plan.items[0].skip.is_some());
        let rep = execute_undo(&env, &mut SyncState::new(), &plan);
        assert_eq!(fs::read(env.home.join("f")).unwrap(), b"partially applied");
        assert_eq!(rep.skipped(), 1);
    }

    #[test]
    fn undo_refuses_a_batch_from_another_repo_or_home() {
        let fx = Fixture::new();
        let env = fx.env();
        make_batch(&env, "f", "a", "b");
        let mut other = env.clone();
        other.home = env.home.join("elsewhere");
        let err = plan_undo(&other).unwrap_err().to_string();
        assert!(err.contains("different repo or home"), "{err}");
        let mut other = env.clone();
        other.repo = env.repo.join("elsewhere");
        assert!(plan_undo(&other).is_err());
    }

    #[test]
    fn no_batches_is_an_error() {
        let fx = Fixture::new();
        assert!(plan_undo(&fx.env()).is_err());
    }

    #[test]
    fn non_utf8_names_roundtrip_through_manifest() {
        use std::os::unix::ffi::OsStrExt;
        let fx = Fixture::new();
        let env = fx.env();
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9");
        let r = RelPath::new(name).unwrap();
        let path = env.home.join(name);
        if !crate::testsupport::write_non_utf8_or_skip(&path, b"old") {
            return;
        }
        let mut b = BackupBatch::new(&env);
        let i = b
            .begin_save(Side::System, &r, Action::Overwritten, &path, None)
            .unwrap();
        fs::write(&path, "new").unwrap();
        b.finish(i, Some(blake3::hash(b"new"))).unwrap();
        b.commit(20).unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan_undo(&env).unwrap());
        assert_eq!(rep.done(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"old");
    }

    #[test]
    fn undo_does_not_follow_a_symlink_that_replaced_the_destination() {
        let fx = Fixture::new().system("victim", "precious");
        let env = fx.env();
        make_batch(&env, "f", "old", "new");
        fs::remove_file(env.home.join("f")).unwrap();
        std::os::unix::fs::symlink(env.home.join("victim"), env.home.join("f")).unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan_undo(&env).unwrap());
        assert_eq!(rep.skipped(), 1);
        assert_eq!(fs::read(env.home.join("victim")).unwrap(), b"precious");
    }

    #[test]
    fn undo_that_restored_nothing_keeps_the_batch_for_a_retry() {
        let fx = Fixture::new();
        let env = fx.env();
        let id = make_batch(&env, "f", "old", "doti-wrote-this");
        fs::write(env.home.join("f"), "user edited afterwards").unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan_undo(&env).unwrap());
        assert_eq!((rep.done(), rep.skipped(), rep.failed()), (0, 1, 0));
        assert!(!rep.marked_undone);
        assert_eq!(batch_ids(&env), [(id.clone(), false)]);
        // once the cause is gone the same batch can still be undone
        fs::write(env.home.join("f"), "doti-wrote-this").unwrap();
        let rep = execute_undo(&env, &mut SyncState::new(), &plan_undo(&env).unwrap());
        assert_eq!(rep.done(), 1);
        assert!(rep.marked_undone);
        assert_eq!(batch_ids(&env), [(id, true)]);
    }

    #[test]
    fn undo_with_a_failed_item_keeps_the_batch() {
        let fx = Fixture::new();
        let env = fx.env();
        let id = make_batch(&env, "f", "old", "new");
        let mut plan = plan_undo(&env).unwrap();
        // the saved copy vanished after planning: restore fails
        fs::remove_file(env.backups_dir().join(&id).join("system/f")).unwrap();
        plan.items[0].skip = None;
        let rep = execute_undo(&env, &mut SyncState::new(), &plan);
        assert_eq!(rep.done(), 0);
        assert!(!rep.marked_undone);
        assert_eq!(batch_ids(&env), [(id, false)]);
    }

    fn journal_path(env: &Env, id: &str) -> PathBuf {
        env.backups_dir().join(id).join(JOURNAL)
    }

    #[test]
    fn commit_compacts_the_journal_into_the_manifest() {
        let fx = Fixture::new();
        let env = fx.env();
        let id = make_batch(&env, "f", "old", "new");
        let dir = env.backups_dir().join(&id);
        assert!(dir.join(MANIFEST).is_file());
        assert!(!dir.join(JOURNAL).exists());
        // a crash between writing the manifest and removing the journal: manifest wins
        fs::write(dir.join(JOURNAL), "garbage that must not be read\n").unwrap();
        assert_eq!(read_manifest(&dir).unwrap().entries.len(), 1);
    }

    #[test]
    fn begin_record_is_durable_in_the_journal_before_the_destination_is_touched() {
        let fx = Fixture::new().system("f", "orig");
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        let intended = blake3::hash(b"new");
        b.begin_save_with(
            Side::System,
            &rp("f"),
            Action::Overwritten,
            &env.home.join("f"),
            None,
            Some(intended),
        )
        .unwrap();
        let id = b.id().unwrap().to_string();
        // Crash point: the batch is dropped here, the destination is untouched.
        // Everything undo needs is on disk, read by a fresh reader.
        drop(b);
        let dir = env.backups_dir().join(&id);
        assert!(!dir.join(MANIFEST).exists(), "no manifest before commit");
        let text = fs::read_to_string(journal_path(&env, &id)).unwrap();
        assert_eq!(text.lines().count(), 2, "header + one begin record: {text}");
        let m = read_manifest(&dir).unwrap();
        assert_eq!(m.entries.len(), 1);
        assert_eq!(m.entries[0].intended_hash, Some(intended));
        assert_eq!(m.entries[0].written_hash, None);
        assert_eq!(fs::read(dir.join("system/f")).unwrap(), b"orig");
        assert_eq!(batch_ids(&env), [(id, false)]);
    }

    #[test]
    fn undo_restores_a_write_whose_finish_record_was_lost() {
        let fx = Fixture::new().system("f", "orig");
        let env = fx.env();
        let p = env.home.join("f");
        let mut b = BackupBatch::new(&env);
        b.begin_save_with(
            Side::System,
            &rp("f"),
            Action::Overwritten,
            &p,
            None,
            Some(blake3::hash(b"new")),
        )
        .unwrap();
        let c = b.begin_created_with(Side::System, &rp("c"), Some(blake3::hash(b"fresh")));
        assert!(c.is_ok());
        // crash after the renames, before any finish record
        fs::write(&p, "new").unwrap();
        fs::write(env.home.join("c"), "fresh").unwrap();
        drop(b);
        let plan = plan_undo(&env).unwrap();
        assert_eq!(plan.restorable(), 2, "{:?}", plan.items);
        let rep = execute_undo(&env, &mut SyncState::new(), &plan);
        assert_eq!(rep.done(), 2);
        assert_eq!(fs::read(&p).unwrap(), b"orig");
        assert!(!env.home.join("c").exists());
    }

    #[test]
    fn unfinished_entry_is_still_skipped_when_content_is_not_what_doti_intended() {
        let fx = Fixture::new().system("f", "orig");
        let env = fx.env();
        let p = env.home.join("f");
        let mut b = BackupBatch::new(&env);
        b.begin_save_with(
            Side::System,
            &rp("f"),
            Action::Overwritten,
            &p,
            None,
            Some(blake3::hash(b"new")),
        )
        .unwrap();
        fs::write(&p, "someone else wrote this").unwrap();
        drop(b);
        let plan = plan_undo(&env).unwrap();
        assert_eq!(plan.restorable(), 0);
        let rep = execute_undo(&env, &mut SyncState::new(), &plan);
        assert_eq!(fs::read(&p).unwrap(), b"someone else wrote this");
        assert!(!rep.marked_undone);
    }

    #[test]
    fn a_torn_last_journal_line_is_ignored() {
        let fx = Fixture::new().system("f", "orig").system("g", "orig");
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        for r in ["f", "g"] {
            b.begin_save(
                Side::System,
                &rp(r),
                Action::Overwritten,
                &env.home.join(r),
                None,
            )
            .unwrap();
        }
        let id = b.id().unwrap().to_string();
        drop(b);
        let path = journal_path(&env, &id);
        let mut text = fs::read_to_string(&path).unwrap();
        text.truncate(text.len() - 10); // tear the last record
        fs::write(&path, text).unwrap();
        let m = read_manifest(&env.backups_dir().join(id)).unwrap();
        assert_eq!(m.entries.len(), 1);
    }

    #[test]
    fn recording_a_batch_is_linear_not_quadratic() {
        // The old design rewrote the whole manifest on every begin/finish, so
        // the bytes written grew with n^2. The journal only ever appends.
        let fx = Fixture::new();
        let env = fx.env();
        let mut b = BackupBatch::new(&env);
        let size_at = |b: &mut BackupBatch, from: usize, to: usize| -> u64 {
            for i in from..to {
                let idx = b
                    .begin_created(Side::System, &rp(&format!("dir/file-{i:05}")))
                    .unwrap();
                b.finish(idx, Some(blake3::hash(b"x"))).unwrap();
                assert!(
                    !env.backups_dir()
                        .join(b.id().unwrap())
                        .join(MANIFEST)
                        .exists(),
                    "manifest must only be written at commit"
                );
            }
            fs::metadata(journal_path(&env, b.id().unwrap()))
                .unwrap()
                .len()
        };
        let one = size_at(&mut b, 0, 250);
        let two = size_at(&mut b, 250, 500);
        // appending 250 more records adds about as many bytes as the first 250 did
        assert!(
            two < one * 21 / 10,
            "journal grew superlinearly: {one} -> {two}"
        );
        let id = b.commit(20).unwrap();
        assert_eq!(
            read_manifest(&env.backups_dir().join(id))
                .unwrap()
                .entries
                .len(),
            500
        );
    }
}
