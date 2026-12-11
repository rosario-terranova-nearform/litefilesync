//! Approval-gated ordered execution and filesystem safety primitives.
//!
//! Every operation requires an [`ApprovedPlan`] and performs stale snapshot
//! checks immediately before modifying a synchronized tree. Ordered execution
//! is sequential, reports independent action failures and never attempts a
//! global rollback.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;

use crate::{
    Action, ApprovedPlan, DeletionPolicy, Diff, Entry, EntryKind, PlanItemId, PortablePermissions,
    RelativePath, ScanSide,
};

mod ordered;

pub use ordered::{
    execute, execute_with_cancellation, execute_with_progress, ExecuteReport, ExecutionEvent,
    ExecutionPhase, ExecutionProgress, ExecutionWorker,
};

static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);
const COPY_BUFFER_SIZE: usize = 64 * 1024;
const UNIQUE_PATH_ATTEMPTS: usize = 1_000;

/// A clonable cooperative cancellation flag for execution primitives.
#[derive(Clone, Debug, Default)]
pub struct ExecutionCancellation(Arc<AtomicBool>);

impl ExecutionCancellation {
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Active copies clean up their temporary files;
    /// protection and rename sequences are allowed to finish without interruption.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// The result state of one requested plan action.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ActionStatus {
    Completed,
    Skipped,
    Cancelled,
    Failed,
}

/// A stable category for an action-level execution problem.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ActionErrorKind {
    InvalidAction,
    SourceChanged,
    DestinationChanged,
    DestinationUnexpectedlyPresent,
    DirectoryNotEmpty,
    UnsupportedSpecialFile,
    ParentFailed,
    StructuralConflict,
    Io,
    Protection,
    Restoration,
}

impl ActionErrorKind {
    fn is_skip(self) -> bool {
        matches!(
            self,
            Self::SourceChanged
                | Self::DestinationChanged
                | Self::DestinationUnexpectedlyPresent
                | Self::DirectoryNotEmpty
                | Self::UnsupportedSpecialFile
                | Self::ParentFailed
                | Self::StructuralConflict
        )
    }
}

/// Details about a skipped or failed action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActionError {
    pub kind: ActionErrorKind,
    pub path: PathBuf,
    pub message: String,
    /// A severe error means old destination data could not be restored to its
    /// original path. The message identifies its remaining protected location.
    pub severe: bool,
}

impl fmt::Display for ActionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.as_os_str().is_empty() {
            self.message.fmt(formatter)
        } else {
            write!(formatter, "{}: {}", self.path.display(), self.message)
        }
    }
}

impl ActionError {
    fn new(kind: ActionErrorKind, path: PathBuf, message: impl Into<String>) -> Self {
        Self {
            kind,
            path,
            message: message.into(),
            severe: false,
        }
    }

    fn io(path: PathBuf, operation: &str, error: io::Error) -> Self {
        Self::new(ActionErrorKind::Io, path, format!("{operation}: {error}"))
    }

    fn protection(path: PathBuf, message: impl Into<String>) -> Self {
        Self::new(ActionErrorKind::Protection, path, message)
    }

    fn restoration(path: PathBuf, message: impl Into<String>) -> Self {
        Self {
            kind: ActionErrorKind::Restoration,
            path,
            message: message.into(),
            severe: true,
        }
    }
}

/// The outcome of one low-level action. Independent errors are values rather
/// than fatal executor errors so an ordered driver can continue unrelated rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActionResult {
    pub item: PlanItemId,
    pub action: Action,
    pub status: ActionStatus,
    pub error: Option<ActionError>,
}

impl ActionResult {
    fn completed(item: PlanItemId, action: Action) -> Self {
        Self {
            item,
            action,
            status: ActionStatus::Completed,
            error: None,
        }
    }

    fn skipped(item: PlanItemId, action: Action, error: Option<ActionError>) -> Self {
        Self {
            item,
            action,
            status: ActionStatus::Skipped,
            error,
        }
    }

    fn cancelled(item: PlanItemId, action: Action) -> Self {
        Self {
            item,
            action,
            status: ActionStatus::Cancelled,
            error: None,
        }
    }

    fn failed(item: PlanItemId, action: Action, error: ActionError) -> Self {
        Self {
            item,
            action,
            status: ActionStatus::Failed,
            error: Some(error),
        }
    }

    fn from_error(item: PlanItemId, action: Action, error: ActionError) -> Self {
        if error.kind.is_skip() {
            Self::skipped(item, action, Some(error))
        } else {
            Self::failed(item, action, error)
        }
    }
}

/// Fatal validation performed before any approved action can run.
#[derive(Debug, Error)]
pub enum ExecuteError {
    #[error("failed to access execution root '{}': {source}", root.display())]
    Root {
        root: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("execution root changed since scanning: '{}' resolved to '{}'", expected.display(), actual.display())]
    RootChanged { expected: PathBuf, actual: PathBuf },
    #[error("execution root is not a directory: {}", root.display())]
    RootNotDirectory { root: PathBuf },
    #[error("failed to resolve versioning path '{}': {source}", path.display())]
    VersioningPath {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("versioning path '{}' overlaps synchronized root '{}'", backup.display(), root.display())]
    OverlappingVersioningPath { backup: PathBuf, root: PathBuf },
    #[error("left and right versioning paths must be independent: {}", path.display())]
    SharedVersioningPath { path: PathBuf },
    #[error("cannot derive a sibling versioning path for root {}", root.display())]
    InvalidVersioningRoot { root: PathBuf },
}

/// Case-associated directories and structurally blocked subtrees from one plan.
/// Paths are borrowed from the immutable approved snapshots.
struct ExecutionIndex<'a> {
    left_to_right: HashMap<&'a Path, &'a Path>,
    right_to_left: HashMap<&'a Path, &'a Path>,
    left_structural_directories: HashSet<&'a Path>,
    right_structural_directories: HashSet<&'a Path>,
}

impl<'a> ExecutionIndex<'a> {
    fn new(plan: &'a ApprovedPlan) -> Self {
        let mut index = Self {
            left_to_right: HashMap::new(),
            right_to_left: HashMap::new(),
            left_structural_directories: HashSet::new(),
            right_structural_directories: HashSet::new(),
        };
        for difference in &plan.comparison().differences {
            if let Diff::StructuralConflict { left, right, .. } = difference {
                for entry in left {
                    if entry.kind == EntryKind::Directory {
                        index
                            .left_structural_directories
                            .insert(entry.path.as_path());
                    }
                }
                for entry in right {
                    if entry.kind == EntryKind::Directory {
                        index
                            .right_structural_directories
                            .insert(entry.path.as_path());
                    }
                }
                continue;
            }

            if let (Some(left), Some(right)) = (difference.left(), difference.right()) {
                if left.kind == EntryKind::Directory && right.kind == EntryKind::Directory {
                    index
                        .left_to_right
                        .insert(left.path.as_path(), right.path.as_path());
                    index
                        .right_to_left
                        .insert(right.path.as_path(), left.path.as_path());
                }
            }
        }
        index
    }

