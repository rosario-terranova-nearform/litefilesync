use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::{Comparison, Diff, Entry, EntryKind};

/// A synchronization direction and deletion policy for an automatic plan.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Mode {
    Mirror,
    Update,
}

/// An operation selected for one comparison row.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Action {
    CopyToRight,
    CopyToLeft,
    DeleteLeft,
    DeleteRight,
    Skip,
}

/// How the current action on a plan item was selected.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ActionOrigin {
    Proposed,
    UserOverride,
    Derived,
}

/// A positional identifier for a difference within one immutable comparison.
///
/// IDs are not stable across fresh scans or comparisons.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DiffId(u32);

impl DiffId {
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A positional identifier for an item within one plan.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PlanItemId(u32);

impl PlanItemId {
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Action state associated with a difference by ID, without copying its snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanItem {
    id: PlanItemId,
    diff_id: DiffId,
    proposed_action: Action,
    action: Action,
    origin: ActionOrigin,
}

impl PlanItem {
    pub const fn new(
        id: PlanItemId,
        diff_id: DiffId,
        proposed_action: Action,
        action: Action,
        origin: ActionOrigin,
    ) -> Self {
        Self {
            id,
            diff_id,
            proposed_action,
            action,
            origin,
        }
    }

    pub const fn proposed(id: PlanItemId, diff_id: DiffId, action: Action) -> Self {
        Self::new(id, diff_id, action, action, ActionOrigin::Proposed)
    }

    pub const fn id(&self) -> PlanItemId {
        self.id
    }

    pub const fn diff_id(&self) -> DiffId {
        self.diff_id
    }

    pub const fn proposed_action(&self) -> Action {
        self.proposed_action
    }

    pub const fn action(&self) -> Action {
        self.action
    }

    pub const fn origin(&self) -> ActionOrigin {
        self.origin
    }

    pub const fn is_override(&self) -> bool {
        matches!(self.origin, ActionOrigin::UserOverride)
    }
}

/// An operation count and its regular-file byte total.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CountBytes {
    pub count: u64,
    pub bytes: u64,
}

impl CountBytes {
    fn add(&mut self, entry: &Entry) -> Result<(), PlanError> {
        self.count = self
            .count
            .checked_add(1)
            .ok_or(PlanError::SummaryOverflow)?;
        self.bytes = self
            .bytes
            .checked_add(regular_file_bytes(entry))
            .ok_or(PlanError::SummaryOverflow)?;
        Ok(())
    }
}

/// Replacement operations and both sides of their regular-file byte totals.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReplacementSummary {
    pub count: u64,
    pub source_bytes: u64,
    pub destination_bytes: u64,
}

impl ReplacementSummary {
    fn add(&mut self, source: &Entry, destination: &Entry) -> Result<(), PlanError> {
        self.count = self
            .count
            .checked_add(1)
            .ok_or(PlanError::SummaryOverflow)?;
        self.source_bytes = self
            .source_bytes
            .checked_add(regular_file_bytes(source))
            .ok_or(PlanError::SummaryOverflow)?;
        self.destination_bytes = self
            .destination_bytes
            .checked_add(regular_file_bytes(destination))
            .ok_or(PlanError::SummaryOverflow)?;
        Ok(())
    }
}

/// Intentional skips, classified by the underlying comparison row.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SkipSummary {
    pub left_only: u64,
    pub right_only: u64,
    pub paired: u64,
}

/// Cached plan totals. Conflicts are excluded from ordinary skip totals.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlanSummary {
    pub copy_to_left: CountBytes,
    pub copy_to_right: CountBytes,
    pub replace_on_left: ReplacementSummary,
    pub replace_on_right: ReplacementSummary,
    pub delete_left: CountBytes,
    pub delete_right: CountBytes,
    pub conflicts: u64,
    pub structural_conflicts: u64,
    pub skips: SkipSummary,
    pub overrides: u64,
}

