use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::{Comparison, Diff, Entry, EntryKind, ScanSide};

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

/// Case-associated directory spellings and structurally blocked subtrees.
///
/// The index borrows immutable plan snapshots and is shared by planning, output
/// and execution so review output identifies the paths that execution will use.
pub struct PlanAssociations<'a> {
    left_to_right: HashMap<&'a Path, &'a Path>,
    right_to_left: HashMap<&'a Path, &'a Path>,
    left_structural_directories: HashSet<&'a Path>,
    right_structural_directories: HashSet<&'a Path>,
}

impl<'a> PlanAssociations<'a> {
    pub fn new(plan: &'a Plan) -> Self {
        Self::from_differences(&plan.comparison.differences)
    }

    pub(crate) fn from_differences(differences: &'a [Diff]) -> Self {
        let mut associations = Self {
            left_to_right: HashMap::new(),
            right_to_left: HashMap::new(),
            left_structural_directories: HashSet::new(),
            right_structural_directories: HashSet::new(),
        };
        for difference in differences {
            if let Diff::StructuralConflict { left, right, .. } = difference {
                for entry in left {
                    if entry.kind == EntryKind::Directory {
                        associations
                            .left_structural_directories
                            .insert(entry.path.as_path());
                    }
                }
                for entry in right {
                    if entry.kind == EntryKind::Directory {
                        associations
                            .right_structural_directories
                            .insert(entry.path.as_path());
                    }
                }
                continue;
            }

            if let (Some(left), Some(right)) = (difference.left(), difference.right()) {
                if left.kind == EntryKind::Directory && right.kind == EntryKind::Directory {
                    associations
                        .left_to_right
                        .insert(left.path.as_path(), right.path.as_path());
                    associations
                        .right_to_left
                        .insert(right.path.as_path(), left.path.as_path());
                }
            }
        }
        associations
    }

    /// Resolves a copy destination using the actual spelling of the nearest
    /// paired destination ancestor when the leaf itself is absent.
    pub fn copy_destination(&self, difference: &Diff, action: Action) -> PathBuf {
        match action {
            Action::CopyToRight => Self::resolve_destination(
                difference.left().expect("validated copy source"),
                difference.right(),
                &self.left_to_right,
            ),
            Action::CopyToLeft => Self::resolve_destination(
                difference.right().expect("validated copy source"),
                difference.left(),
                &self.right_to_left,
            ),
            _ => unreachable!("destination resolution requires a copy action"),
        }
    }

    fn resolve_destination(
        source: &Entry,
        destination: Option<&Entry>,
        directory_associations: &HashMap<&Path, &Path>,
    ) -> PathBuf {
        if let Some(destination) = destination {
            return destination.path.as_path().to_path_buf();
        }

        let source_path = source.path.as_path();
        for ancestor in source_path.ancestors().skip(1) {
            if let Some(destination_ancestor) = directory_associations.get(ancestor) {
                let suffix = source_path
                    .strip_prefix(ancestor)
                    .expect("a path ancestor is always a prefix");
                return destination_ancestor.join(suffix);
            }
        }
        source_path.to_path_buf()
    }

    /// Returns the structural-conflict directory that blocks an action, if any.
    pub fn operation_structural_conflict(
        &self,
        difference: &Diff,
        action: Action,
    ) -> Option<(ScanSide, PathBuf)> {
        match action {
            Action::CopyToRight => {
                let destination = self.copy_destination(difference, action);
                self.structural_ancestor(
                    difference.left().expect("copy source").path.as_path(),
                    ScanSide::Left,
                )
                .or_else(|| self.structural_ancestor(&destination, ScanSide::Right))
            }
            Action::CopyToLeft => {
                let destination = self.copy_destination(difference, action);
                self.structural_ancestor(
                    difference.right().expect("copy source").path.as_path(),
                    ScanSide::Right,
                )
                .or_else(|| self.structural_ancestor(&destination, ScanSide::Left))
            }
            Action::DeleteLeft => self.structural_ancestor(
                difference.left().expect("deletion target").path.as_path(),
                ScanSide::Left,
            ),
            Action::DeleteRight => self.structural_ancestor(
                difference.right().expect("deletion target").path.as_path(),
                ScanSide::Right,
            ),
            Action::Skip => None,
        }
    }

