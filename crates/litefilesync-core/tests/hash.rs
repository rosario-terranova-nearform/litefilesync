use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use litefilesync_core::{
    compare_with_options, compare_with_options_cancellable, CompareOptions, Comparison,
    ConflictReason, Diff, Entry, EntryKind, Error, IssueSeverity, PortablePermissions,
    RelativePath, Scan, ScanCancellation, ScanIssueKind, ScanSide,
};
use tempfile::TempDir;

const BASE_TIME: SystemTime = UNIX_EPOCH;

fn file(path: &str, size: u64, mtime: SystemTime) -> Entry {
    Entry {
        path: RelativePath::new(path).unwrap(),
        kind: EntryKind::File,
        size,
        mtime: Some(mtime),
        symlink_target: None,
        content_hash: None,
        permissions: PortablePermissions::default(),
    }
}

fn scan(root: &Path, entries: Vec<Entry>) -> Scan {
    Scan {
        root: root.to_path_buf(),
        entries,
        issues: Vec::new(),
    }
}

fn roots() -> (TempDir, PathBuf, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let left = temporary.path().join("left");
    let right = temporary.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    (temporary, left, right)
}

fn hash_comparison(left: &Scan, right: &Scan) -> Comparison {
    compare_with_options(
        left,
        right,
        &CompareOptions {
            hash: true,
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
fn equal_hashes_override_mtime_differences_and_store_snapshots() {
    let (_temporary, left_root, right_root) = roots();
    let content = (0..200_000)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(left_root.join("large-file"), &content).unwrap();
    fs::write(right_root.join("large-file"), &content).unwrap();

    let left = scan(
        &left_root,
        vec![file(
            "large-file",
            content.len() as u64,
            BASE_TIME + Duration::from_secs(60),
        )],
    );
    let right = scan(
        &right_root,
        vec![file("large-file", content.len() as u64, BASE_TIME)],
    );

    let comparison = hash_comparison(&left, &right);

    assert!(comparison.options.hash);
    assert!(!comparison.has_structural_issues());
    assert_eq!(comparison.differences.len(), 1);
    assert!(comparison.differences[0].is_equal());

    let expected = Some(blake3::hash(&content));
    assert_eq!(
        comparison.differences[0].left().unwrap().content_hash,
        expected
    );
    assert_eq!(
        comparison.differences[0].right().unwrap().content_hash,
        expected
    );
}

#[test]
fn different_hashes_use_mtime_direction_or_conflict_within_tolerance() {
    let (_temporary, left_root, right_root) = roots();

    for path in ["left-newer", "right-newer", "metadata-equal"] {
        fs::write(left_root.join(path), b"left").unwrap();
        fs::write(right_root.join(path), b"same").unwrap();
    }

    let left = scan(
        &left_root,
        vec![
            file(
                "left-newer",
                4,
                BASE_TIME + Duration::from_secs(2) + Duration::from_millis(1),
            ),
            file("right-newer", 4, BASE_TIME),
            file("metadata-equal", 4, BASE_TIME),
        ],
    );
    let right = scan(
        &right_root,
        vec![
            file("left-newer", 4, BASE_TIME),
            file(
                "right-newer",
                4,
                BASE_TIME + Duration::from_secs(2) + Duration::from_millis(1),
            ),
            file("metadata-equal", 4, BASE_TIME),
        ],
    );

    let comparison = hash_comparison(&left, &right);

    assert!(!comparison.has_structural_issues());
    assert!(matches!(
        difference_at(&comparison, "left-newer"),
        Diff::NewerLeft { .. }
    ));
    assert!(matches!(
        difference_at(&comparison, "right-newer"),
        Diff::NewerRight { .. }
    ));

    let metadata_equal = difference_at(&comparison, "metadata-equal");
    assert_eq!(
        metadata_equal.conflict_reason(),
        Some(ConflictReason::ContentWithinTolerance)
    );
    assert!(metadata_equal.left().unwrap().content_hash.is_some());
    assert!(metadata_equal.right().unwrap().content_hash.is_some());
}

#[test]
fn one_sided_entries_are_not_hashed() {
    let (_temporary, left_root, right_root) = roots();
    let left = scan(&left_root, vec![file("left-only", 100, BASE_TIME)]);
    let right = scan(&right_root, vec![file("right-only", 100, BASE_TIME)]);

    let comparison = hash_comparison(&left, &right);

    assert!(comparison.issues.is_empty());
    assert_eq!(comparison.differences.len(), 2);
    assert!(matches!(
        difference_at(&comparison, "left-only"),
        Diff::LeftOnly { .. }
    ));
    assert!(matches!(
        difference_at(&comparison, "right-only"),
        Diff::RightOnly { .. }
    ));
    assert!(comparison.differences.iter().all(|difference| difference
        .left()
        .and_then(|entry| entry.content_hash)
        .is_none()
        && difference
            .right()
            .and_then(|entry| entry.content_hash)
            .is_none()));
}

#[test]
fn hash_read_failures_are_structural_and_preserve_comparison_output() {
    let (_temporary, left_root, right_root) = roots();
    fs::write(left_root.join("available"), b"same").unwrap();
    fs::write(right_root.join("available"), b"same").unwrap();
    fs::write(right_root.join("left-failure"), b"right").unwrap();
    fs::write(left_root.join("right-failure"), b"left").unwrap();

    let left = scan(
        &left_root,
        vec![
            file("available", 4, BASE_TIME),
            file("left-failure", 5, BASE_TIME),
            file("right-failure", 4, BASE_TIME),
        ],
    );
    let right = scan(
        &right_root,
        vec![
            file("available", 4, BASE_TIME),
            file("left-failure", 5, BASE_TIME),
            file("right-failure", 4, BASE_TIME),
        ],
    );

    let comparison = hash_comparison(&left, &right);

    assert!(comparison.has_structural_issues());
    assert_eq!(comparison.differences.len(), 3);
    assert!(difference_at(&comparison, "available").is_equal());
    assert_eq!(
        difference_at(&comparison, "left-failure").conflict_reason(),
        Some(ConflictReason::AmbiguousMetadata)
    );
    assert_eq!(
        difference_at(&comparison, "right-failure").conflict_reason(),
        Some(ConflictReason::AmbiguousMetadata)
    );

    assert_eq!(
        comparison
            .issues
            .iter()
            .map(|issue| (issue.path().to_string(), issue.side))
            .collect::<Vec<_>>(),
        [
            ("left-failure".to_string(), ScanSide::Left),
            ("right-failure".to_string(), ScanSide::Right),
        ]
    );
    assert!(comparison.issues.iter().all(|issue| {
        issue.issue.severity == IssueSeverity::Error
            && issue.issue.kind == ScanIssueKind::Read
            && issue.issue.message.contains("BLAKE3")
    }));

    let left_failure = difference_at(&comparison, "left-failure");
    assert!(left_failure.left().unwrap().content_hash.is_none());
    assert!(left_failure.right().unwrap().content_hash.is_some());
    let right_failure = difference_at(&comparison, "right-failure");
    assert!(right_failure.left().unwrap().content_hash.is_some());
    assert!(right_failure.right().unwrap().content_hash.is_none());
}

#[test]
fn pre_cancelled_hashed_comparison_returns_cancellation_not_a_structural_issue() {
    let (_temporary, left_root, right_root) = roots();
    fs::write(left_root.join("file"), b"same").unwrap();
    fs::write(right_root.join("file"), b"same").unwrap();
    let left = litefilesync_core::scan(&left_root).unwrap();
    let right = litefilesync_core::scan(&right_root).unwrap();
    let cancellation = ScanCancellation::new();
    cancellation.cancel();

    let error = compare_with_options_cancellable(
        &left,
        &right,
        &CompareOptions {
            hash: true,
            case_sensitivity: litefilesync_core::CaseSensitivity::Sensitive,
            ..CompareOptions::default()
        },
        &cancellation,
    )
    .err()
    .unwrap();

    assert!(matches!(error, Error::ComparisonCancelled));
}