    fn copy_destination(&self, difference: &Diff, action: Action) -> PathBuf {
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

    fn validate_copy(
        &self,
        difference: &Diff,
        action: Action,
        destination: &Path,
        left_root: &Path,
        right_root: &Path,
    ) -> Result<(), ActionError> {
        let (source, source_side, destination_side) = match action {
            Action::CopyToRight => (
                difference.left().expect("validated copy source"),
                ScanSide::Left,
                ScanSide::Right,
            ),
            Action::CopyToLeft => (
                difference.right().expect("validated copy source"),
                ScanSide::Right,
                ScanSide::Left,
            ),
            _ => unreachable!("structural validation requires a copy action"),
        };
        self.validate_path(source.path.as_path(), source_side, left_root, right_root)?;
        self.validate_path(destination, destination_side, left_root, right_root)
    }

    fn validate_delete(
        &self,
        target: &Entry,
        side: ScanSide,
        left_root: &Path,
        right_root: &Path,
    ) -> Result<(), ActionError> {
        self.validate_path(target.path.as_path(), side, left_root, right_root)
    }

    fn validate_path(
        &self,
        path: &Path,
        side: ScanSide,
        left_root: &Path,
        right_root: &Path,
    ) -> Result<(), ActionError> {
        let blocked = match side {
            ScanSide::Left => &self.left_structural_directories,
            ScanSide::Right => &self.right_structural_directories,
        };
        if let Some(conflict) = path
            .ancestors()
            .find(|ancestor| blocked.contains(*ancestor))
        {
            let root = match side {
                ScanSide::Left => left_root,
                ScanSide::Right => right_root,
            };
            return Err(ActionError::new(
                ActionErrorKind::StructuralConflict,
                root.join(conflict),
                "operation is inside a directory with an unresolved structural case conflict",
            ));
        }
        Ok(())
    }
}

/// Executes individual actions from an approved plan.
///
/// Most callers should use [`execute`] or [`ExecutionWorker`] for deterministic
/// whole-plan ordering. Constructing this engine creates no temporary or backup
/// artifacts.
pub struct ActionExecutor<'a> {
    plan: &'a ApprovedPlan,
    left_root: PathBuf,
    right_root: PathBuf,
    index: ExecutionIndex<'a>,
    protection: Protection,
    cancellation: ExecutionCancellation,
}

impl<'a> ActionExecutor<'a> {
    pub fn new(plan: &'a ApprovedPlan) -> Result<Self, ExecuteError> {
        Self::with_cancellation(plan, ExecutionCancellation::new())
    }

    pub fn with_cancellation(
        plan: &'a ApprovedPlan,
        cancellation: ExecutionCancellation,
    ) -> Result<Self, ExecuteError> {
        let left_root = checked_root(&plan.comparison().left_root)?;
        let right_root = checked_root(&plan.comparison().right_root)?;
        let protection = Protection::new(&left_root, &right_root, plan.safety_policy())?;
        let index = ExecutionIndex::new(plan);
        Ok(Self {
            plan,
            left_root,
            right_root,
            index,
            protection,
            cancellation,
        })
    }

    pub fn cancellation(&self) -> ExecutionCancellation {
        self.cancellation.clone()
    }

    fn copy_destination(&self, difference: &Diff, action: Action) -> Option<(ScanSide, PathBuf)> {
        let side = match action {
            Action::CopyToRight => ScanSide::Right,
            Action::CopyToLeft => ScanSide::Left,
            _ => return None,
        };
        Some((side, self.index.copy_destination(difference, action)))
    }

    /// Executes one action without changing any other plan row.
    pub fn execute_item(&mut self, id: PlanItemId) -> ActionResult {
        self.execute_item_with_observer(id, &mut |_| {})
    }

    /// Executes one action and reports cumulative bytes streamed for its file copy.
    fn execute_item_with_observer(
        &mut self,
        id: PlanItemId,
        observer: &mut dyn FnMut(u64),
    ) -> ActionResult {
        let Some(item) = self.plan.item(id).cloned() else {
            return ActionResult::failed(
                id,
                Action::Skip,
                ActionError::new(
                    ActionErrorKind::InvalidAction,
                    PathBuf::new(),
                    "plan item does not exist",
                ),
            );
        };
        let action = item.action();
        if action == Action::Skip {
            return ActionResult::skipped(id, action, None);
        }
        if self.cancellation.is_cancelled() {
            return ActionResult::cancelled(id, action);
        }
        let Some(difference) = self.plan.difference(item.diff_id()).cloned() else {
            return ActionResult::failed(
                id,
                action,
                ActionError::new(
                    ActionErrorKind::InvalidAction,
                    PathBuf::new(),
                    "plan item references a missing difference",
                ),
            );
        };

        let result = match action {
            Action::CopyToRight | Action::CopyToLeft => {
                let destination_relative = self.index.copy_destination(&difference, action);
                self.index
                    .validate_copy(
                        &difference,
                        action,
                        &destination_relative,
                        &self.left_root,
                        &self.right_root,
                    )
                    .and_then(|()| {
                        let operation = CopyOperation::new(
                            &self.left_root,
                            &self.right_root,
                            &difference,
                            action,
                            destination_relative,
                        );
                        copy_entry(
                            operation,
                            &self.cancellation,
                            &mut self.protection,
                            Some(observer),
                        )
                    })
            }
            Action::DeleteLeft | Action::DeleteRight => {
                let operation =
                    DeleteOperation::new(&self.left_root, &self.right_root, &difference, action);
                self.index
                    .validate_delete(
                        &operation.target,
                        operation.side,
                        &self.left_root,
                        &self.right_root,
                    )
                    .and_then(|()| {
                        delete_entry(operation, &self.cancellation, &mut self.protection)
                    })
            }
            Action::Skip => unreachable!("skip returned above"),
        };

        match result {
            Ok(OperationOutcome::Completed) => ActionResult::completed(id, action),
            Ok(OperationOutcome::Cancelled) => ActionResult::cancelled(id, action),
            Err(error) => ActionResult::from_error(id, action, error),
        }
    }
}

fn checked_root(root: &Path) -> Result<PathBuf, ExecuteError> {
    let expected = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| ExecuteError::Root {
                root: root.to_path_buf(),
                source,
            })?
            .join(root)
    };
    let canonical = fs::canonicalize(&expected).map_err(|source| ExecuteError::Root {
        root: expected.clone(),
        source,
    })?;
    if canonical != expected {
        return Err(ExecuteError::RootChanged {
            expected,
            actual: canonical,
        });
    }
    let metadata = fs::metadata(&canonical).map_err(|source| ExecuteError::Root {
        root: canonical.clone(),
        source,
    })?;
    if !metadata.is_dir() {
        return Err(ExecuteError::RootNotDirectory { root: canonical });
    }
    Ok(canonical)
}