    fn structural_ancestor(&self, path: &Path, side: ScanSide) -> Option<(ScanSide, PathBuf)> {
        let blocked = match side {
            ScanSide::Left => &self.left_structural_directories,
            ScanSide::Right => &self.right_structural_directories,
        };
        path.ancestors()
            .find(|ancestor| blocked.contains(*ancestor))
            .map(|conflict| (side, conflict.to_path_buf()))
    }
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

#[derive(Clone, Copy)]
enum SummaryOperation {
    Add,
    Remove,
}

fn update_counter(
    value: &mut u64,
    amount: u64,
    operation: SummaryOperation,
) -> Result<(), PlanError> {
    *value = match operation {
        SummaryOperation::Add => value
            .checked_add(amount)
            .ok_or(PlanError::SummaryOverflow)?,
        SummaryOperation::Remove => value
            .checked_sub(amount)
            .ok_or(PlanError::SummaryUnderflow)?,
    };
    Ok(())
}

/// An operation count and its regular-file byte total.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CountBytes {
    pub count: u64,
    pub bytes: u64,
}

impl CountBytes {
    fn update(&mut self, entry: &Entry, operation: SummaryOperation) -> Result<(), PlanError> {
        update_counter(&mut self.count, 1, operation)?;
        update_counter(&mut self.bytes, regular_file_bytes(entry), operation)?;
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
    fn update(
        &mut self,
        source: &Entry,
        destination: &Entry,
        operation: SummaryOperation,
    ) -> Result<(), PlanError> {
        update_counter(&mut self.count, 1, operation)?;
        update_counter(
            &mut self.source_bytes,
            regular_file_bytes(source),
            operation,
        )?;
        update_counter(
            &mut self.destination_bytes,
            regular_file_bytes(destination),
            operation,
        )?;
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
            summary.update_row(comparison, item, SummaryOperation::Add)?;
        }
        Ok(summary)
    }

