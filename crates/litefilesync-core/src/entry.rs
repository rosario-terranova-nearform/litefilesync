use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use thiserror::Error;

/// A normalized path relative to a synchronized root.
///
/// The path is stored as a [`PathBuf`] so platform-native, non-UTF-8 names are
/// preserved. It never contains an absolute path, a platform prefix, or parent
/// traversal.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RelativePath(PathBuf);

impl RelativePath {
    /// Validates and normalizes a path relative to a synchronized root.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, RelativePathError> {
        let path = path.into();
        let mut normalized = PathBuf::new();

        for component in path.components() {
            match component {
                Component::Prefix(_) => return Err(RelativePathError::Prefix(path)),
                Component::RootDir => return Err(RelativePathError::Absolute(path)),
                Component::ParentDir => return Err(RelativePathError::ParentTraversal(path)),
                Component::CurDir => {}
                Component::Normal(part) => normalized.push(part),
            }
        }

        if normalized.as_os_str().is_empty() {
            return Err(RelativePathError::Empty);
        }

        Ok(Self(normalized))
    }

    /// Returns the path as a platform-native path.
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// Returns the path as a platform-native string.
    pub fn as_os_str(&self) -> &OsStr {
        self.0.as_os_str()
    }

    /// Consumes this value and returns its underlying path.
    pub fn into_path_buf(self) -> PathBuf {
        self.0
    }
}

impl AsRef<Path> for RelativePath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl TryFrom<PathBuf> for RelativePath {
    type Error = RelativePathError;

    fn try_from(path: PathBuf) -> Result<Self, Self::Error> {
        Self::new(path)
    }
}

impl TryFrom<&Path> for RelativePath {
    type Error = RelativePathError;

    fn try_from(path: &Path) -> Result<Self, Self::Error> {
        Self::new(path)
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.display().fmt(formatter)
    }
}

/// An error returned when a path cannot safely be relative to a scan root.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum RelativePathError {
    /// The path is empty or contains only current-directory components.
    #[error("a relative path must name an entry below its root")]
    Empty,
    /// The path is absolute or rooted.
    #[error("path must be relative: {}", .0.display())]
    Absolute(PathBuf),
    /// The path contains a platform-specific prefix, such as a Windows drive.
    #[error("path must not contain a platform prefix: {}", .0.display())]
    Prefix(PathBuf),
    /// The path contains a parent-directory component.
    #[error("path must not contain parent traversal: {}", .0.display())]
    ParentTraversal(PathBuf),
}

/// The entry types that can participate in comparison and synchronization.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
}

/// Portable permission information captured for an entry.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct PortablePermissions {
    /// Whether the entry was read-only when it was scanned.
    pub readonly: bool,
    /// The Unix permission bits (`mode & 0o7777`), when the platform provides them.
    pub unix_mode: Option<u32>,
}

/// Metadata observed for one entry below a synchronized root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub path: RelativePath,
    pub kind: EntryKind,
    /// The file size in bytes, or the platform-reported size for other kinds.
    pub size: u64,
    /// The modification time, if the platform supplied it.
    pub mtime: Option<SystemTime>,
    /// The original link target for a symlink, without assuming UTF-8.
    pub symlink_target: Option<PathBuf>,
    /// The BLAKE3 content hash, when content hashing was requested and completed.
    pub content_hash: Option<blake3::Hash>,
    pub permissions: PortablePermissions,
}

/// The severity of an issue collected while scanning.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum IssueSeverity {
    /// The entry cannot be synchronized, but other entries remain usable.
    Warning,
    /// The scan or comparison is structurally incomplete and must block planning.
    Error,
}

/// The category of a per-path scan issue.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ScanIssueKind {
    UnsupportedSpecialFile,
    Metadata,
    Read,
}

/// A nonfatal scan or hash issue associated with one path below a successfully opened root.
///
/// Fatal root validation and root access failures are returned separately as
/// [`crate::Error`], rather than being stored in this collection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanIssue {
    pub path: RelativePath,
    pub severity: IssueSeverity,
    pub kind: ScanIssueKind,
    pub message: String,
}

impl ScanIssue {
    pub fn new(
        path: RelativePath,
        severity: IssueSeverity,
        kind: ScanIssueKind,
        message: impl Into<String>,
    ) -> Self {
        Self {
            path,
            severity,
            kind,
            message: message.into(),
        }
    }

