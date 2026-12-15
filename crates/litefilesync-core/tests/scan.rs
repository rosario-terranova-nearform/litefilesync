use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use litefilesync_core::{
    scan, scan_with_options, validate_root, validate_roots, Entry, EntryKind, Error, RelativePath,
    Scan, ScanCancellation, ScanOptions, ScanProgress,
};
#[cfg(unix)]
use litefilesync_core::{IssueSeverity, ScanIssueKind};
use tempfile::TempDir;

fn temporary_root() -> (TempDir, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("root");
    fs::create_dir(&root).unwrap();
    (temporary, root)
}

fn entry<'a>(scan: &'a Scan, path: &str) -> &'a Entry {
    let path = RelativePath::new(path).unwrap();
    scan.entries
        .iter()
        .find(|entry| entry.path == path)
        .unwrap_or_else(|| panic!("missing entry {path}"))
}

#[test]
fn collects_regular_empty_hidden_and_git_entries_with_metadata() {
    let (_temporary, root) = temporary_root();
    fs::create_dir(root.join("empty")).unwrap();
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join("plain.txt"), b"contents").unwrap();
    fs::write(root.join("empty-file"), b"").unwrap();
    fs::write(root.join(".hidden"), b"hidden").unwrap();
    fs::write(root.join(".git/config"), b"git config").unwrap();
    fs::write(root.join("nested/file"), b"nested").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join("plain.txt"), fs::Permissions::from_mode(0o751)).unwrap();
    }

    let scan = scan(&root).unwrap();

    assert_eq!(scan.root, fs::canonicalize(&root).unwrap());
    assert!(!scan.has_structural_issues());
    assert!(scan.issues.is_empty());
    assert_eq!(scan.entries.len(), 8);
    assert_eq!(entry(&scan, "empty").kind, EntryKind::Directory);
    assert_eq!(entry(&scan, "empty-file").size, 0);
    assert_eq!(entry(&scan, "plain.txt").size, 8);
    assert_eq!(entry(&scan, ".hidden").kind, EntryKind::File);
    assert_eq!(entry(&scan, ".git/config").kind, EntryKind::File);
    assert_eq!(entry(&scan, "nested/file").kind, EntryKind::File);
    assert!(entry(&scan, "plain.txt").mtime.is_some());
    assert!(entry(&scan, "plain.txt").content_hash.is_none());

    #[cfg(unix)]
    assert_eq!(entry(&scan, "plain.txt").permissions.unix_mode, Some(0o751));

    let mut paths = scan
        .entries
        .iter()
        .map(|entry| &entry.path)
        .collect::<Vec<_>>();
    let sorted = paths.clone();
    paths.sort();
    assert_eq!(paths, sorted);
}

#[test]
fn reports_progress_with_current_paths_and_counts() {
    let (_temporary, root) = temporary_root();
    fs::create_dir(root.join("directory")).unwrap();
    fs::write(root.join("first"), b"first").unwrap();
    fs::write(root.join("directory/second"), b"second").unwrap();

    let mut updates = Vec::new();
    let scan = scan_with_options(&root, &ScanOptions::default(), |progress| {
        updates.push(progress);
    })
    .unwrap();

    assert_eq!(updates.first(), Some(&ScanProgress::default()));
    assert!(updates
        .windows(2)
        .all(|pair| pair[0].entries < pair[1].entries));
    assert_eq!(updates.last().unwrap().entries, scan.entries.len() as u64);
    assert_eq!(updates.last().unwrap().issues, 0);
    assert!(updates.last().unwrap().current_path.is_some());
}