    fn update_row(
        &mut self,
        comparison: &Comparison,
        item: &PlanItem,
        operation: SummaryOperation,
    ) -> Result<(), PlanError> {
        let difference = &comparison.differences[item.diff_id.index()];
        if item.is_override() {
            update_counter(&mut self.overrides, 1, operation)?;
        }

        match item.action {
            Action::CopyToRight => {
                let source = single_left(difference);
                if let Some(destination) = single_optional_right(difference) {
                    self.replace_on_right
                        .update(source, destination, operation)?;
                } else {
                    self.copy_to_right.update(source, operation)?;
                }
            }
            Action::CopyToLeft => {
                let source = single_right(difference);
                if let Some(destination) = single_optional_left(difference) {
                    self.replace_on_left
                        .update(source, destination, operation)?;
                } else {
                    self.copy_to_left.update(source, operation)?;
                }
            }
            Action::DeleteLeft => {
                self.delete_left
                    .update(single_left(difference), operation)?;
            }
            Action::DeleteRight => {
                self.delete_right
                    .update(single_right(difference), operation)?;
            }
            Action::Skip => match difference {
                Diff::Conflict { .. } => {
                    update_counter(&mut self.conflicts, 1, operation)?;
                }
                Diff::StructuralConflict { .. } => {
                    update_counter(&mut self.structural_conflicts, 1, operation)?;
                }
                Diff::LeftOnly { .. } => {
                    update_counter(&mut self.skips.left_only, 1, operation)?;
                }
                Diff::RightOnly { .. } => {
                    update_counter(&mut self.skips.right_only, 1, operation)?;
                }
                Diff::NewerLeft { .. } | Diff::NewerRight { .. } | Diff::Equal { .. } => {
                    update_counter(&mut self.skips.paired, 1, operation)?;
                }
            },
        }

        Ok(())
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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct PlanTopology {
    nonempty_directories: Vec<bool>,
    left_children: Vec<Vec<usize>>,
    right_children: Vec<Vec<usize>>,
}

impl PlanTopology {
    fn new(differences: &[Diff]) -> Self {
        let mut topology = Self {
            nonempty_directories: vec![false; differences.len()],
            left_children: vec![Vec::new(); differences.len()],
            right_children: vec![Vec::new(); differences.len()],
        };
        let left_directories = directory_rows(differences, OrphanSide::Left);
        let right_directories = directory_rows(differences, OrphanSide::Right);

        for (index, difference) in differences.iter().enumerate() {
            for entry in difference.left_entries() {
                if let Some(parent) = nearest_directory(entry, &left_directories) {
                    topology.nonempty_directories[parent] = true;
                    topology.left_children[parent].push(index);
                }
            }
            for entry in difference.right_entries() {
                if let Some(parent) = nearest_directory(entry, &right_directories) {
                    topology.nonempty_directories[parent] = true;
                    topology.right_children[parent].push(index);
                }
            }
        }
        topology
    }
}

fn directory_rows(differences: &[Diff], side: OrphanSide) -> HashMap<&Path, usize> {
    let mut rows = HashMap::new();
    for (index, difference) in differences.iter().enumerate() {
        let entries = match side {
            OrphanSide::Left => difference.left_entries(),
            OrphanSide::Right => difference.right_entries(),
        };
        for entry in entries {
            if entry.kind == EntryKind::Directory {
                rows.insert(entry.path.as_path(), index);
            }
        }
    }
    rows
}

fn nearest_directory(entry: &Entry, directories: &HashMap<&Path, usize>) -> Option<usize> {
    let mut ancestor = entry.path.as_path().parent();
    while let Some(path) = ancestor {
        if path.as_os_str().is_empty() {
            break;
        }
        if let Some(index) = directories.get(path) {
            return Some(*index);
        }
        ancestor = path.parent();
    }
    None
}

/// A reviewable plan that owns its comparison and all execution-time snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Plan {
    comparison: Comparison,
    items: Vec<PlanItem>,
    mode: Mode,
    safety: SafetyPolicy,
    summary: PlanSummary,
    topology: PlanTopology,
}

impl Plan {
    /// Builds a plan with explicit item states after validating all invariants.
    ///
    /// Most callers should use [`Plan::automatic`] to apply the mirror or update
    /// action matrix. Nonempty directory actions are finalized from descendants.
    pub fn new(
        comparison: Comparison,
        mode: Mode,
        safety: SafetyPolicy,
        items: Vec<PlanItem>,
    ) -> Result<Self, PlanError> {
        let topology = PlanTopology::new(&comparison.differences);
        Self::with_topology(comparison, mode, safety, items, topology)
    }

    fn with_topology(
        comparison: Comparison,
        mode: Mode,
        safety: SafetyPolicy,
        items: Vec<PlanItem>,
        topology: PlanTopology,
    ) -> Result<Self, PlanError> {
        validate_items(&comparison, &items, &topology.nonempty_directories)?;
        let mut plan = Self {
            comparison,
            items,
            mode,
            safety,
            summary: PlanSummary::default(),
            topology,
        };
        plan.finalize_derived_actions();
        validate_items(
            &plan.comparison,
            &plan.items,
            &plan.topology.nonempty_directories,
        )?;
        plan.summary = PlanSummary::compute(&plan.comparison, &plan.items)?;
        Ok(plan)
    }

