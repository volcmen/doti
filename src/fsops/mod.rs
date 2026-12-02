//! Everything that writes to disk: atomic replace, backups, plans, execution
//! and the untracked-side walker.

pub mod backup;
pub mod exec;
pub mod plan;
pub mod replace;
pub mod walk;

pub use backup::{Action, BackupBatch, Side, UndoItem, UndoKind, UndoPlan, UndoReport, UndoResult};
pub use backup::{execute_undo, plan_undo};
pub use exec::{Outcome, Report, execute};
pub use plan::{OpKind, Plan, PlannedOp, Warning, plan_add, plan_apply, plan_pull, plan_untrack};
pub use replace::{ReplaceError, ReplaceOpts, replace_file};
pub use walk::{Child, ChildKind, Collected, IgnoreSet, WalkError, collect_files, list_dir};