struct CopyOperation {
    source_root: PathBuf,
    destination_root: PathBuf,
    source: Entry,
    destination: Option<Entry>,
    destination_side: ScanSide,
    destination_relative: PathBuf,
}

impl CopyOperation {
    fn new(
        left_root: &Path,
        right_root: &Path,
        difference: &Diff,
        action: Action,
        destination_relative: PathBuf,
    ) -> Self {
        match action {
            Action::CopyToRight => Self {
                source_root: left_root.to_path_buf(),
                destination_root: right_root.to_path_buf(),
                source: difference.left().expect("validated copy source").clone(),
                destination: difference.right().cloned(),
                destination_side: ScanSide::Right,
                destination_relative,
            },
            Action::CopyToLeft => Self {
                source_root: right_root.to_path_buf(),
                destination_root: left_root.to_path_buf(),
                source: difference.right().expect("validated copy source").clone(),
                destination: difference.left().cloned(),
                destination_side: ScanSide::Left,
                destination_relative,
            },
            _ => unreachable!("copy operation requires a copy action"),
        }
    }
}

struct DeleteOperation {
    root: PathBuf,
    target: Entry,
    side: ScanSide,
}

impl DeleteOperation {
    fn new(left_root: &Path, right_root: &Path, difference: &Diff, action: Action) -> Self {
        match action {
            Action::DeleteLeft => Self {
                root: left_root.to_path_buf(),
                target: difference
                    .left()
                    .expect("validated deletion target")
                    .clone(),
                side: ScanSide::Left,
            },
            Action::DeleteRight => Self {
                root: right_root.to_path_buf(),
                target: difference
                    .right()
                    .expect("validated deletion target")
                    .clone(),
                side: ScanSide::Right,
            },
            _ => unreachable!("delete operation requires a deletion action"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OperationOutcome {
    Completed,
    Cancelled,
}

#[derive(Clone, Debug)]
struct Fingerprint {
    kind: EntryKind,
    size: u64,
    mtime: Option<SystemTime>,
    symlink_target: Option<PathBuf>,
    permissions: PortablePermissions,
}

impl Fingerprint {
    fn observe(path: &Path) -> Result<Option<Self>, ActionError> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(ActionError::io(
                    path.to_path_buf(),
                    "failed to read metadata",
                    error,
                ))
            }
        };
        let file_type = metadata.file_type();
        let kind = if file_type.is_file() {
            EntryKind::File
        } else if file_type.is_dir() {
            EntryKind::Directory
        } else if file_type.is_symlink() {
            EntryKind::Symlink
        } else {
            return Err(ActionError::new(
                ActionErrorKind::UnsupportedSpecialFile,
                path.to_path_buf(),
                "unsupported special files are never copied or deleted",
            ));
        };
        let mtime = if kind == EntryKind::Directory {
            None
        } else {
            Some(metadata.modified().map_err(|error| {
                ActionError::io(
                    path.to_path_buf(),
                    "failed to read modification time",
                    error,
                )
            })?)
        };
        let symlink_target = if kind == EntryKind::Symlink {
            Some(fs::read_link(path).map_err(|error| {
                ActionError::io(path.to_path_buf(), "failed to read symlink target", error)
            })?)
        } else {
            None
        };
        Ok(Some(Self {
            kind,
            size: metadata.len(),
            mtime,
            symlink_target,
            permissions: portable_permissions(&metadata),
        }))
    }

    fn from_open_file(metadata: &fs::Metadata) -> io::Result<Self> {
        if !metadata.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "opened source is no longer a regular file",
            ));
        }
        Ok(Self {
            kind: EntryKind::File,
            size: metadata.len(),
            mtime: Some(metadata.modified()?),
            symlink_target: None,
            permissions: portable_permissions(metadata),
        })
    }

    fn matches(&self, expected: &Entry) -> bool {
        if self.kind != expected.kind {
            return false;
        }
        if expected.kind == EntryKind::Directory {
            return true;
        }
        self.size == expected.size
            && self.mtime == expected.mtime
            && self.symlink_target == expected.symlink_target
            && self.permissions == expected.permissions
    }
}

fn portable_permissions(metadata: &fs::Metadata) -> PortablePermissions {
    let permissions = metadata.permissions();
    #[cfg(unix)]
    let unix_mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(permissions.mode() & 0o7777)
    };
    #[cfg(not(unix))]
    let unix_mode = None;
    PortablePermissions {
        readonly: permissions.readonly(),
        unix_mode,
    }
}

fn validate_existing(path: &Path, expected: &Entry, source: bool) -> Result<(), ActionError> {
    let kind = if source {
        ActionErrorKind::SourceChanged
    } else {
        ActionErrorKind::DestinationChanged
    };
    match Fingerprint::observe(path)? {
        Some(observed) if observed.matches(expected) => Ok(()),
        Some(_) => Err(ActionError::new(
            kind,
            path.to_path_buf(),
            "entry no longer matches its approved snapshot",
        )),
        None => Err(ActionError::new(
            kind,
            path.to_path_buf(),
            "entry is missing from its approved location",
        )),
    }
}

fn validate_absent(path: &Path) -> Result<(), ActionError> {
    if Fingerprint::observe(path)?.is_some() {
        Err(ActionError::new(
            ActionErrorKind::DestinationUnexpectedlyPresent,
            path.to_path_buf(),
            "destination was absent in the approved snapshot but now exists",
        ))
    } else {
        Ok(())
    }
}

fn validate_destination(path: &Path, expected: Option<&Entry>) -> Result<(), ActionError> {
    match expected {
        Some(expected) => {
            validate_existing(path, expected, false)?;
            if expected.kind == EntryKind::Directory {
                ensure_empty_directory(path)?;
            }
            Ok(())
        }
        None => validate_absent(path),
    }
}

fn ensure_empty_directory(path: &Path) -> Result<(), ActionError> {
    let mut children = fs::read_dir(path).map_err(|error| {
        ActionError::io(
            path.to_path_buf(),
            "failed to check directory emptiness",
            error,
        )
    })?;
    match children.next() {
        None => Ok(()),
        Some(Ok(_)) => Err(ActionError::new(
            ActionErrorKind::DirectoryNotEmpty,
            path.to_path_buf(),
            "directory is not empty at execution time",
        )),
        Some(Err(error)) => Err(ActionError::io(
            path.to_path_buf(),
            "failed to check directory emptiness",
            error,
        )),
    }
}

