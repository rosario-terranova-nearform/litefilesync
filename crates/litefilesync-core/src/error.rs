use std::path::PathBuf;

use thiserror::Error;

/// Errors produced by the core library.
#[derive(Debug, Error)]
pub enum Error {
    /// A fatal error prevented the scan root itself from being accessed.
    #[error("failed to access scan root '{}': {source}", root.display())]
    Root {
        root: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// A synchronized root exists but is not a directory.
    #[error("synchronized root is not a directory: {}", root.display())]
    RootNotDirectory { root: PathBuf },
    /// Both synchronized roots resolve to the same directory.
    #[error(
        "left and right roots resolve to the same directory: '{}' and '{}'",
        left.display(),
        right.display()
    )]
    IdenticalRoots { left: PathBuf, right: PathBuf },
    /// One synchronized root contains the other.
    #[error(
        "synchronized roots must not be nested: '{}' contains '{}'",
        ancestor.display(),
        descendant.display()
    )]
    NestedRoots {
        ancestor: PathBuf,
        descendant: PathBuf,
    },
    /// A filesystem root cannot be used as a synchronized root.
    #[error("a filesystem root cannot be synchronized: {}", root.display())]
    FilesystemRoot { root: PathBuf },
    /// Traversal produced a path that could not be represented below its root.
    #[error(
        "scan path '{}' cannot be represented below root '{}'",
        path.display(),
        root.display()
    )]
    InvalidScanPath { root: PathBuf, path: PathBuf },
    /// Cooperative cancellation stopped the scan between directory items.
    #[error("scan cancelled")]
    ScanCancelled,
    /// Cooperative cancellation stopped comparison between rows or during hashing.
    #[error("comparison cancelled")]
    ComparisonCancelled,
    /// An underlying filesystem operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
