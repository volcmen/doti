//! Secret detection: a regex rule table and char-safe scanners.

pub mod rules;
pub mod scan;

pub use rules::{Rule, rules};
pub use scan::{AllowList, Finding, RepoFinding, ScanReport, scan_repo, scan_text};