#[test]
fn supports_preemptive_and_cooperative_cancellation() {
    let (_temporary, root) = temporary_root();
    fs::write(root.join("first"), b"first").unwrap();
    fs::write(root.join("second"), b"second").unwrap();

    let cancelled = ScanCancellation::new();
    cancelled.cancel();
    let options = ScanOptions {
        cancellation: cancelled,
        ..ScanOptions::default()
    };
    let mut progress_called = false;
    let result = scan_with_options(&root, &options, |_| progress_called = true);
    assert!(matches!(result, Err(Error::ScanCancelled)));
    assert!(!progress_called);

    let cancellation = ScanCancellation::new();
    let options = ScanOptions {
        cancellation: cancellation.clone(),
        ..ScanOptions::default()
    };
    let result = scan_with_options(&root, &options, |progress| {
        if progress.entries == 1 {
            cancellation.cancel();
        }
    });
    assert!(matches!(result, Err(Error::ScanCancelled)));

    assert_eq!(scan(&root).unwrap().entries.len(), 2);
}

#[test]
fn rejects_missing_non_directory_identical_and_nested_roots() {
    let (temporary, root) = temporary_root();
    let missing = temporary.path().join("missing");
    assert!(matches!(validate_root(&missing), Err(Error::Root { .. })));

    let file = temporary.path().join("file");
    fs::write(&file, b"file").unwrap();
    assert!(matches!(
        validate_root(&file),
        Err(Error::RootNotDirectory { .. })
    ));

    assert!(matches!(
        validate_roots(&root, &root),
        Err(Error::IdenticalRoots { .. })
    ));

    let nested = root.join("nested");
    fs::create_dir(&nested).unwrap();
    assert!(matches!(
        validate_roots(&root, &nested),
        Err(Error::NestedRoots { .. })
    ));
    assert!(matches!(
        validate_roots(&nested, &root),
        Err(Error::NestedRoots { .. })
    ));
}

#[test]
fn rejects_filesystem_roots() {
    let current = std::env::current_dir().unwrap();
    let filesystem_root = current.ancestors().last().unwrap();

    assert!(filesystem_root.parent().is_none());
    assert!(matches!(
        validate_root(filesystem_root),
        Err(Error::FilesystemRoot { .. })
    ));
}