fn copy_entry(
    operation: CopyOperation,
    cancellation: &ExecutionCancellation,
    protection: &mut Protection,
    observer: Option<&mut dyn FnMut(u64)>,
) -> Result<OperationOutcome, ActionError> {
    let source_path = operation.source_root.join(operation.source.path.as_path());
    let destination_relative = &operation.destination_relative;
    let destination_path = operation.destination_root.join(destination_relative);

    validate_existing(&source_path, &operation.source, true)?;
    validate_destination(&destination_path, operation.destination.as_ref())?;
    if cancellation.is_cancelled() {
        return Ok(OperationOutcome::Cancelled);
    }
    ensure_parent_directories(&operation.destination_root, destination_relative)?;
    let destination_parent = destination_path
        .parent()
        .expect("relative entries always have a root parent");

    let prepared = match operation.source.kind {
        EntryKind::File => prepare_file_copy(
            &source_path,
            &operation.source,
            destination_parent,
            cancellation,
            observer,
        )?,
        EntryKind::Symlink => {
            prepare_symlink_copy(&source_path, &operation.source, destination_parent).map(Some)?
        }
        EntryKind::Directory => prepare_directory_copy(destination_parent).map(Some)?,
    };
    let Some(mut temporary) = prepared else {
        return Ok(OperationOutcome::Cancelled);
    };

    if cancellation.is_cancelled() {
        return Ok(OperationOutcome::Cancelled);
    }
    validate_existing(&source_path, &operation.source, true)?;
    validate_destination(&destination_path, operation.destination.as_ref())?;

    let protected = match operation.destination.as_ref() {
        Some(destination) => Some(protection.protect_replacement(
            operation.destination_side,
            destination,
            &destination_path,
            destination_parent,
        )?),
        None => None,
    };

    install_temporary(&mut temporary, &destination_path, protected, protection)?;
    sync_directory_best_effort(destination_parent);
    Ok(OperationOutcome::Completed)
}

struct TemporaryEntry {
    path: PathBuf,
    kind: EntryKind,
    armed: bool,
}

impl TemporaryEntry {
    fn new(path: PathBuf, kind: EntryKind) -> Self {
        Self {
            path,
            kind,
            armed: true,
        }
    }

    fn mark_installed(&mut self) {
        self.armed = false;
    }

    fn take_back(&mut self, destination: &Path) -> io::Result<()> {
        fs::rename(destination, &self.path)?;
        self.armed = true;
        Ok(())
    }
}

impl Drop for TemporaryEntry {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_entry(&self.path, self.kind);
        }
    }
}

fn prepare_file_copy(
    source_path: &Path,
    source: &Entry,
    destination_parent: &Path,
    cancellation: &ExecutionCancellation,
    mut observer: Option<&mut dyn FnMut(u64)>,
) -> Result<Option<TemporaryEntry>, ActionError> {
    let mut source_file = File::open(source_path).map_err(|error| {
        ActionError::io(
            source_path.to_path_buf(),
            "failed to open source file",
            error,
        )
    })?;
    let opened = Fingerprint::from_open_file(&source_file.metadata().map_err(|error| {
        ActionError::io(
            source_path.to_path_buf(),
            "failed to inspect opened source file",
            error,
        )
    })?)
    .map_err(|error| {
        ActionError::new(
            ActionErrorKind::SourceChanged,
            source_path.to_path_buf(),
            error.to_string(),
        )
    })?;
    if !opened.matches(source) {
        return Err(ActionError::new(
            ActionErrorKind::SourceChanged,
            source_path.to_path_buf(),
            "opened source does not match its approved snapshot",
        ));
    }

    let (temporary, mut temporary_file) = create_temporary_file(destination_parent)?;
    let mut buffer = [0_u8; COPY_BUFFER_SIZE];
    let mut copied = 0_u64;
    let mut hasher = source.content_hash.map(|_| blake3::Hasher::new());

    loop {
        if cancellation.is_cancelled() {
            return Ok(None);
        }
        let read = match source_file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(ActionError::io(
                    source_path.to_path_buf(),
                    "failed to read source file",
                    error,
                ))
            }
        };
        temporary_file.write_all(&buffer[..read]).map_err(|error| {
            ActionError::io(
                temporary.path.clone(),
                "failed to write temporary file",
                error,
            )
        })?;
        copied = copied.checked_add(read as u64).ok_or_else(|| {
            ActionError::new(
                ActionErrorKind::SourceChanged,
                source_path.to_path_buf(),
                "copied byte count overflowed",
            )
        })?;
        if let Some(hasher) = &mut hasher {
            hasher.update(&buffer[..read]);
        }
        if let Some(observer) = &mut observer {
            observer(copied);
        }
    }

    if copied != source.size {
        return Err(ActionError::new(
            ActionErrorKind::SourceChanged,
            source_path.to_path_buf(),
            format!(
                "source byte count changed during copy: expected {}, copied {copied}",
                source.size
            ),
        ));
    }
    if let (Some(expected), Some(hasher)) = (source.content_hash, hasher) {
        if hasher.finalize() != expected {
            return Err(ActionError::new(
                ActionErrorKind::SourceChanged,
                source_path.to_path_buf(),
                "source BLAKE3 hash changed during copy",
            ));
        }
    }
    let final_metadata = source_file.metadata().map_err(|error| {
        ActionError::io(
            source_path.to_path_buf(),
            "failed to revalidate source metadata",
            error,
        )
    })?;
    let final_fingerprint = Fingerprint::from_open_file(&final_metadata).map_err(|error| {
        ActionError::new(
            ActionErrorKind::SourceChanged,
            source_path.to_path_buf(),
            error.to_string(),
        )
    })?;
    if !final_fingerprint.matches(source) {
        return Err(ActionError::new(
            ActionErrorKind::SourceChanged,
            source_path.to_path_buf(),
            "source metadata changed during copy",
        ));
    }
    validate_existing(source_path, source, true)?;

    preserve_file_metadata(&temporary_file, &temporary.path, source)?;
    temporary_file.sync_all().map_err(|error| {
        ActionError::io(
            temporary.path.clone(),
            "failed to synchronize temporary file",
            error,
        )
    })?;
    Ok(Some(temporary))
}

fn prepare_symlink_copy(
    source_path: &Path,
    source: &Entry,
    destination_parent: &Path,
) -> Result<TemporaryEntry, ActionError> {
    let target = source.symlink_target.as_deref().ok_or_else(|| {
        ActionError::new(
            ActionErrorKind::SourceChanged,
            source_path.to_path_buf(),
            "approved symlink has no target",
        )
    })?;
    for _ in 0..UNIQUE_PATH_ATTEMPTS {
        let path = unique_temporary_path(destination_parent, "copy");
        match create_symlink(source_path, target, &path) {
            Ok(()) => {
                validate_existing(source_path, source, true)?;
                return Ok(TemporaryEntry::new(path, EntryKind::Symlink));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(ActionError::io(
                    path,
                    "failed to create temporary symlink",
                    error,
                ))
            }
        }
    }
    Err(ActionError::new(
        ActionErrorKind::Io,
        destination_parent.to_path_buf(),
        "could not allocate a unique temporary symlink name",
    ))
}

fn prepare_directory_copy(destination_parent: &Path) -> Result<TemporaryEntry, ActionError> {
    for _ in 0..UNIQUE_PATH_ATTEMPTS {
        let path = unique_temporary_path(destination_parent, "copy");
        match fs::create_dir(&path) {
            Ok(()) => return Ok(TemporaryEntry::new(path, EntryKind::Directory)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(ActionError::io(
                    path,
                    "failed to create temporary directory",
                    error,
                ))
            }
        }
    }
    Err(ActionError::new(
        ActionErrorKind::Io,
        destination_parent.to_path_buf(),
        "could not allocate a unique temporary directory name",
    ))
}