    /// Applies the approved automatic mirror or update matrix without filesystem writes.
    pub fn automatic(
        comparison: Comparison,
        mode: Mode,
        safety: SafetyPolicy,
    ) -> Result<Self, PlanError> {
        let topology = PlanTopology::new(&comparison.differences);
        let associations = PlanAssociations::from_differences(&comparison.differences);
        let mut items = Vec::with_capacity(comparison.differences.len());
        for (index, difference) in comparison.differences.iter().enumerate() {
            let index = u32::try_from(index).map_err(|_| PlanError::TooManyItems)?;
            let id = PlanItemId::from_index(index);
            let diff_id = DiffId::from_index(index);
            let proposed = automatic_action(difference, mode);
            let action = if associations
                .operation_structural_conflict(difference, proposed)
                .is_some()
            {
                Action::Skip
            } else {
                proposed
            };
            let origin = if topology.nonempty_directories[diff_id.index()] {
                ActionOrigin::Derived
            } else {
                ActionOrigin::Proposed
            };
            items.push(PlanItem::new(id, diff_id, action, action, origin));
        }
        Self::with_topology(comparison, mode, safety, items, topology)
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

    /// Changes one editable row and incrementally updates all affected cached totals.
    ///
    /// Setting the proposed action restores `ActionOrigin::Proposed`. Structural
    /// conflicts and nonempty directories are never editable. Descendant edits
    /// can change derived actions on ancestor directories.
    pub fn set_action(&mut self, id: PlanItemId, action: Action) -> Result<(), PlanError> {
        let index = id.index();
        if index >= self.items.len() || self.items[index].id != id {
            return Err(PlanError::UnknownItem { item: id });
        }
        if self.topology.nonempty_directories[index] {
            return Err(PlanError::NonemptyDirectory { item: id });
        }

        let old_item = self.items[index].clone();
        let origin = if action == old_item.proposed_action {
            ActionOrigin::Proposed
        } else {
            ActionOrigin::UserOverride
        };
        let candidate = PlanItem::new(
            old_item.id,
            old_item.diff_id,
            old_item.proposed_action,
            action,
            origin,
        );
        validate_origin(&candidate)?;
        validate_action(
            &self.comparison.differences[index],
            &candidate,
            candidate.proposed_action,
        )?;
        validate_action(&self.comparison.differences[index], &candidate, action)?;
        if action != Action::Skip
            && PlanAssociations::new(self)
                .operation_structural_conflict(&self.comparison.differences[index], action)
                .is_some()
        {
            return Err(PlanError::StructuralAncestor { item: id });
        }

        if candidate.action == old_item.action && candidate.origin == old_item.origin {
            return Ok(());
        }

        let mut affected = vec![index];
        for (ancestor, difference) in self.comparison.differences.iter().enumerate() {
            if ancestor != index
                && self.topology.nonempty_directories[ancestor]
                && difference_contains(difference, &self.comparison.differences[index])
            {
                affected.push(ancestor);
            }
        }
        affected.sort_unstable();
        affected.dedup();
        let old_items = affected
            .iter()
            .map(|index| (*index, self.items[*index].clone()))
            .collect::<Vec<_>>();

        self.items[index] = candidate;
        self.finalize_derived_actions();

        let mut summary = self.summary;
        let update_result = (|| {
            for (_, old_item) in &old_items {
                summary.update_row(&self.comparison, old_item, SummaryOperation::Remove)?;
            }
            for affected_index in &affected {
                summary.update_row(
                    &self.comparison,
                    &self.items[*affected_index],
                    SummaryOperation::Add,
                )?;
            }
            Ok(())
        })();

        if let Err(error) = update_result {
            for (old_index, old_item) in old_items {
                self.items[old_index] = old_item;
            }
            return Err(error);
        }

        self.summary = summary;
        Ok(())
    }

    /// Approves a versioning or trash plan and creates the immutable execution boundary.
    ///
    /// Permanent deletion deliberately requires [`Plan::approve_permanent`] instead.
    pub fn approve(mut self) -> Result<ApprovedPlan, PlanError> {
        if self.safety.deletion_policy == DeletionPolicy::Permanent {
            return Err(PlanError::PermanentApprovalRequired);
        }
        self.finalize_for_approval()?;
        Ok(ApprovedPlan { plan: self })
    }

    /// Approves permanent deletion with a distinct, per-run explicit confirmation token.
    pub fn approve_permanent(
        mut self,
        _approval: PermanentDeletionApproval,
    ) -> Result<ApprovedPlan, PlanError> {
        if self.safety.deletion_policy != DeletionPolicy::Permanent {
            return Err(PlanError::UnexpectedPermanentApproval);
        }
        self.finalize_for_approval()?;
        Ok(ApprovedPlan { plan: self })
    }

    fn finalize_for_approval(&mut self) -> Result<(), PlanError> {
        if self.comparison.has_structural_issues() {
            return Err(PlanError::StructuralIssues);
        }
        self.finalize_derived_actions();
        validate_items(
            &self.comparison,
            &self.items,
            &self.topology.nonempty_directories,
        )?;
        self.summary = PlanSummary::compute(&self.comparison, &self.items)?;
        Ok(())
    }

    fn finalize_derived_actions(&mut self) {
        let mut directories = (0..self.items.len())
            .filter(|index| self.topology.nonempty_directories[*index])
            .collect::<Vec<_>>();
        directories.sort_by_key(|index| {
            Reverse(
                self.comparison.differences[*index]
                    .path()
                    .as_path()
                    .components()
                    .count(),
            )
        });

        let mut actions = self
            .items
            .iter()
            .map(|item| item.action)
            .collect::<Vec<_>>();
        let associations = PlanAssociations::from_differences(&self.comparison.differences);
        for index in directories {
            let difference = &self.comparison.differences[index];
            let action = match difference {
                Diff::LeftOnly { left } if left.kind == EntryKind::Directory => {
                    derived_orphan_action(
                        &self.topology.left_children[index],
                        &actions,
                        OrphanSide::Left,
                    )
                }
                Diff::RightOnly { right } if right.kind == EntryKind::Directory => {
                    derived_orphan_action(
                        &self.topology.right_children[index],
                        &actions,
                        OrphanSide::Right,
                    )
                }
                _ => Action::Skip,
            };
            let action = if associations
                .operation_structural_conflict(difference, action)
                .is_some()
            {
                Action::Skip
            } else {
                action
            };
            actions[index] = action;
            self.items[index].action = action;
            self.items[index].origin = ActionOrigin::Derived;
        }
    }
}

/// An immutable plan that has crossed the explicit approval boundary.
///
/// There is intentionally no conversion from an unapproved [`Plan`]. Execution
/// APIs accept this type rather than accepting a plan directly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovedPlan {
    plan: Plan,
}

impl ApprovedPlan {
    pub const fn plan(&self) -> &Plan {
        &self.plan
    }