impl PlanSummary {
    fn compute(comparison: &Comparison, items: &[PlanItem]) -> Result<Self, PlanError> {
        let mut summary = Self::default();

        for item in items {
            let difference = &comparison.differences[item.diff_id.index()];
            if item.is_override() {
                summary.overrides = summary
                    .overrides
                    .checked_add(1)
                    .ok_or(PlanError::SummaryOverflow)?;
            }

            match item.action {
                Action::CopyToRight => {
                    let source = single_left(difference);
                    if let Some(destination) = single_optional_right(difference) {
                        summary.replace_on_right.add(source, destination)?;
                    } else {
                        summary.copy_to_right.add(source)?;
                    }
                }
                Action::CopyToLeft => {
                    let source = single_right(difference);
                    if let Some(destination) = single_optional_left(difference) {
                        summary.replace_on_left.add(source, destination)?;
                    } else {
                        summary.copy_to_left.add(source)?;
                    }
                }
                Action::DeleteLeft => {
                    summary.delete_left.add(single_left(difference))?;
                }
                Action::DeleteRight => {
                    summary.delete_right.add(single_right(difference))?;
                }
                Action::Skip => match difference {
                    Diff::Conflict { .. } => {
                        summary.conflicts = summary
                            .conflicts
                            .checked_add(1)
                            .ok_or(PlanError::SummaryOverflow)?;
                    }
                    Diff::StructuralConflict { .. } => {
                        summary.structural_conflicts = summary
                            .structural_conflicts
                            .checked_add(1)
                            .ok_or(PlanError::SummaryOverflow)?;
                    }
                    Diff::LeftOnly { .. } => {
                        summary.skips.left_only = summary
                            .skips
                            .left_only
                            .checked_add(1)
                            .ok_or(PlanError::SummaryOverflow)?;
                    }
                    Diff::RightOnly { .. } => {
                        summary.skips.right_only = summary
                            .skips
                            .right_only
                            .checked_add(1)
                            .ok_or(PlanError::SummaryOverflow)?;
                    }
                    Diff::NewerLeft { .. } | Diff::NewerRight { .. } | Diff::Equal { .. } => {
                        summary.skips.paired = summary
                            .skips
                            .paired
                            .checked_add(1)
                            .ok_or(PlanError::SummaryOverflow)?;
                    }
                },
            }
        }

        Ok(summary)
    }
}

/// Independent versioning path overrides for the left and right roots.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VersioningOptions {
    left: Option<PathBuf>,
    right: Option<PathBuf>,
}

impl VersioningOptions {
    /// Creates overrides without creating backup directories or other artifacts.
    pub fn new(left: Option<PathBuf>, right: Option<PathBuf>) -> Result<Self, PlanError> {
        for path in [&left, &right].into_iter().flatten() {
            if !path.is_absolute() {
                return Err(PlanError::RelativeVersioningPath { path: path.clone() });
            }
        }
        Ok(Self { left, right })
    }

    pub fn left(&self) -> Option<&Path> {
        self.left.as_deref()
    }

    pub fn right(&self) -> Option<&Path> {
        self.right.as_deref()
    }
}

/// How deleted and replaced data is protected.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DeletionPolicy {
    Versioning,
    Trash,
    /// Permanent deletion is never the default and requires per-run approval.
    Permanent,
}

/// Safety settings owned by a plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafetyPolicy {
    deletion_policy: DeletionPolicy,
    versioning: VersioningOptions,
}

impl SafetyPolicy {
    pub const fn new(deletion_policy: DeletionPolicy, versioning: VersioningOptions) -> Self {
        Self {
            deletion_policy,
            versioning,
        }
    }

    pub const fn deletion_policy(&self) -> DeletionPolicy {
        self.deletion_policy
    }

    pub const fn versioning(&self) -> &VersioningOptions {
        &self.versioning
    }
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self::new(DeletionPolicy::Versioning, VersioningOptions::default())
    }
}

/// A reviewable plan that owns its comparison and all execution-time snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Plan {
    comparison: Comparison,
    items: Vec<PlanItem>,
    mode: Mode,
    safety: SafetyPolicy,
    summary: PlanSummary,
}

impl Plan {
    /// Builds a plan after validating IDs, row actions, origins and structural issues.
    /// Automatic mode-specific proposals are introduced by the planning task.
    pub fn new(
        comparison: Comparison,
        mode: Mode,
        safety: SafetyPolicy,
        items: Vec<PlanItem>,
    ) -> Result<Self, PlanError> {
        if comparison.has_structural_issues() {
            return Err(PlanError::StructuralIssues);
        }
        if items.len() != comparison.differences.len() {
            return Err(PlanError::ItemCount {
                expected: comparison.differences.len(),
                actual: items.len(),
            });
        }

        for (position, item) in items.iter().enumerate() {
            if item.id.index() != position {
                return Err(PlanError::InvalidItemId {
                    position,
                    actual: item.id,
                });
            }
            if item.diff_id.index() != position {
                return Err(PlanError::InvalidDiffId {
                    position,
                    actual: item.diff_id,
                });
            }
            let difference = &comparison.differences[position];
            validate_origin(item)?;
            validate_action(difference, item, item.proposed_action)?;
            validate_action(difference, item, item.action)?;
        }

        let summary = PlanSummary::compute(&comparison, &items)?;
        Ok(Self {
            comparison,
            items,
            mode,
            safety,
            summary,
        })
    }