    /// Creates an issue for a special file that cannot become an [`Entry`].
    pub fn unsupported_special_file(path: RelativePath) -> Self {
        Self::new(
            path,
            IssueSeverity::Warning,
            ScanIssueKind::UnsupportedSpecialFile,
            "unsupported special file",
        )
    }

    /// Returns whether this issue makes scanning or comparison structurally incomplete.
    pub fn is_structural(&self) -> bool {
        self.severity == IssueSeverity::Error
    }
}

/// The readable results and collected issues from one synchronized root.
///
/// A `Scan` exists only after the root itself has been validated and opened.
/// Fatal root errors use [`crate::Error`] and are not per-path scan issues.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scan {
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    pub issues: Vec<ScanIssue>,
}

impl Scan {
    /// Returns whether any collected issue makes this scan incomplete.
    pub fn has_structural_issues(&self) -> bool {
        self.issues.iter().any(ScanIssue::is_structural)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_and_normalizes_relative_paths() {
        let path = RelativePath::new("./alpha//beta/./file.txt").unwrap();

        let expected = ["alpha", "beta", "file.txt"].iter().collect::<PathBuf>();
        assert_eq!(path.as_path(), expected);
    }

    #[test]
    fn rejects_empty_and_current_directory_paths() {
        assert_eq!(RelativePath::new(""), Err(RelativePathError::Empty));
        assert_eq!(RelativePath::new("."), Err(RelativePathError::Empty));
        assert_eq!(RelativePath::new("././"), Err(RelativePathError::Empty));
    }

    #[test]
    fn rejects_parent_traversal_anywhere_in_the_path() {
        for value in ["..", "../outside", "inside/../outside", "inside/.."] {
            assert!(matches!(
                RelativePath::new(value),
                Err(RelativePathError::ParentTraversal(_))
            ));
        }
    }

    #[test]
    fn rejects_rooted_paths() {
        let rooted = if cfg!(windows) { r"\rooted" } else { "/rooted" };

        assert!(matches!(
            RelativePath::new(rooted),
            Err(RelativePathError::Absolute(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn preserves_non_utf8_paths() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let original = PathBuf::from(OsString::from_vec(b"dir/non-utf8-\xff".to_vec()));
        let path = RelativePath::new(original.clone()).unwrap();

        assert_eq!(path.as_path(), original);
        assert_eq!(path.as_os_str().to_str(), None);
        assert_eq!(path.into_path_buf(), original);
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_absolute_paths_and_prefixes() {
        for value in [r"C:\rooted", r"C:drive-relative", r"\\server\share"] {
            assert!(matches!(
                RelativePath::new(value),
                Err(RelativePathError::Absolute(_)) | Err(RelativePathError::Prefix(_))
            ));
        }
    }

    #[cfg(windows)]
    #[test]
    fn preserves_unpaired_surrogate_paths() {
        use std::os::windows::ffi::OsStringExt;

        let original = std::ffi::OsString::from_wide(&[b'd' as u16, 0xd800, b'x' as u16]);
        let path = RelativePath::new(PathBuf::from(original.clone())).unwrap();

        assert_eq!(path.as_os_str(), original);
    }

    #[test]
    fn special_files_are_issues_not_entry_kinds() {
        let path = RelativePath::new("named-pipe").unwrap();
        let issue = ScanIssue::unsupported_special_file(path);
        let scan = Scan {
            root: PathBuf::from("root"),
            entries: Vec::new(),
            issues: vec![issue],
        };

        assert!(scan.entries.is_empty());
        assert_eq!(scan.issues[0].kind, ScanIssueKind::UnsupportedSpecialFile);
        assert_eq!(scan.issues[0].severity, IssueSeverity::Warning);
        assert!(!scan.has_structural_issues());
    }

    #[test]
    fn structural_issues_are_distinct_from_warnings() {
        let warning = ScanIssue::unsupported_special_file(RelativePath::new("socket").unwrap());
        let error = ScanIssue::new(
            RelativePath::new("unreadable").unwrap(),
            IssueSeverity::Error,
            ScanIssueKind::Read,
            "permission denied",
        );
        let scan = Scan {
            root: PathBuf::from("root"),
            entries: Vec::new(),
            issues: vec![warning, error],
        };

        assert!(scan.has_structural_issues());
    }
}