    pub const fn comparison(&self) -> &Comparison {
        self.plan.comparison()
    }

    pub fn items(&self) -> &[PlanItem] {
        self.plan.items()
    }

    pub fn item(&self, id: PlanItemId) -> Option<&PlanItem> {
        self.plan.item(id)
    }

    pub fn difference(&self, id: DiffId) -> Option<&Diff> {
        self.plan.difference(id)
    }

    pub const fn mode(&self) -> Mode {
        self.plan.mode()
    }

    pub const fn safety_policy(&self) -> &SafetyPolicy {
        self.plan.safety_policy()
    }

    pub const fn summary(&self) -> &PlanSummary {
        self.plan.summary()
    }

    /// Returns the plan for inspection or a later fresh approval workflow.
    /// Execution still requires reconstructing an `ApprovedPlan` through approval.
    pub fn into_plan(self) -> Plan {
        self.plan
    }
}

/// Proof that permanent deletion was explicitly confirmed for one execution flow.
/// The token carries no persistent configuration and cannot be constructed by default.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PermanentDeletionApproval {
    _private: (),
}

impl PermanentDeletionApproval {
    pub fn new(confirmation: &str) -> Result<Self, PlanError> {
        if confirmation == "DELETE" {
            Ok(Self { _private: () })
        } else {
            Err(PlanError::InvalidPermanentConfirmation)
        }
    }
}

/// Plan model validation failures.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum PlanError {
    #[error("comparison has structural scan or hash issues")]
    StructuralIssues,
    #[error("plan has {actual} items but its comparison requires {expected}")]
    ItemCount { expected: usize, actual: usize },
    #[error("a plan cannot contain more than {} items", u32::MAX)]
    TooManyItems,
    #[error("plan item at position {position} has invalid ID {actual:?}")]
    InvalidItemId { position: usize, actual: PlanItemId },
    #[error("plan item at position {position} references invalid difference {actual:?}")]
    InvalidDiffId { position: usize, actual: DiffId },
    #[error("plan item {item:?} does not exist")]
    UnknownItem { item: PlanItemId },
    #[error("plan item {item:?} has inconsistent action origin")]
    InvalidOrigin { item: PlanItemId },
    #[error("action {action:?} is not legal for plan item {item:?} and difference {diff:?}")]
    InvalidAction {
        item: PlanItemId,
        diff: DiffId,
        action: Action,
    },
    #[error("plan item {item:?} is beneath a structural-conflict directory and must be skipped")]
    StructuralAncestor { item: PlanItemId },
    #[error("nonempty directory plan item {item:?} has a derived action and cannot be edited")]
    NonemptyDirectory { item: PlanItemId },
    #[error("plan summary exceeds the available 64-bit counters")]
    SummaryOverflow,
    #[error("cached plan totals are inconsistent")]
    SummaryUnderflow,
    #[error("versioning path must be absolute: {}", path.display())]
    RelativeVersioningPath { path: PathBuf },
    #[error("permanent deletion requires explicit per-run permanent approval")]
    PermanentApprovalRequired,
    #[error("permanent approval was supplied for a non-permanent deletion policy")]
    UnexpectedPermanentApproval,
    #[error("permanent deletion confirmation must be exactly DELETE")]
    InvalidPermanentConfirmation,
}