fn preserve_file_metadata(
    temporary_file: &File,
    temporary_path: &Path,
    source: &Entry,
) -> Result<(), ActionError> {
    let mut permissions = temporary_file
        .metadata()
        .map_err(|error| {
            ActionError::io(
                temporary_path.to_path_buf(),
                "failed to read temporary permissions",
                error,
            )
        })?
        .permissions();

    #[cfg(unix)]
    if let Some(mode) = source.permissions.unix_mode {
        use std::os::unix::fs::PermissionsExt;
        permissions = fs::Permissions::from_mode(mode);
    }
    #[cfg(not(unix))]
    {
        permissions.set_readonly(source.permissions.readonly);
    }

    temporary_file
        .set_permissions(permissions)
        .map_err(|error| {
            ActionError::io(
                temporary_path.to_path_buf(),
                "failed to preserve portable permissions",
                error,
            )
        })?;
    if let Some(mtime) = source.mtime {
        temporary_file
            .set_times(fs::FileTimes::new().set_modified(mtime))
            .map_err(|error| {
                ActionError::io(
                    temporary_path.to_path_buf(),
                    "failed to preserve modification time",
                    error,
                )
            })?;
    }
    Ok(())
}

fn install_temporary(
    temporary: &mut TemporaryEntry,
    destination: &Path,
    protected: Option<ProtectedDestination>,
    protection: &Protection,
) -> Result<(), ActionError> {
    if let Err(error) = validate_absent(destination) {
        return match protected {
            Some(protected) => Err(rollback_after(protected, destination, error)),
            None => Err(error),
        };
    }

    if let Err(error) = fs::rename(&temporary.path, destination) {
        let install_error = ActionError::io(
            destination.to_path_buf(),
            "failed to rename temporary entry into place",
            error,
        );
        return match protected {
            Some(protected) => Err(rollback_after(protected, destination, install_error)),
            None => Err(install_error),
        };
    }
    temporary.mark_installed();

    if let Some(protected) = protected {
        if let Err(error) = protection.commit_replacement(&protected) {
            if let Err(rename_error) = temporary.take_back(destination) {
                return Err(ActionError::restoration(
                    destination.to_path_buf(),
                    format!(
                        "{error}; new destination could not be moved aside for restoration: {rename_error}"
                    ),
                ));
            }
            return match protection.rollback_replacement(protected) {
                Ok(()) => Err(error),
                Err(restoration) => Err(restoration),
            };
        }
    }

    Ok(())
}

fn rollback_after(
    protected: ProtectedDestination,
    destination: &Path,
    original_error: ActionError,
) -> ActionError {
    match Protection::rollback(protected) {
        Ok(()) => original_error,
        Err(error) => ActionError::restoration(
            destination.to_path_buf(),
            format!(
                "{original_error_message}; {error}",
                original_error_message = original_error.message
            ),
        ),
    }
}

fn delete_entry(
    operation: DeleteOperation,
    cancellation: &ExecutionCancellation,
    protection: &mut Protection,
) -> Result<OperationOutcome, ActionError> {
    if cancellation.is_cancelled() {
        return Ok(OperationOutcome::Cancelled);
    }
    let path = operation.root.join(operation.target.path.as_path());
    validate_existing(&path, &operation.target, false)?;
    if operation.target.kind == EntryKind::Directory {
        ensure_empty_directory(&path)?;
    }
    protection.delete(operation.side, &operation.target, &path)?;
    if let Some(parent) = path.parent() {
        sync_directory_best_effort(parent);
    }
    Ok(OperationOutcome::Completed)
}

struct Protection {
    policy: DeletionPolicy,
    left_base: Option<PathBuf>,
    right_base: Option<PathBuf>,
    left_run: Option<PathBuf>,
    right_run: Option<PathBuf>,
    run_name: String,
}

