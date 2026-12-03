//! Core filesystem comparison and synchronization logic for litefilesync.

pub mod compare;
pub mod entry;
pub mod error;
pub mod scan;

pub use compare::{
    compare, compare_with_options, CompareOptions, Comparison, ComparisonIssue, ConflictReason,
    Diff, ScanSide,
};
pub use entry::{
    Entry, EntryKind, IssueSeverity, PortablePermissions, RelativePath, RelativePathError, Scan,
    ScanIssue, ScanIssueKind,
};
pub use error::Error;
pub use scan::{
    scan, scan_with_options, validate_root, validate_roots, ScanCancellation, ScanOptions,
    ScanProgress, ScanRoots,
};