    pub const fn comparison(&self) -> &Comparison {
        &self.comparison
    }

    pub fn items(&self) -> &[PlanItem] {
        &self.items
    }

    pub fn item(&self, id: PlanItemId) -> Option<&PlanItem> {
        self.items.get(id.index())
    }

    pub fn item_for_diff(&self, id: DiffId) -> Option<&PlanItem> {
        self.items.get(id.index())
    }

    pub fn difference(&self, id: DiffId) -> Option<&Diff> {
        self.comparison.differences.get(id.index())
    }

    pub const fn mode(&self) -> Mode {
        self.mode
    }

    pub const fn safety_policy(&self) -> &SafetyPolicy {
        &self.safety
    }

    pub const fn summary(&self) -> &PlanSummary {
        &self.summary
    }
}

/// Plan model validation failures.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum PlanError {
    #[error("comparison has structural scan or hash issues")]
    StructuralIssues,
    #[error("plan has {actual} items but its comparison requires {expected}")]
    ItemCount { expected: usize, actual: usize },
    #[error("plan item at position {position} has invalid ID {actual:?}")]
    InvalidItemId { position: usize, actual: PlanItemId },
    #[error("plan item at position {position} references invalid difference {actual:?}")]
    InvalidDiffId { position: usize, actual: DiffId },
    #[error("plan item {item:?} has inconsistent action origin")]
    InvalidOrigin { item: PlanItemId },
    #[error("action {action:?} is not legal for plan item {item:?} and difference {diff:?}")]
    InvalidAction {
        item: PlanItemId,
        diff: DiffId,
        action: Action,
    },
    #[error("plan summary exceeds the available 64-bit counters")]
    SummaryOverflow,
    #[error("versioning path must be absolute: {}", path.display())]
    RelativeVersioningPath { path: PathBuf },
}

fn validate_origin(item: &PlanItem) -> Result<(), PlanError> {
    let valid = match item.origin {
        ActionOrigin::Proposed => item.action == item.proposed_action,
        ActionOrigin::UserOverride => item.action != item.proposed_action,
        ActionOrigin::Derived => true,
    };
    if valid {
        Ok(())
    } else {
        Err(PlanError::InvalidOrigin { item: item.id })
    }
}

fn validate_action(difference: &Diff, item: &PlanItem, action: Action) -> Result<(), PlanError> {
    if difference.is_structural_conflict() {
        return if action == Action::Skip {
            Ok(())
        } else {
            Err(invalid_action(item, action))
        };
    }

    let left = difference.left_entries();
    let right = difference.right_entries();
    let legal = match action {
        Action::CopyToRight => left.len() == 1 && right.len() <= 1,
        Action::CopyToLeft => right.len() == 1 && left.len() <= 1,
        Action::DeleteLeft => left.len() == 1 && right.is_empty(),
        Action::DeleteRight => right.len() == 1 && left.is_empty(),
        Action::Skip => true,
    };

    if legal {
        Ok(())
    } else {
        Err(invalid_action(item, action))
    }
}

fn invalid_action(item: &PlanItem, action: Action) -> PlanError {
    PlanError::InvalidAction {
        item: item.id,
        diff: item.diff_id,
        action,
    }
}

fn single_left(difference: &Diff) -> &Entry {
    difference
        .left_entries()
        .first()
        .expect("validated actions have one left source")
}

fn single_right(difference: &Diff) -> &Entry {
    difference
        .right_entries()
        .first()
        .expect("validated actions have one right source")
}

fn single_optional_left(difference: &Diff) -> Option<&Entry> {
    match difference.left_entries() {
        [] => None,
        [entry] => Some(entry),
        _ => unreachable!("validated actions have at most one left destination"),
    }
}

fn single_optional_right(difference: &Diff) -> Option<&Entry> {
    match difference.right_entries() {
        [] => None,
        [entry] => Some(entry),
        _ => unreachable!("validated actions have at most one right destination"),
    }
}

const fn regular_file_bytes(entry: &Entry) -> u64 {
    if matches!(entry.kind, EntryKind::File) {
        entry.size
    } else {
        0
    }
}
