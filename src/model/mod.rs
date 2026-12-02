//! Domain types: relative paths, file status, scan snapshots, synced state.

pub mod relpath;
pub mod snapshot;
pub mod status;
pub mod synced;

pub use relpath::{RelPath, RelPathError};
pub use snapshot::{Counts, Entry, Snapshot, scan_tracked};
pub use status::{Blocked, Compared, Drift, FileKind, Fingerprint, Status, compare};
pub use synced::SyncState;