#[cfg(any(unix, windows))]
fn make_symlink(target: &Path, link: &Path, directory: bool) -> io::Result<()> {
    #[cfg(unix)]
    {
        let _ = directory;
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(windows)]
    {
        if directory {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

#[cfg(any(unix, windows))]
fn symlink_privilege_error(error: &io::Error) -> bool {
    cfg!(windows)
        && (error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(1314))
}

#[cfg(any(unix, windows))]
#[test]
fn canonicalizes_root_symlinks() {
    let (temporary, root) = temporary_root();
    fs::write(root.join("file"), b"contents").unwrap();
    let alias = temporary.path().join("alias");

    if let Err(error) = make_symlink(&root, &alias, true) {
        if symlink_privilege_error(&error) {
            eprintln!("skipping root symlink test: Windows symlink privilege is unavailable");
            return;
        }
        panic!("failed to create root symlink: {error}");
    }

    let scan = scan(&alias).unwrap();
    assert_eq!(scan.root, fs::canonicalize(&root).unwrap());
    assert_eq!(scan.entries.len(), 1);
    assert!(matches!(
        validate_roots(&root, &alias),
        Err(Error::IdenticalRoots { .. })
    ));
}

#[cfg(any(unix, windows))]
#[test]
fn scans_valid_dangling_and_directory_symlinks_without_following_them() {
    let (temporary, root) = temporary_root();
    let target_directory = temporary.path().join("target-directory");
    fs::create_dir(&target_directory).unwrap();
    fs::write(target_directory.join("must-not-be-scanned"), b"target").unwrap();
    fs::write(temporary.path().join("target-file"), b"target").unwrap();

    let result = (|| {
        make_symlink(
            Path::new("../target-directory"),
            &root.join("directory-link"),
            true,
        )?;
        make_symlink(Path::new("../target-file"), &root.join("file-link"), false)?;
        make_symlink(
            Path::new("missing-target"),
            &root.join("dangling-link"),
            false,
        )?;
        Ok::<(), io::Error>(())
    })();

    if let Err(error) = result {
        if symlink_privilege_error(&error) {
            eprintln!("skipping internal symlink test: Windows symlink privilege is unavailable");
            return;
        }
        panic!("failed to create test symlinks: {error}");
    }

    let scan = scan(&root).unwrap();

    assert_eq!(scan.entries.len(), 3);
    assert!(scan
        .entries
        .iter()
        .all(|entry| entry.kind == EntryKind::Symlink));
    assert_eq!(
        entry(&scan, "directory-link").symlink_target.as_deref(),
        Some(Path::new("../target-directory"))
    );
    assert_eq!(
        entry(&scan, "file-link").symlink_target.as_deref(),
        Some(Path::new("../target-file"))
    );
    assert_eq!(
        entry(&scan, "dangling-link").symlink_target.as_deref(),
        Some(Path::new("missing-target"))
    );
    assert!(!scan
        .entries
        .iter()
        .any(|entry| entry.path.as_path().components().count() > 1));
}

#[cfg(unix)]
#[test]
fn unsupported_special_files_become_issues_and_keep_other_entries() {
    use std::os::unix::net::UnixListener;

    let (_temporary, root) = temporary_root();
    fs::write(root.join("readable"), b"readable").unwrap();
    let _socket = UnixListener::bind(root.join("socket")).unwrap();

    let scan = scan(&root).unwrap();

    assert_eq!(scan.entries.len(), 1);
    assert_eq!(entry(&scan, "readable").kind, EntryKind::File);
    assert_eq!(scan.issues.len(), 1);
    assert_eq!(scan.issues[0].kind, ScanIssueKind::UnsupportedSpecialFile);
    assert_eq!(scan.issues[0].severity, IssueSeverity::Warning);
    assert!(!scan.has_structural_issues());
}

#[cfg(unix)]
#[test]
fn permission_failures_are_structural_without_discarding_readable_entries() {
    use std::os::unix::fs::PermissionsExt;

    let (_temporary, root) = temporary_root();
    let blocked = root.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("unreadable"), b"unreadable").unwrap();
    fs::write(root.join("readable"), b"readable").unwrap();

    let original_mode = fs::metadata(&blocked).unwrap().permissions().mode();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();

    if fs::read_dir(&blocked).is_ok() {
        fs::set_permissions(&blocked, fs::Permissions::from_mode(original_mode)).unwrap();
        eprintln!("skipping permission test: current user can bypass directory permissions");
        return;
    }

    let result = scan(&root);
    fs::set_permissions(&blocked, fs::Permissions::from_mode(original_mode)).unwrap();
    let scan = result.unwrap();

    assert_eq!(entry(&scan, "readable").kind, EntryKind::File);
    assert_eq!(entry(&scan, "blocked").kind, EntryKind::Directory);
    assert!(!scan
        .entries
        .iter()
        .any(|entry| entry.path.as_path() == Path::new("blocked/unreadable")));
    assert!(scan.has_structural_issues());
    assert!(scan.issues.iter().any(|issue| {
        issue.path.as_path() == Path::new("blocked")
            && issue.severity == IssueSeverity::Error
            && issue.kind == ScanIssueKind::Read
    }));
}

#[cfg(unix)]
#[test]
fn preserves_non_utf8_entry_names() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let (_temporary, root) = temporary_root();
    let name = OsString::from_vec(b"non-utf8-\xff".to_vec());
    match fs::write(root.join(&name), b"contents") {
        Ok(()) => {}
        Err(error)
            if error.kind() == io::ErrorKind::InvalidInput
                || matches!(error.raw_os_error(), Some(84 | 92)) =>
        {
            eprintln!("skipping non-UTF-8 scan test: filesystem rejects invalid UTF-8 names");
            return;
        }
        Err(error) => panic!("failed to create non-UTF-8 test file: {error}"),
    }

    let scan = scan(&root).unwrap();

    assert_eq!(scan.entries.len(), 1);
    assert_eq!(scan.entries[0].path.as_os_str(), name);
}