impl Protection {
    fn new(
        left_root: &Path,
        right_root: &Path,
        safety: &crate::SafetyPolicy,
    ) -> Result<Self, ExecuteError> {
        let (left_base, right_base) = if safety.deletion_policy() == DeletionPolicy::Versioning {
            let left = resolve_backup_path(safety.versioning().left(), left_root)?;
            let right = resolve_backup_path(safety.versioning().right(), right_root)?;
            for backup in [&left, &right] {
                for root in [left_root, right_root] {
                    if paths_overlap(backup, root) {
                        return Err(ExecuteError::OverlappingVersioningPath {
                            backup: backup.clone(),
                            root: root.to_path_buf(),
                        });
                    }
                }
            }
            if left == right {
                return Err(ExecuteError::SharedVersioningPath { path: left });
            }
            (Some(left), Some(right))
        } else {
            (None, None)
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Ok(Self {
            policy: safety.deletion_policy(),
            left_base,
            right_base,
            left_run: None,
            right_run: None,
            run_name: format!(
                "{}-{:09}-{}",
                now.as_secs(),
                now.subsec_nanos(),
                std::process::id()
            ),
        })
    }

    fn protect_replacement(
        &mut self,
        side: ScanSide,
        destination: &Entry,
        destination_path: &Path,
        destination_parent: &Path,
    ) -> Result<ProtectedDestination, ActionError> {
        match self.policy {
            DeletionPolicy::Versioning => {
                let backup = self.backup_path(side, &destination.path)?;
                validate_destination(destination_path, Some(destination))?;
                if destination.kind == EntryKind::Directory && is_real_directory(&backup)? {
                    ensure_empty_directory(destination_path)?;
                    fs::remove_dir(destination_path).map_err(|error| {
                        ActionError::protection(
                            destination_path.to_path_buf(),
                            format!("failed to remove already-versioned empty destination directory: {error}"),
                        )
                    })?;
                    return Ok(ProtectedDestination::Versioned {
                        original: destination_path.to_path_buf(),
                        backup,
                        moved: false,
                    });
                }
                ensure_backup_target_absent(&backup)?;
                fs::rename(destination_path, &backup).map_err(|error| {
                    ActionError::protection(
                        destination_path.to_path_buf(),
                        format!("failed to version replaced destination: {error}"),
                    )
                })?;
                Ok(ProtectedDestination::Versioned {
                    original: destination_path.to_path_buf(),
                    backup,
                    moved: true,
                })
            }
            DeletionPolicy::Trash | DeletionPolicy::Permanent => {
                let directory = create_staging_directory(destination_parent)?;
                let protected = directory.join("payload");
                if let Err(error) = validate_destination(destination_path, Some(destination)) {
                    let _ = fs::remove_dir(&directory);
                    return Err(error);
                }
                fs::rename(destination_path, &protected).map_err(|error| {
                    let _ = fs::remove_dir(&directory);
                    ActionError::protection(
                        destination_path.to_path_buf(),
                        format!("failed to stage replaced destination: {error}"),
                    )
                })?;
                Ok(ProtectedDestination::Staged {
                    original: destination_path.to_path_buf(),
                    directory,
                    protected,
                    kind: destination.kind,
                })
            }
        }
    }

    fn commit_replacement(&self, protected: &ProtectedDestination) -> Result<(), ActionError> {
        match protected {
            ProtectedDestination::Versioned { .. } => {
                debug_assert_eq!(self.policy, DeletionPolicy::Versioning);
                Ok(())
            }
            ProtectedDestination::Staged {
                directory,
                protected,
                kind,
                ..
            } => {
                match self.policy {
                    DeletionPolicy::Trash => trash::delete(protected).map_err(|error| {
                        ActionError::protection(
                            protected.to_path_buf(),
                            format!("failed to move replaced destination to trash: {error}"),
                        )
                    })?,
                    DeletionPolicy::Permanent => {
                        remove_entry(protected, *kind).map_err(|error| {
                            ActionError::protection(
                                protected.to_path_buf(),
                                format!(
                                    "failed to permanently delete replaced destination: {error}"
                                ),
                            )
                        })?
                    }
                    DeletionPolicy::Versioning => {
                        unreachable!("versioned replacements have no staged commit")
                    }
                }
                let _ = fs::remove_dir(directory);
                Ok(())
            }
        }
    }

    fn rollback_replacement(&self, protected: ProtectedDestination) -> Result<(), ActionError> {
        let original = protected.original().to_path_buf();
        Self::rollback(protected).map_err(|error| ActionError::restoration(original, error))
    }

    fn rollback(protected: ProtectedDestination) -> Result<(), String> {
        let (original, protected, directory, moved) = match protected {
            ProtectedDestination::Versioned {
                original,
                backup,
                moved,
            } => (original, backup, None, moved),
            ProtectedDestination::Staged {
                original,
                directory,
                protected,
                ..
            } => (original, protected, Some(directory), true),
        };
        match fs::symlink_metadata(&original) {
            Ok(_) => {
                return Err(format!(
                "cannot restore old destination because '{}' now exists; old data remains at '{}'",
                original.display(),
                protected.display()
            ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect original destination '{}': {error}; old data remains at '{}'",
                    original.display(),
                    protected.display()
                ))
            }
        }
        let restoration = if moved {
            fs::rename(&protected, &original)
        } else {
            fs::create_dir(&original)
        };
        restoration.map_err(|error| {
            format!(
                "failed to restore old destination to '{}': {error}; old data remains at '{}'",
                original.display(),
                protected.display()
            )
        })?;
        if let Some(directory) = directory {
            let _ = fs::remove_dir(directory);
        }
        Ok(())
    }

    fn delete(&mut self, side: ScanSide, target: &Entry, path: &Path) -> Result<(), ActionError> {
        match self.policy {
            DeletionPolicy::Versioning => {
                let backup = self.backup_path(side, &target.path)?;
                if target.kind == EntryKind::Directory && is_real_directory(&backup)? {
                    validate_delete_target(target, path)?;
                    return fs::remove_dir(path).map_err(|error| {
                        ActionError::protection(
                            path.to_path_buf(),
                            format!("failed to remove already-versioned empty directory: {error}"),
                        )
                    });
                }
                ensure_backup_target_absent(&backup)?;
                validate_delete_target(target, path)?;
                fs::rename(path, &backup).map_err(|error| {
                    ActionError::protection(
                        path.to_path_buf(),
                        format!("failed to version deletion target: {error}"),
                    )
                })
            }
            DeletionPolicy::Trash => {
                validate_delete_target(target, path)?;
                trash::delete(path).map_err(|error| {
                    ActionError::protection(
                        path.to_path_buf(),
                        format!("failed to move deletion target to trash: {error}"),
                    )
                })
            }
            DeletionPolicy::Permanent => {
                validate_delete_target(target, path)?;
                remove_entry(path, target.kind).map_err(|error| {
                    ActionError::protection(
                        path.to_path_buf(),
                        format!("permanent deletion failed: {error}"),
                    )
                })
            }
        }
    }

    fn backup_path(
        &mut self,
        side: ScanSide,
        relative: &RelativePath,
    ) -> Result<PathBuf, ActionError> {
        let run = self.run_directory(side)?;
        let backup = run.join(relative.as_path());
        if let Some(parent) = backup.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                ActionError::protection(
                    parent.to_path_buf(),
                    format!("failed to create versioning directory: {error}"),
                )
            })?;
        }
        Ok(backup)
    }

    fn run_directory(&mut self, side: ScanSide) -> Result<PathBuf, ActionError> {
        let cached = match side {
            ScanSide::Left => &self.left_run,
            ScanSide::Right => &self.right_run,
        };
        if let Some(run) = cached {
            return Ok(run.clone());
        }
        let base = match side {
            ScanSide::Left => self.left_base.as_ref(),
            ScanSide::Right => self.right_base.as_ref(),
        }
        .expect("versioning base exists for versioning policy")
        .clone();
        fs::create_dir_all(&base).map_err(|error| {
            ActionError::protection(
                base.clone(),
                format!("failed to create versioning root: {error}"),
            )
        })?;

        for attempt in 0..UNIQUE_PATH_ATTEMPTS {
            let name = if attempt == 0 {
                self.run_name.clone()
            } else {
                format!("{}-{attempt}", self.run_name)
            };
            let run = base.join(name);
            match fs::create_dir(&run) {
                Ok(()) => {
                    match side {
                        ScanSide::Left => self.left_run = Some(run.clone()),
                        ScanSide::Right => self.right_run = Some(run.clone()),
                    }
                    return Ok(run);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(ActionError::protection(
                        run,
                        format!("failed to create per-run versioning directory: {error}"),
                    ))
                }
            }
        }
        Err(ActionError::protection(
            base,
            "could not allocate a unique per-run versioning directory",
        ))
    }
}

enum ProtectedDestination {
    Versioned {
        original: PathBuf,
        backup: PathBuf,
        moved: bool,
    },
    Staged {
        original: PathBuf,
        directory: PathBuf,
        protected: PathBuf,
        kind: EntryKind,
    },
}

impl ProtectedDestination {
    fn original(&self) -> &Path {
        match self {
            Self::Versioned { original, .. } | Self::Staged { original, .. } => original,
        }
    }
}

fn validate_delete_target(target: &Entry, path: &Path) -> Result<(), ActionError> {
    validate_existing(path, target, false)?;
    if target.kind == EntryKind::Directory {
        ensure_empty_directory(path)?;
    }
    Ok(())
}

fn is_real_directory(path: &Path) -> Result<bool, ActionError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_dir() && !metadata.file_type().is_symlink()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ActionError::protection(
            path.to_path_buf(),
            format!("failed to inspect versioning destination: {error}"),
        )),
    }
}

