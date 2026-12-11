use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::vec::IntoIter;

use crate::case::{resolve_case_matching, CaseKey, CaseMatching};
use crate::{
    CaseSensitivity, Entry, EntryKind, Error, IssueSeverity, RelativePath, Scan, ScanCancellation,
    ScanIssue, ScanIssueKind,
};

/// Options that control file comparison.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompareOptions {
    /// The inclusive modification-time difference tolerated for equal files.
    pub mtime_tolerance: Duration,
    /// Whether paired regular files are compared by streamed BLAKE3 content hashes.
    pub hash: bool,
    /// How relative paths are associated across the two roots.
    pub case_sensitivity: CaseSensitivity,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            mtime_tolerance: Duration::from_secs(2),
            hash: false,
            case_sensitivity: CaseSensitivity::Auto,
        }
    }
}

/// Why two entries at the same relative path conflict.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ConflictReason {
    /// The entries have different filesystem kinds.
    TypeMismatch,
    /// Metadata required for a safe comparison was not available.
    AmbiguousMetadata,
    /// File content differs while modification times are within tolerance.
    ContentWithinTolerance,
    /// Symlinks point to different targets.
    SymlinkTargetMismatch,
}

/// Why a group of entries cannot be associated safely by case.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StructuralConflictReason {
    /// More than one entry on a side shares the same case-insensitive path key.
    CaseCollision,
    /// Automatic detection is unavailable for a case-only path association.
    AmbiguousCase,
}

/// A compared entry from the union of the left and right scans.
///
/// Both snapshots are retained for paired entries so later planning and
/// execution can use their original metadata without rescanning.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Diff {
    LeftOnly {
        left: Entry,
    },
    RightOnly {
        right: Entry,
    },
    NewerLeft {
        left: Entry,
        right: Entry,
    },
    NewerRight {
        left: Entry,
        right: Entry,
    },
    Equal {
        left: Entry,
        right: Entry,
    },
    Conflict {
        left: Entry,
        right: Entry,
        reason: ConflictReason,
    },
    /// Entries that cannot be paired safely under the selected case policy.
    /// All original snapshots remain available, including multi-entry collisions.
    StructuralConflict {
        left: Vec<Entry>,
        right: Vec<Entry>,
        reason: StructuralConflictReason,
    },
}

impl Diff {
    /// Returns the relative path identifying this row.
    ///
    /// For a structural conflict this is the first sorted left path, or the
    /// first sorted right path when no left entries exist.
    pub fn path(&self) -> &RelativePath {
        match self {
            Self::LeftOnly { left } => &left.path,
            Self::RightOnly { right } => &right.path,
            Self::NewerLeft { left, .. }
            | Self::NewerRight { left, .. }
            | Self::Equal { left, .. }
            | Self::Conflict { left, .. } => &left.path,
            Self::StructuralConflict { left, right, .. } => {
                let entry = left.first().unwrap_or_else(|| {
                    right.first().expect("structural conflicts cannot be empty")
                });
                &entry.path
            }
        }
    }

    /// Returns every left snapshot retained by this row.
    pub fn left_entries(&self) -> &[Entry] {
        match self {
            Self::LeftOnly { left }
            | Self::NewerLeft { left, .. }
            | Self::NewerRight { left, .. }
            | Self::Equal { left, .. }
            | Self::Conflict { left, .. } => std::slice::from_ref(left),
            Self::RightOnly { .. } => &[],
            Self::StructuralConflict { left, .. } => left,
        }
    }

    /// Returns every right snapshot retained by this row.
    pub fn right_entries(&self) -> &[Entry] {
        match self {
            Self::RightOnly { right }
            | Self::NewerLeft { right, .. }
            | Self::NewerRight { right, .. }
            | Self::Equal { right, .. }
            | Self::Conflict { right, .. } => std::slice::from_ref(right),
            Self::LeftOnly { .. } => &[],
            Self::StructuralConflict { right, .. } => right,
        }
    }

    /// Returns the first left snapshot, if the entry exists on the left.
    pub fn left(&self) -> Option<&Entry> {
        self.left_entries().first()
    }

    /// Returns the first right snapshot, if the entry exists on the right.
    pub fn right(&self) -> Option<&Entry> {
        self.right_entries().first()
    }

