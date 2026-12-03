use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, Read};
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::vec::IntoIter;

use crate::{Entry, EntryKind, IssueSeverity, RelativePath, Scan, ScanIssue, ScanIssueKind};

/// Options that control file comparison.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompareOptions {
    /// The inclusive modification-time difference tolerated for equal files.
    pub mtime_tolerance: Duration,
    /// Whether paired regular files are compared by streamed BLAKE3 content hashes.
    pub hash: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            mtime_tolerance: Duration::from_secs(2),
            hash: false,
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
}

impl Diff {
    /// Returns the relative path identifying this row.
    pub fn path(&self) -> &RelativePath {
        match self {
            Self::LeftOnly { left } => &left.path,
            Self::RightOnly { right } => &right.path,
            Self::NewerLeft { left, .. }
            | Self::NewerRight { left, .. }
            | Self::Equal { left, .. }
            | Self::Conflict { left, .. } => &left.path,
        }
    }

    /// Returns the left snapshot, if the entry exists on the left.
    pub fn left(&self) -> Option<&Entry> {
        match self {
            Self::LeftOnly { left }
            | Self::NewerLeft { left, .. }
            | Self::NewerRight { left, .. }
            | Self::Equal { left, .. }
            | Self::Conflict { left, .. } => Some(left),
            Self::RightOnly { .. } => None,
        }
    }

    /// Returns the right snapshot, if the entry exists on the right.
    pub fn right(&self) -> Option<&Entry> {
        match self {
            Self::RightOnly { right }
            | Self::NewerLeft { right, .. }
            | Self::NewerRight { right, .. }
            | Self::Equal { right, .. }
            | Self::Conflict { right, .. } => Some(right),
            Self::LeftOnly { .. } => None,
        }
    }

    /// Returns the reason when this difference is a conflict.
    pub fn conflict_reason(&self) -> Option<ConflictReason> {
        match self {
            Self::Conflict { reason, .. } => Some(*reason),
            _ => None,
        }
    }

    pub fn is_equal(&self) -> bool {
        matches!(self, Self::Equal { .. })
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

    let differences = compare_entries(
        left_entries.into_iter().peekable(),
        right_entries.into_iter().peekable(),
        &left.root,
        &right.root,
        options,
        &mut issues,
    );

    issues.sort_by(|left, right| {
        left.issue
            .path
            .cmp(&right.issue.path)
            .then_with(|| left.side.cmp(&right.side))
    });

    Comparison {
        left_root: left.root.clone(),
        right_root: right.root.clone(),
        options: options.clone(),
        differences,
        issues,
    }
}

fn compare_entries(
    mut left: Peekable<IntoIter<Entry>>,
    mut right: Peekable<IntoIter<Entry>>,
    left_root: &Path,
    right_root: &Path,
    options: &CompareOptions,
    issues: &mut Vec<ComparisonIssue>,
) -> Vec<Diff> {
    let capacity = left.size_hint().0.max(right.size_hint().0);
    let mut differences = Vec::with_capacity(capacity);

    loop {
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
                let mut left = left.next().expect("peeked left entry must exist");
                let mut right = right.next().expect("peeked right entry must exist");

                if options.hash && left.kind == EntryKind::File && right.kind == EntryKind::File {
                    hash_entry(left_root, &mut left, ScanSide::Left, issues);
                    hash_entry(right_root, &mut right, ScanSide::Right, issues);
                }

                differences.push(compare_pair(left, right, options));
            }
        }
    }

    differences
}

fn hash_entry(root: &Path, entry: &mut Entry, side: ScanSide, issues: &mut Vec<ComparisonIssue>) {
    let path = root.join(entry.path.as_path());

    match hash_file(&path) {
        Ok(hash) => entry.content_hash = Some(hash),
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
        }
    }
}

fn hash_file(path: &Path) -> io::Result<blake3::Hash> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "entry is no longer a regular file",
        ));
    }

    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; 64 * 1024];

    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(hasher.finalize()),
            Ok(read) => {
                hasher.update(&buffer[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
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