fn ensure_backup_target_absent(path: &Path) -> Result<(), ActionError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(ActionError::protection(
            path.to_path_buf(),
            "versioning destination already exists; existing backup data was not overwritten",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ActionError::protection(
            path.to_path_buf(),
            format!("failed to inspect versioning destination: {error}"),
        )),
    }
}

fn create_staging_directory(parent: &Path) -> Result<PathBuf, ActionError> {
    for _ in 0..UNIQUE_PATH_ATTEMPTS {
        let path = unique_temporary_path(parent, "protect");
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(ActionError::protection(
                    path,
                    format!("failed to create replacement staging directory: {error}"),
                ))
            }
        }
    }
    Err(ActionError::protection(
        parent.to_path_buf(),
        "could not allocate a unique replacement staging directory",
    ))
}

fn ensure_parent_directories(root: &Path, relative: &Path) -> Result<(), ActionError> {
    let Some(parent) = relative.parent() else {
        return Ok(());
    };
    let mut current = root.to_path_buf();
    for component in parent.components() {
        let std::path::Component::Normal(component) = component else {
            continue;
        };
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {
            }
            Ok(_) => {
                return Err(ActionError::new(
                    ActionErrorKind::DestinationChanged,
                    current,
                    "a required destination parent is not a real directory",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|error| {
                    ActionError::io(
                        current.clone(),
                        "failed to create required destination parent",
                        error,
                    )
                })?;
            }
            Err(error) => {
                return Err(ActionError::io(
                    current,
                    "failed to inspect required destination parent",
                    error,
                ))
            }
        }
    }
    Ok(())
}

fn create_temporary_file(parent: &Path) -> Result<(TemporaryEntry, File), ActionError> {
    for _ in 0..UNIQUE_PATH_ATTEMPTS {
        let path = unique_temporary_path(parent, "copy");
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((TemporaryEntry::new(path, EntryKind::File), file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(ActionError::io(
                    path,
                    "failed to create a unique temporary file",
                    error,
                ))
            }
        }
    }
    Err(ActionError::new(
        ActionErrorKind::Io,
        parent.to_path_buf(),
        "could not allocate a unique temporary file name",
    ))
}

fn unique_temporary_path(parent: &Path, purpose: &str) -> PathBuf {
    let counter = TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = OsString::from(format!(
        ".litefilesync-{purpose}-{}-{counter}.tmp",
        std::process::id()
    ));
    parent.join(name)
}

fn remove_entry(path: &Path, kind: EntryKind) -> io::Result<()> {
    match kind {
        EntryKind::File => fs::remove_file(path),
        EntryKind::Directory => fs::remove_dir(path),
        EntryKind::Symlink => remove_symlink(path),
    }
}

