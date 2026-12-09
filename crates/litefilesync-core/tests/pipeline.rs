use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use filetime::FileTime;
use litefilesync_core::{
    compare_with_options, scan, CaseSensitivity, CompareOptions, Comparison, ConflictReason, Diff,
};
use tempfile::TempDir;

const BASE_MTIME: i64 = 1_700_000_000;

fn roots() -> (TempDir, PathBuf, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let left = temporary.path().join("left");
    let right = temporary.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    (temporary, left, right)
}

fn set_mtime(path: &Path, seconds: i64) {
    let mtime = SystemTime::from(FileTime::from_unix_time(seconds, 0));
    fs::set_times(path, fs::FileTimes::new().set_modified(mtime)).unwrap();
}

fn comparison(left: &Path, right: &Path, hash: bool) -> Comparison {
    let left = scan(left).unwrap();
    let right = scan(right).unwrap();
    compare_with_options(
        &left,
        &right,
        &CompareOptions {
            hash,
            case_sensitivity: CaseSensitivity::Sensitive,
            ..CompareOptions::default()
        },
    )
}

fn difference_at<'a>(comparison: &'a Comparison, path: &str) -> &'a Diff {
    comparison
        .differences
        .iter()
        .find(|difference| difference.path().as_path() == Path::new(path))
        .unwrap_or_else(|| panic!("missing difference for {path}"))
}

#[test]
fn real_trees_compare_empty_unicode_and_non_utf8_entries() {
    let (_temporary, left, right) = roots();
    for root in [&left, &right] {
        fs::create_dir(root.join("empty-directory")).unwrap();
        fs::write(root.join("empty-file"), b"").unwrap();
        fs::write(root.join("資料-🙂.txt"), b"Unicode content").unwrap();
        set_mtime(&root.join("empty-file"), BASE_MTIME);
        set_mtime(&root.join("資料-🙂.txt"), BASE_MTIME);
    }

    #[cfg(unix)]
    add_non_utf8_pair(&left, &right);

    let comparison = comparison(&left, &right, true);

    assert!(comparison.issues.is_empty());
    assert!(!comparison.differences.is_empty());
    assert!(comparison.differences.iter().all(Diff::is_equal));
    assert!(difference_at(&comparison, "empty-file").is_equal());
    assert!(difference_at(&comparison, "empty-directory").is_equal());
    assert!(difference_at(&comparison, "資料-🙂.txt").is_equal());
}

#[cfg(unix)]
fn add_non_utf8_pair(left: &Path, right: &Path) {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let name = OsString::from_vec(b"non-utf8-\xff".to_vec());
    let left_path = left.join(&name);
    let right_path = right.join(&name);
    let result = fs::write(&left_path, b"native").and_then(|()| fs::write(&right_path, b"native"));

    if let Err(error) = result {
        let _ = fs::remove_file(&left_path);
        let _ = fs::remove_file(&right_path);
        if error.kind() == io::ErrorKind::InvalidInput
            || matches!(error.raw_os_error(), Some(84 | 92))
        {
            eprintln!("skipping non-UTF-8 comparison: filesystem rejects invalid UTF-8 names");
            return;
        }
        panic!("failed to create non-UTF-8 test files: {error}");
    }

    set_mtime(&left_path, BASE_MTIME);
    set_mtime(&right_path, BASE_MTIME);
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
#[test]
fn real_trees_compare_valid_dangling_and_directory_symlinks_by_target() {
    let (_temporary, left, right) = roots();
    for root in [&left, &right] {
        fs::create_dir(root.join("target-directory")).unwrap();
        fs::write(root.join("target-file"), b"different referents").unwrap();
    }
    fs::write(left.join("target-file"), b"left").unwrap();

    let result = (|| {
        for root in [&left, &right] {
            make_symlink(Path::new("target-file"), &root.join("valid-link"), false)?;
            make_symlink(
                Path::new("missing-target"),
                &root.join("dangling-link"),
                false,
            )?;
            make_symlink(
                Path::new("target-directory"),
                &root.join("directory-link"),
                true,
            )?;
        }
        Ok::<(), io::Error>(())
    })();

    if let Err(error) = result {
        if cfg!(windows)
            && (error.kind() == io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(1314))
        {
            eprintln!("skipping symlink comparison: Windows symlink privilege is unavailable");
            return;
        }
        panic!("failed to create test symlinks: {error}");
    }

    let comparison = comparison(&left, &right, false);

    assert!(difference_at(&comparison, "valid-link").is_equal());
    assert!(difference_at(&comparison, "dangling-link").is_equal());
    assert!(difference_at(&comparison, "directory-link").is_equal());
    assert!(!comparison
        .differences
        .iter()
        .any(|difference| difference.path().as_path() == Path::new("valid-link/target-file")));
}

#[test]
fn real_trees_cover_mtime_tolerance_size_conflicts_and_newer_files() {
    let (_temporary, left, right) = roots();
    for name in ["tolerant", "newer", "size"] {
        fs::write(left.join(name), b"left").unwrap();
        fs::write(right.join(name), b"same").unwrap();
    }
    fs::write(right.join("size"), b"right").unwrap();
    set_mtime(&left.join("tolerant"), BASE_MTIME);
    set_mtime(&right.join("tolerant"), BASE_MTIME + 2);
    set_mtime(&left.join("newer"), BASE_MTIME + 3);
    set_mtime(&right.join("newer"), BASE_MTIME);
    set_mtime(&left.join("size"), BASE_MTIME);
    set_mtime(&right.join("size"), BASE_MTIME);

    let comparison = comparison(&left, &right, false);

    assert!(difference_at(&comparison, "tolerant").is_equal());
    assert!(matches!(
        difference_at(&comparison, "newer"),
        Diff::NewerLeft { .. }
    ));
    assert_eq!(
        difference_at(&comparison, "size").conflict_reason(),
        Some(ConflictReason::ContentWithinTolerance)
    );
}
