//! Core filesystem comparison and synchronization logic for litefilesync.

pub mod case;
pub mod compare;
pub mod entry;
pub mod error;
pub mod execute;
pub mod plan;
pub mod scan;

pub use case::{detect_case_sensitivity, CaseSensitivity, CaseSensitivityCapability};
pub use compare::{
    compare, compare_with_options, CompareOptions, Comparison, ComparisonIssue, ConflictReason,
    Diff, ScanSide, StructuralConflictReason,
};
pub use entry::{
    Entry, EntryKind, IssueSeverity, PortablePermissions, RelativePath, RelativePathError, Scan,
    ScanIssue, ScanIssueKind,
};
pub use error::Error;
pub use execute::{
    ActionError, ActionErrorKind, ActionExecutor, ActionResult, ActionStatus, ExecuteError,
    ExecutionCancellation,
};
pub use plan::{
    automatic_action, Action, ActionOrigin, ApprovedPlan, CountBytes, DeletionPolicy, DiffId, Mode,
    PermanentDeletionApproval, Plan, PlanError, PlanItem, PlanItemId, PlanSummary,
    ReplacementSummary, SafetyPolicy, SkipSummary, VersioningOptions,
};
pub use scan::{
    scan, scan_with_options, validate_root, validate_roots, ScanCancellation, ScanOptions,
    ScanProgress, ScanRoots,
};
