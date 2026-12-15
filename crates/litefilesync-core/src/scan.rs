use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use walkdir::WalkDir;

use crate::{
    Entry, EntryKind, Error, FilterSet, IssueSeverity, PortablePermissions, RelativePath, Scan,
    ScanIssue, ScanIssueKind,
};

/// A pair of canonical, existing directory roots that is safe to compare.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanRoots {
    left: PathBuf,
    right: PathBuf,
}

impl ScanRoots {
    pub fn left(&self) -> &Path {
        &self.left
    }

    pub fn right(&self) -> &Path {
        &self.right
    }
}

/// Validates and canonicalizes one synchronized root.
///
/// A symlink supplied as the root is resolved. Filesystem roots are rejected
/// because their backup location cannot be placed beside the root safely.
pub fn validate_root(root: impl AsRef<Path>) -> Result<PathBuf, Error> {
    let root = root.as_ref();
    let canonical = fs::canonicalize(root).map_err(|source| Error::Root {
        root: root.to_path_buf(),
        source,
    })?;
    let metadata = fs::metadata(&canonical).map_err(|source| Error::Root {
        root: root.to_path_buf(),
        source,
    })?;

    if !metadata.is_dir() {
        return Err(Error::RootNotDirectory {
            root: root.to_path_buf(),
        });
    }

    if canonical.parent().is_none() {
        return Err(Error::FilesystemRoot { root: canonical });
    }

    Ok(canonical)
}

/// Validates both roots and rejects identical or nested synchronization trees.
pub fn validate_roots(left: impl AsRef<Path>, right: impl AsRef<Path>) -> Result<ScanRoots, Error> {
    let left = validate_root(left)?;
    let right = validate_root(right)?;

    if left == right {
        return Err(Error::IdenticalRoots { left, right });
    }

    if left.starts_with(&right) {
        return Err(Error::NestedRoots {
            ancestor: right,
            descendant: left,
        });
    }

    if right.starts_with(&left) {
        return Err(Error::NestedRoots {
            ancestor: left,
            descendant: right,
        });
    }

    Ok(ScanRoots { left, right })
}

/// A clonable cooperative cancellation flag for an active scan.
#[derive(Clone, Debug, Default)]
pub struct ScanCancellation(Arc<AtomicBool>);

impl ScanCancellation {
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. The scanner observes this between directory items.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Options shared by scans.
#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    pub cancellation: ScanCancellation,
    /// Excluded entries are omitted from the scan, so they can never be planned.
    pub filter: FilterSet,
}

/// A snapshot of scanner progress.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScanProgress {
    /// The most recently visited path, relative to the scan root.
    pub current_path: Option<RelativePath>,
    /// The number of directory items visited, including unsupported entries.
    pub entries: u64,
    /// The number of per-path issues collected so far.
    pub issues: u64,
}

/// Scans one root without progress callbacks or external cancellation.
pub fn scan(root: impl AsRef<Path>) -> Result<Scan, Error> {
    scan_with_options(root, &ScanOptions::default(), |_| {})
}