    /// Returns the reason when this difference is an ordinary paired conflict.
    pub fn conflict_reason(&self) -> Option<ConflictReason> {
        match self {
            Self::Conflict { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    /// Returns the reason when this difference is a structural case conflict.
    pub fn structural_conflict_reason(&self) -> Option<StructuralConflictReason> {
        match self {
            Self::StructuralConflict { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    pub fn is_equal(&self) -> bool {
        matches!(self, Self::Equal { .. })
    }

    pub fn is_structural_conflict(&self) -> bool {
        matches!(self, Self::StructuralConflict { .. })
    }
}

/// Identifies the side that produced a comparison issue.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ScanSide {
    Left,
    Right,
}

/// A scan or hash issue retained with its originating side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComparisonIssue {
    pub side: ScanSide,
    pub issue: ScanIssue,
}

impl ComparisonIssue {
    /// Returns the relative path associated with the issue.
    pub fn path(&self) -> &RelativePath {
        &self.issue.path
    }

    /// Returns whether this issue makes comparison structurally incomplete.
    pub fn is_structural(&self) -> bool {
        self.issue.is_structural()
    }
}

/// The owned result of comparing two scans.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Comparison {
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    pub options: CompareOptions,
    /// Every row in the path union, ordered by relative path.
    pub differences: Vec<Diff>,
    /// All scan and hash issues, including their originating side.
    pub issues: Vec<ComparisonIssue>,
}

impl Comparison {
    /// Returns whether scanning or hashing produced an issue that must block planning.
    pub fn has_structural_issues(&self) -> bool {
        self.issues.iter().any(ComparisonIssue::is_structural)
    }
}

/// Compares two scans with the default two-second mtime tolerance.
pub fn compare(left: &Scan, right: &Scan) -> Comparison {
    compare_with_options(left, right, &CompareOptions::default())
}

/// Produces a deterministically ordered union of two scans without filesystem writes.
///
/// Scan and hash issues do not prevent comparison output from being produced.
/// They are retained in the result so callers can block subsequent planning when
/// needed. With hashing enabled, every paired regular file is read through a
/// fixed-size buffer and its resulting hash is stored in the entry snapshot.
pub fn compare_with_options(left: &Scan, right: &Scan, options: &CompareOptions) -> Comparison {
    compare_impl(left, right, options, None)
        .unwrap_or_else(|_| unreachable!("comparison without cancellation cannot be cancelled"))
}

/// Compares two scans and observes cooperative cancellation between rows and
/// during streamed hashing. Cancellation is not turned into a structural issue.
pub fn compare_with_options_cancellable(
    left: &Scan,
    right: &Scan,
    options: &CompareOptions,
    cancellation: &ScanCancellation,
) -> Result<Comparison, Error> {
    compare_impl(left, right, options, Some(cancellation))
}

fn compare_impl(
    left: &Scan,
    right: &Scan,
    options: &CompareOptions,
    cancellation: Option<&ScanCancellation>,
) -> Result<Comparison, Error> {
    check_cancellation(cancellation)?;
    let mut left_entries = left.entries.clone();
    let mut right_entries = right.entries.clone();
    left_entries.sort_by(|left, right| left.path.cmp(&right.path));
    right_entries.sort_by(|left, right| left.path.cmp(&right.path));

    let mut issues = left
        .issues
        .iter()
        .cloned()
        .map(|issue| ComparisonIssue {
            side: ScanSide::Left,
            issue,
        })
        .chain(right.issues.iter().cloned().map(|issue| ComparisonIssue {
            side: ScanSide::Right,
            issue,
        }))
        .collect::<Vec<_>>();

    let matching = resolve_case_matching(options.case_sensitivity, &left.root, &right.root);
    check_cancellation(cancellation)?;
    let context = CompareContext {
        left_root: &left.root,
        right_root: &right.root,
        options,
        cancellation,
    };
    let differences = match matching {
        CaseMatching::Sensitive => compare_entries(
            left_entries.into_iter().peekable(),
            right_entries.into_iter().peekable(),
            &context,
            &mut issues,
        )?,
        CaseMatching::Insensitive | CaseMatching::Unknown => {
            compare_case_entries(left_entries, right_entries, matching, &context, &mut issues)?
        }
    };

    issues.sort_by(|left, right| {
        left.issue
            .path
            .cmp(&right.issue.path)
            .then_with(|| left.side.cmp(&right.side))
    });
    check_cancellation(cancellation)?;

    Ok(Comparison {
        left_root: left.root.clone(),
        right_root: right.root.clone(),
        options: options.clone(),
        differences,
        issues,
    })
}

fn check_cancellation(cancellation: Option<&ScanCancellation>) -> Result<(), Error> {
    if cancellation.is_some_and(ScanCancellation::is_cancelled) {
        Err(Error::ComparisonCancelled)
    } else {
        Ok(())
    }
}

struct CompareContext<'a> {
    left_root: &'a Path,
    right_root: &'a Path,
    options: &'a CompareOptions,
    cancellation: Option<&'a ScanCancellation>,
}

fn compare_entries(
    mut left: Peekable<IntoIter<Entry>>,
    mut right: Peekable<IntoIter<Entry>>,
    context: &CompareContext<'_>,
    issues: &mut Vec<ComparisonIssue>,
) -> Result<Vec<Diff>, Error> {
    let capacity = left.size_hint().0.max(right.size_hint().0);
    let mut differences = Vec::with_capacity(capacity);

    loop {
        check_cancellation(context.cancellation)?;
        let ordering = match (left.peek(), right.peek()) {
            (Some(left), Some(right)) => left.path.cmp(&right.path),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };

        match ordering {
            Ordering::Less => {
                let left = left.next().expect("peeked left entry must exist");
                differences.push(Diff::LeftOnly { left });
            }
            Ordering::Greater => {
                let right = right.next().expect("peeked right entry must exist");
                differences.push(Diff::RightOnly { right });
            }
            Ordering::Equal => {
                let left = left.next().expect("peeked left entry must exist");
                let right = right.next().expect("peeked right entry must exist");
                differences.push(compare_paired(left, right, context, issues)?);
            }
        }
    }

    Ok(differences)
}

#[derive(Default)]
struct CaseGroup {
    left: Vec<Entry>,
    right: Vec<Entry>,
}

fn compare_case_entries(
    left: Vec<Entry>,
    right: Vec<Entry>,
    matching: CaseMatching,
    context: &CompareContext<'_>,
    issues: &mut Vec<ComparisonIssue>,
) -> Result<Vec<Diff>, Error> {
    let mut groups = BTreeMap::<CaseKey, CaseGroup>::new();
    for entry in left {
        check_cancellation(context.cancellation)?;
        groups
            .entry(CaseKey::new(&entry.path))
            .or_default()
            .left
            .push(entry);
    }
    for entry in right {
        check_cancellation(context.cancellation)?;
        groups
            .entry(CaseKey::new(&entry.path))
            .or_default()
            .right
            .push(entry);
    }

    let mut differences = Vec::with_capacity(groups.len());
    for (_, mut group) in groups {
        check_cancellation(context.cancellation)?;
        group.left.sort_by(|left, right| left.path.cmp(&right.path));
        group
            .right
            .sort_by(|left, right| left.path.cmp(&right.path));

        let difference = match (group.left.len(), group.right.len()) {
            (1, 0) => Diff::LeftOnly {
                left: group.left.pop().expect("one left entry must exist"),
            },
            (0, 1) => Diff::RightOnly {
                right: group.right.pop().expect("one right entry must exist"),
            },
            (1, 1)
                if matching == CaseMatching::Unknown
                    && group.left[0].path != group.right[0].path =>
            {
                Diff::StructuralConflict {
                    left: group.left,
                    right: group.right,
                    reason: StructuralConflictReason::AmbiguousCase,
                }
            }
            (1, 1) => {
                let left = group.left.pop().expect("one left entry must exist");
                let right = group.right.pop().expect("one right entry must exist");
                compare_paired(left, right, context, issues)?
            }
            _ => Diff::StructuralConflict {
                left: group.left,
                right: group.right,
                reason: StructuralConflictReason::CaseCollision,
            },
        };
        differences.push(difference);
    }

    differences.sort_by(|left, right| left.path().cmp(right.path()));
    Ok(differences)
}

fn compare_paired(
    mut left: Entry,
    mut right: Entry,
    context: &CompareContext<'_>,
    issues: &mut Vec<ComparisonIssue>,
) -> Result<Diff, Error> {
    if context.options.hash && left.kind == EntryKind::File && right.kind == EntryKind::File {
        hash_entry(
            context.left_root,
            &mut left,
            ScanSide::Left,
            issues,
            context.cancellation,
        )?;
        hash_entry(
            context.right_root,
            &mut right,
            ScanSide::Right,
            issues,
            context.cancellation,
        )?;
    }

    Ok(compare_pair(left, right, context.options))
}

fn hash_entry(
    root: &Path,
    entry: &mut Entry,
    side: ScanSide,
    issues: &mut Vec<ComparisonIssue>,
    cancellation: Option<&ScanCancellation>,
) -> Result<(), Error> {
    let path = root.join(entry.path.as_path());

    match hash_file(&path, cancellation) {
        Ok(hash) => {
            entry.content_hash = Some(hash);
            Ok(())
        }
        Err(Error::ComparisonCancelled) => Err(Error::ComparisonCancelled),
        Err(error) => {
            entry.content_hash = None;
            issues.push(ComparisonIssue {
                side,
                issue: ScanIssue::new(
                    entry.path.clone(),
                    IssueSeverity::Error,
                    ScanIssueKind::Read,
                    format!("BLAKE3 hashing failed: {error}"),
                ),
            });
            Ok(())
        }
    }
}

fn hash_file(path: &Path, cancellation: Option<&ScanCancellation>) -> Result<blake3::Hash, Error> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "entry is no longer a regular file",
        )
        .into());
    }

    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];

    loop {
        check_cancellation(cancellation)?;
        match file.read(&mut buffer) {
            Ok(0) => return Ok(hasher.finalize()),
            Ok(read) => {
                hasher.update(&buffer[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
}

fn compare_pair(left: Entry, right: Entry, options: &CompareOptions) -> Diff {
    if left.kind != right.kind {
        return conflict(left, right, ConflictReason::TypeMismatch);
    }

    match left.kind {
        EntryKind::Directory => Diff::Equal { left, right },
        EntryKind::Symlink => compare_symlinks(left, right),
        EntryKind::File => compare_files(left, right, options),
    }
}

fn compare_symlinks(left: Entry, right: Entry) -> Diff {
    match (&left.symlink_target, &right.symlink_target) {
        (Some(left_target), Some(right_target)) if left_target == right_target => {
            Diff::Equal { left, right }
        }
        (Some(_), Some(_)) => conflict(left, right, ConflictReason::SymlinkTargetMismatch),
        _ => conflict(left, right, ConflictReason::AmbiguousMetadata),
    }
}

fn compare_files(left: Entry, right: Entry, options: &CompareOptions) -> Diff {
    if options.hash {
        match (left.content_hash, right.content_hash) {
            (Some(left_hash), Some(right_hash)) if left_hash == right_hash => {
                return Diff::Equal { left, right };
            }
            (Some(_), Some(_)) => {}
            _ => return conflict(left, right, ConflictReason::AmbiguousMetadata),
        }
    }

    let (Some(left_mtime), Some(right_mtime)) = (left.mtime, right.mtime) else {
        return conflict(left, right, ConflictReason::AmbiguousMetadata);
    };

    match compare_mtimes(left_mtime, right_mtime, options.mtime_tolerance) {
        MtimeComparison::LeftNewer => Diff::NewerLeft { left, right },
        MtimeComparison::RightNewer => Diff::NewerRight { left, right },
        MtimeComparison::WithinTolerance if !options.hash && left.size == right.size => {
            Diff::Equal { left, right }
        }
        MtimeComparison::WithinTolerance => {
            conflict(left, right, ConflictReason::ContentWithinTolerance)
        }
    }
}

fn conflict(left: Entry, right: Entry, reason: ConflictReason) -> Diff {
    Diff::Conflict {
        left,
        right,
        reason,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MtimeComparison {
    LeftNewer,
    RightNewer,
    WithinTolerance,
}

fn compare_mtimes(left: SystemTime, right: SystemTime, tolerance: Duration) -> MtimeComparison {
    match left.duration_since(right) {
        Ok(difference) if difference > tolerance => MtimeComparison::LeftNewer,
        Ok(_) => MtimeComparison::WithinTolerance,
        Err(error) if error.duration() > tolerance => MtimeComparison::RightNewer,
        Err(_) => MtimeComparison::WithinTolerance,
    }
}