#[cfg(unix)]
fn remove_symlink(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

#[cfg(windows)]
fn remove_symlink(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink_dir() {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(unix)]
fn create_symlink(_source: &Path, target: &Path, destination: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, destination)
}

#[cfg(windows)]
fn create_symlink(source: &Path, target: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink_dir() {
        std::os::windows::fs::symlink_dir(target, destination)
    } else {
        std::os::windows::fs::symlink_file(target, destination)
    }
}

/// Directory synchronization is best effort because portable directory handles
/// are not available on every supported platform. The entry rename itself has
/// already completed before this function is called.
fn sync_directory_best_effort(path: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn resolve_backup_path(configured: Option<&Path>, root: &Path) -> Result<PathBuf, ExecuteError> {
    let path = match configured {
        Some(path) => path.to_path_buf(),
        None => {
            let name = root
                .file_name()
                .ok_or_else(|| ExecuteError::InvalidVersioningRoot {
                    root: root.to_path_buf(),
                })?;
            let mut backup_name = OsString::from(name);
            backup_name.push(".litefilesync-backup");
            root.parent()
                .ok_or_else(|| ExecuteError::InvalidVersioningRoot {
                    root: root.to_path_buf(),
                })?
                .join(backup_name)
        }
    };
    resolve_existing_ancestor(&path)
}

fn resolve_existing_ancestor(path: &Path) -> Result<PathBuf, ExecuteError> {
    let mut cursor = path.to_path_buf();
    let mut suffix = Vec::<OsString>::new();
    loop {
        match fs::canonicalize(&cursor) {
            Ok(mut resolved) => {
                for component in suffix.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = cursor.file_name().map(OsStr::to_os_string).ok_or_else(|| {
                    ExecuteError::VersioningPath {
                        path: path.to_path_buf(),
                        source: error,
                    }
                })?;
                suffix.push(name);
                cursor = cursor
                    .parent()
                    .ok_or_else(|| ExecuteError::VersioningPath {
                        path: path.to_path_buf(),
                        source: io::Error::new(
                            io::ErrorKind::NotFound,
                            "versioning path has no existing ancestor",
                        ),
                    })?
                    .to_path_buf();
            }
            Err(source) => {
                return Err(ExecuteError::VersioningPath {
                    path: path.to_path_buf(),
                    source,
                })
            }
        }
    }
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protection(policy: DeletionPolicy) -> Protection {
        Protection {
            policy,
            left_base: None,
            right_base: None,
            left_run: None,
            right_run: None,
            run_name: String::from("test-run"),
        }
    }

    fn snapshot_entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: RelativePath::new(path).unwrap(),
            kind,
            size: 0,
            mtime: None,
            symlink_target: None,
            content_hash: None,
            permissions: PortablePermissions::default(),
        }
    }

    #[test]
    fn execution_index_resolves_ancestors_and_blocks_structural_descendants() {
        let comparison = crate::Comparison {
            left_root: PathBuf::from("left"),
            right_root: PathBuf::from("right"),
            options: crate::CompareOptions::default(),
            differences: vec![
                Diff::Equal {
                    left: snapshot_entry("Dir", EntryKind::Directory),
                    right: snapshot_entry("dir", EntryKind::Directory),
                },
                Diff::LeftOnly {
                    left: snapshot_entry("Dir/new", EntryKind::File),
                },
                Diff::RightOnly {
                    right: snapshot_entry("dir/existing", EntryKind::File),
                },
            ],
            issues: Vec::new(),
        };
        let plan = crate::Plan::automatic(comparison, crate::Mode::Mirror, Default::default())
            .unwrap()
            .approve()
            .unwrap();
        let index = ExecutionIndex::new(&plan);
        assert_eq!(
            index.copy_destination(&plan.comparison().differences[1], Action::CopyToRight),
            PathBuf::from("dir/new")
        );
        assert_eq!(
            index.copy_destination(&plan.comparison().differences[2], Action::CopyToLeft),
            PathBuf::from("Dir/existing")
        );

        let comparison = crate::Comparison {
            left_root: PathBuf::from("left"),
            right_root: PathBuf::from("right"),
            options: crate::CompareOptions::default(),
            differences: vec![
                Diff::StructuralConflict {
                    left: vec![snapshot_entry("Dir", EntryKind::Directory)],
                    right: vec![snapshot_entry("dir", EntryKind::Directory)],
                    reason: crate::StructuralConflictReason::AmbiguousCase,
                },
                Diff::LeftOnly {
                    left: snapshot_entry("Dir/new", EntryKind::File),
                },
                Diff::RightOnly {
                    right: snapshot_entry("dir/old", EntryKind::File),
                },
            ],
            issues: Vec::new(),
        };
        let plan = crate::Plan::automatic(comparison, crate::Mode::Mirror, Default::default())
            .unwrap()
            .approve()
            .unwrap();
        let index = ExecutionIndex::new(&plan);
        let copy_error = index
            .validate_copy(
                &plan.comparison().differences[1],
                Action::CopyToRight,
                Path::new("Dir/new"),
                Path::new("left"),
                Path::new("right"),
            )
            .unwrap_err();
        assert_eq!(copy_error.kind, ActionErrorKind::StructuralConflict);
        let delete_error = index
            .validate_delete(
                plan.comparison().differences[2].right().unwrap(),
                ScanSide::Right,
                Path::new("left"),
                Path::new("right"),
            )
            .unwrap_err();
        assert_eq!(delete_error.kind, ActionErrorKind::StructuralConflict);
    }

    #[test]
    fn cancellation_during_copy_removes_only_the_owned_temporary_file() {
        let temporary = tempfile::tempdir().unwrap();
        let source_root = temporary.path().join("source");
        let destination = temporary.path().join("destination");
        fs::create_dir(&source_root).unwrap();
        fs::create_dir(&destination).unwrap();
        let source_path = source_root.join("file");
        fs::write(&source_path, vec![b'x'; COPY_BUFFER_SIZE * 3]).unwrap();
        let entry = crate::scan(&source_root).unwrap().entries.remove(0);
        let preexisting = destination.join(".litefilesync-copy-old.tmp");
        fs::write(&preexisting, b"keep").unwrap();
        let cancellation = ExecutionCancellation::new();
        let cancel_from_observer = cancellation.clone();
        let mut observer = move |_| cancel_from_observer.cancel();

        let result = prepare_file_copy(
            &source_path,
            &entry,
            &destination,
            &cancellation,
            Some(&mut observer),
        );
        assert!(matches!(result, Ok(None)));
        assert_eq!(fs::read(&preexisting).unwrap(), b"keep");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn same_size_same_mtime_copy_race_is_caught_by_hash_and_preserves_old_data() {
        let temporary = tempfile::tempdir().unwrap();
        let source_root = temporary.path().join("source");
        let destination = temporary.path().join("destination");
        fs::create_dir(&source_root).unwrap();
        fs::create_dir(&destination).unwrap();
        let source_path = source_root.join("file");
        let original = vec![b'a'; COPY_BUFFER_SIZE * 2];
        fs::write(&source_path, &original).unwrap();
        let mut entry = crate::scan(&source_root).unwrap().entries.remove(0);
        entry.content_hash = Some(blake3::hash(&original));
        let old_destination = destination.join("file");
        fs::write(&old_destination, b"old destination").unwrap();
        let replacement = vec![b'b'; COPY_BUFFER_SIZE * 2];
        let source_for_observer = source_path.clone();
        let mtime = entry.mtime.unwrap();
        let mut changed = false;
        let mut observer = move |_| {
            if !changed {
                fs::write(&source_for_observer, &replacement).unwrap();
                fs::set_times(
                    &source_for_observer,
                    fs::FileTimes::new().set_modified(mtime),
                )
                .unwrap();
                changed = true;
            }
        };

        let result = prepare_file_copy(
            &source_path,
            &entry,
            &destination,
            &ExecutionCancellation::new(),
            Some(&mut observer),
        );
        assert_eq!(result.err().unwrap().kind, ActionErrorKind::SourceChanged);
        assert_eq!(fs::read(&old_destination).unwrap(), b"old destination");
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    }

    #[test]
    fn failed_final_rename_restores_a_versioned_destination() {
        let temporary = tempfile::tempdir().unwrap();
        let original = temporary.path().join("right/file");
        let backup = temporary.path().join("backup/file");
        fs::create_dir_all(original.parent().unwrap()).unwrap();
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::write(&backup, b"old").unwrap();
        let missing_temporary = temporary.path().join("right/missing-temp");
        let mut temporary_entry = TemporaryEntry::new(missing_temporary, EntryKind::File);
        let protected = ProtectedDestination::Versioned {
            original: original.clone(),
            backup,
            moved: true,
        };

        let error = install_temporary(
            &mut temporary_entry,
            &original,
            Some(protected),
            &protection(DeletionPolicy::Versioning),
        )
        .unwrap_err();
        assert_eq!(error.kind, ActionErrorKind::Io);
        assert!(!error.severe);
        assert_eq!(fs::read(original).unwrap(), b"old");
    }

    #[test]
    fn severe_restoration_failure_identifies_the_remaining_backup() {
        let temporary = tempfile::tempdir().unwrap();
        let original = temporary.path().join("missing-parent/file");
        let backup = temporary.path().join("backup/file");
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::write(&backup, b"old").unwrap();
        let protected = ProtectedDestination::Versioned {
            original: original.clone(),
            backup: backup.clone(),
            moved: true,
        };
        let error = protection(DeletionPolicy::Versioning)
            .rollback_replacement(protected)
            .unwrap_err();
        assert!(error.severe);
        assert_eq!(error.kind, ActionErrorKind::Restoration);
        assert!(error.message.contains("backup"));
        assert_eq!(fs::read(backup).unwrap(), b"old");
    }

    #[test]
    fn failed_permanent_commit_rolls_back_the_new_destination() {
        let temporary = tempfile::tempdir().unwrap();
        let destination = temporary.path().join("right/file");
        let new_temporary = temporary.path().join("right/new-temp");
        let staging = temporary.path().join("right/staging");
        let old = staging.join("payload");
        fs::create_dir(destination.parent().unwrap()).unwrap();
        fs::create_dir(&staging).unwrap();
        fs::create_dir(&old).unwrap();
        fs::write(old.join("unexpected-child"), b"keep old directory").unwrap();
        fs::write(&new_temporary, b"new").unwrap();
        let mut temporary_entry = TemporaryEntry::new(new_temporary, EntryKind::File);
        let protected = ProtectedDestination::Staged {
            original: destination.clone(),
            directory: staging,
            protected: old.clone(),
            kind: EntryKind::Directory,
        };

        let error = install_temporary(
            &mut temporary_entry,
            &destination,
            Some(protected),
            &protection(DeletionPolicy::Permanent),
        )
        .unwrap_err();
        assert_eq!(error.kind, ActionErrorKind::Protection);
        assert!(!error.severe);
        drop(temporary_entry);
        assert!(destination.is_dir());
        assert_eq!(
            fs::read(destination.join("unexpected-child")).unwrap(),
            b"keep old directory"
        );
        assert_eq!(
            fs::read_dir(destination.parent().unwrap()).unwrap().count(),
            1
        );
    }
}