/// Recursively scans one root without modifying it or following internal links.
///
/// Traversal and metadata failures below the root become structural
/// [`ScanIssue`] values. Entries that remain readable are retained. The
/// callback receives an initial zero progress value and an update after every
/// visited directory item.
pub fn scan_with_options<F>(
    root: impl AsRef<Path>,
    options: &ScanOptions,
    mut report_progress: F,
) -> Result<Scan, Error>
where
    F: FnMut(ScanProgress),
{
    let root = validate_root(root)?;
    let cancellation = &options.cancellation;

    if cancellation.is_cancelled() {
        return Err(Error::ScanCancelled);
    }

    report_progress(ScanProgress::default());

    let mut scan = Scan {
        root: root.clone(),
        entries: Vec::new(),
        issues: Vec::new(),
    };
    let mut issue_count = 0_u64;

    let filter = &options.filter;
    let mut walker = WalkDir::new(&root)
        .follow_links(false)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter();
    let mut index = 0_usize;
    while let Some(item) = walker.next() {
        index += 1;
        if cancellation.is_cancelled() {
            return Err(Error::ScanCancelled);
        }

        let visited = index as u64;
        let current_path;

        match item {
            Ok(item) => {
                let relative = relative_path(&root, item.path())?;
                current_path = Some(relative.clone());
                if filter.is_excluded(&relative, item.file_type().is_dir()) {
                    if item.file_type().is_dir() && filter.can_prune(&relative) {
                        walker.skip_current_dir();
                    }
                    report_progress(ScanProgress {
                        current_path,
                        entries: visited,
                        issues: issue_count,
                    });
                    continue;
                }
                let metadata = match fs::symlink_metadata(item.path()) {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        push_issue(
                            &mut scan,
                            &mut issue_count,
                            relative,
                            IssueSeverity::Error,
                            ScanIssueKind::Metadata,
                            error.to_string(),
                        );
                        report_progress(ScanProgress {
                            current_path,
                            entries: visited,
                            issues: issue_count,
                        });
                        continue;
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
                    push_issue(
                        &mut scan,
                        &mut issue_count,
                        relative,
                        IssueSeverity::Warning,
                        ScanIssueKind::UnsupportedSpecialFile,
                        "unsupported special file",
                    );
                    report_progress(ScanProgress {
                        current_path,
                        entries: visited,
                        issues: issue_count,
                    });
                    continue;
                };

                let mtime = match metadata.modified() {
                    Ok(mtime) => Some(mtime),
                    Err(error) => {
                        push_issue(
                            &mut scan,
                            &mut issue_count,
                            relative.clone(),
                            IssueSeverity::Error,
                            ScanIssueKind::Metadata,
                            error.to_string(),
                        );
                        None
                    }
                };

                let symlink_target = if kind == EntryKind::Symlink {
                    match fs::read_link(item.path()) {
                        Ok(target) => Some(target),
                        Err(error) => {
                            push_issue(
                                &mut scan,
                                &mut issue_count,
                                relative.clone(),
                                IssueSeverity::Error,
                                ScanIssueKind::Read,
                                error.to_string(),
                            );
                            None
                        }
                    }
                } else {
                    None
                };

                scan.entries.push(Entry {
                    path: relative,
                    kind,
                    size: metadata.len(),
                    mtime,
                    symlink_target,
                    content_hash: None,
                    permissions: portable_permissions(&metadata),
                });
            }
            Err(error) => {
                let path = error.path().map(Path::to_path_buf);
                let message = error.to_string();

                if path.as_deref() == Some(root.as_path()) {
                    let source = error
                        .into_io_error()
                        .unwrap_or_else(|| io::Error::other(message.clone()));
                    return Err(Error::Root { root, source });
                }

                if let Some(path) = path {
                    let relative = relative_path(&root, &path)?;
                    current_path = Some(relative.clone());
                    // Ignore only errors in completely excluded subtrees: a later
                    // negated rule could otherwise re-include an unreadable descendant.
                    if filter.can_prune(&relative) && filter.is_excluded(&relative, false) {
                        report_progress(ScanProgress {
                            current_path,
                            entries: visited,
                            issues: issue_count,
                        });
                        continue;
                    }
                    push_issue(
                        &mut scan,
                        &mut issue_count,
                        relative,
                        IssueSeverity::Error,
                        ScanIssueKind::Read,
                        message,
                    );
                } else {
                    return Err(Error::Root {
                        root,
                        source: io::Error::other(message),
                    });
                }
            }
        }

        report_progress(ScanProgress {
            current_path,
            entries: visited,
            issues: issue_count,
        });
    }

    if cancellation.is_cancelled() {
        return Err(Error::ScanCancelled);
    }

    scan.entries
        .sort_by(|left, right| left.path.cmp(&right.path));
    scan.issues
        .sort_by(|left, right| left.path.cmp(&right.path));

    Ok(scan)
}

fn relative_path(root: &Path, path: &Path) -> Result<RelativePath, Error> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Error::InvalidScanPath {
            root: root.to_path_buf(),
            path: path.to_path_buf(),
        })?;

    RelativePath::new(relative).map_err(|_| Error::InvalidScanPath {
        root: root.to_path_buf(),
        path: path.to_path_buf(),
    })
}

fn push_issue(
    scan: &mut Scan,
    count: &mut u64,
    path: RelativePath,
    severity: IssueSeverity,
    kind: ScanIssueKind,
    message: impl Into<String>,
) {
    scan.issues
        .push(ScanIssue::new(path, severity, kind, message));
    *count += 1;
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