/// Returns the automatic action for one row under the selected mode.
pub const fn automatic_action(difference: &Diff, mode: Mode) -> Action {
    match difference {
        Diff::LeftOnly { .. } => Action::CopyToRight,
        Diff::RightOnly { .. } => match mode {
            Mode::Mirror => Action::DeleteRight,
            Mode::Update => Action::Skip,
        },
        Diff::NewerLeft { .. } => Action::CopyToRight,
        Diff::NewerRight { .. } => match mode {
            Mode::Mirror => Action::CopyToRight,
            Mode::Update => Action::Skip,
        },
        Diff::Conflict { .. } | Diff::Equal { .. } | Diff::StructuralConflict { .. } => {
            Action::Skip
        }
    }
}

fn validate_items(
    comparison: &Comparison,
    items: &[PlanItem],
    nonempty_directories: &[bool],
) -> Result<(), PlanError> {
    if comparison.has_structural_issues() {
        return Err(PlanError::StructuralIssues);
    }
    if items.len() != comparison.differences.len() {
        return Err(PlanError::ItemCount {
            expected: comparison.differences.len(),
            actual: items.len(),
        });
    }

    let associations = PlanAssociations::from_differences(&comparison.differences);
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
        let nonempty = nonempty_directories[position];
        if nonempty && item.origin != ActionOrigin::Derived && !difference.is_structural_conflict()
        {
            return Err(PlanError::NonemptyDirectory { item: item.id });
        }
        if !nonempty && item.origin == ActionOrigin::Derived {
            return Err(PlanError::InvalidOrigin { item: item.id });
        }
        validate_action(difference, item, item.proposed_action)?;
        validate_action(difference, item, item.action)?;
        for action in [item.proposed_action, item.action] {
            if action != Action::Skip
                && associations
                    .operation_structural_conflict(difference, action)
                    .is_some()
            {
                return Err(PlanError::StructuralAncestor { item: item.id });
            }
        }
    }
    Ok(())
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

#[derive(Clone, Copy)]
enum OrphanSide {
    Left,
    Right,
}

fn derived_orphan_action(children: &[usize], actions: &[Action], side: OrphanSide) -> Action {
    let (copy, delete) = match side {
        OrphanSide::Left => (Action::CopyToRight, Action::DeleteLeft),
        OrphanSide::Right => (Action::CopyToLeft, Action::DeleteRight),
    };
    if children.iter().any(|index| actions[*index] == copy) {
        return copy;
    }
    if !children.is_empty() && children.iter().all(|index| actions[*index] == delete) {
        delete
    } else {
        Action::Skip
    }
}

fn difference_contains(directory: &Diff, descendant: &Diff) -> bool {
    difference_is_descendant(directory, descendant, OrphanSide::Left)
        || difference_is_descendant(directory, descendant, OrphanSide::Right)
}

fn difference_is_descendant(directory: &Diff, descendant: &Diff, side: OrphanSide) -> bool {
    let (directories, candidates) = match side {
        OrphanSide::Left => (directory.left_entries(), descendant.left_entries()),
        OrphanSide::Right => (directory.right_entries(), descendant.right_entries()),
    };
    directories.iter().any(|directory| {
        directory.kind == EntryKind::Directory
            && candidates.iter().any(|candidate| {
                candidate.path != directory.path
                    && candidate
                        .path
                        .as_path()
                        .starts_with(directory.path.as_path())
            })
    })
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
