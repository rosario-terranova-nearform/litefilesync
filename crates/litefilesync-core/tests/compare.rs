use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use litefilesync_core::{
    compare, compare_with_options, CompareOptions, ConflictReason, Diff, Entry, EntryKind,
    IssueSeverity, PortablePermissions, RelativePath, Scan, ScanIssue, ScanIssueKind, ScanSide,
};

const BASE_TIME: SystemTime = UNIX_EPOCH;

fn entry(path: &str, kind: EntryKind, size: u64, mtime: Option<SystemTime>) -> Entry {
    Entry {
        path: RelativePath::new(path).unwrap(),
        kind,
        size,
        mtime,
        symlink_target: None,
        content_hash: None,
        permissions: PortablePermissions::default(),
    }
}

fn file(path: &str, size: u64, mtime: Option<SystemTime>) -> Entry {
    entry(path, EntryKind::File, size, mtime)
}

fn symlink(path: &str, target: Option<&str>, mtime: Option<SystemTime>) -> Entry {
    Entry {
        symlink_target: target.map(PathBuf::from),
        ..entry(path, EntryKind::Symlink, 0, mtime)
    }
}

fn scan(root: &str, entries: Vec<Entry>) -> Scan {
    Scan {
        root: PathBuf::from(root),
        entries,
        issues: Vec::new(),
    }
}

fn one_difference(left: Entry, right: Entry) -> Diff {
    let left = scan("left", vec![left]);
    let right = scan("right", vec![right]);
    let mut comparison = compare(&left, &right);

    assert_eq!(comparison.differences.len(), 1);
    comparison.differences.pop().unwrap()
}

fn paired_file_difference(
    left_size: u64,
    left_mtime: SystemTime,
    right_size: u64,
    right_mtime: SystemTime,
) -> Diff {
    one_difference(
        file("file", left_size, Some(left_mtime)),
        file("file", right_size, Some(right_mtime)),
    )
}

fn difference_at<'a>(comparison: &'a litefilesync_core::Comparison, path: &str) -> &'a Diff {
    comparison
        .differences
        .iter()
        .find(|difference| difference.path().as_path() == Path::new(path))
        .unwrap_or_else(|| panic!("missing difference for {path}"))
}

#[test]
fn produces_a_stable_sorted_union_and_retains_roots_and_options() {
    let left = scan(
        "left-root",
        vec![
            file("z-left", 1, Some(BASE_TIME)),
            entry("shared", EntryKind::Directory, 10, None),
            file("a-left", 1, Some(BASE_TIME)),
        ],
    );
    let right = scan(
        "right-root",
        vec![
            entry("shared", EntryKind::Directory, 999, Some(BASE_TIME)),
            file("m-right", 1, Some(BASE_TIME)),
        ],
    );

    let comparison = compare(&left, &right);

    assert_eq!(comparison.left_root, PathBuf::from("left-root"));
    assert_eq!(comparison.right_root, PathBuf::from("right-root"));
    assert_eq!(comparison.options, CompareOptions::default());
    assert_eq!(
        comparison
            .differences
            .iter()
            .map(|difference| difference.path().to_string())
            .collect::<Vec<_>>(),
        ["a-left", "m-right", "shared", "z-left"]
    );
    assert!(matches!(
        difference_at(&comparison, "a-left"),
        Diff::LeftOnly { .. }
    ));
    assert!(matches!(
        difference_at(&comparison, "m-right"),
        Diff::RightOnly { .. }
    ));
    assert!(matches!(
        difference_at(&comparison, "shared"),
        Diff::Equal { .. }
    ));

    for _ in 0..5 {
        assert_eq!(compare(&left, &right), comparison);
    }
}

#[test]
fn default_tolerance_is_two_seconds_and_the_boundary_is_inclusive() {
    assert_eq!(
        CompareOptions::default().mtime_tolerance,
        Duration::from_secs(2)
    );

    let equal = paired_file_difference(42, BASE_TIME, 42, BASE_TIME + Duration::from_secs(2));
    assert!(matches!(equal, Diff::Equal { .. }));

    let newer = paired_file_difference(
        42,
        BASE_TIME,
        42,
        BASE_TIME + Duration::from_secs(2) + Duration::from_millis(1),
    );
    assert!(matches!(newer, Diff::NewerRight { .. }));

    let left = scan("left", vec![file("file", 42, Some(BASE_TIME))]);
    let right = scan(
        "right",
        vec![file("file", 42, Some(BASE_TIME + Duration::from_secs(3)))],
    );
    let options = CompareOptions {
        mtime_tolerance: Duration::from_secs(3),
        ..CompareOptions::default()
    };
    let comparison = compare_with_options(&left, &right, &options);

    assert_eq!(comparison.options, options);
    assert!(matches!(comparison.differences[0], Diff::Equal { .. }));
}

#[test]
fn newer_mtime_determines_direction_regardless_of_size() {
    for (left_size, right_size) in [(1, 100), (100, 1)] {
        let left_newer = paired_file_difference(
            left_size,
            BASE_TIME + Duration::from_secs(3),
            right_size,
            BASE_TIME,
        );
        assert!(matches!(left_newer, Diff::NewerLeft { .. }));

        let right_newer = paired_file_difference(
            left_size,
            BASE_TIME,
            right_size,
            BASE_TIME + Duration::from_secs(3),
        );
        assert!(matches!(right_newer, Diff::NewerRight { .. }));
    }
}

#[test]
fn different_sizes_within_tolerance_are_content_conflicts() {
    for (left_mtime, right_mtime) in [
        (BASE_TIME, BASE_TIME),
        (BASE_TIME, BASE_TIME + Duration::from_secs(2)),
        (BASE_TIME + Duration::from_secs(2), BASE_TIME),
    ] {
        let difference = paired_file_difference(10, left_mtime, 11, right_mtime);

        assert!(matches!(difference, Diff::Conflict { .. }));
        assert_eq!(
            difference.conflict_reason(),
            Some(ConflictReason::ContentWithinTolerance)
        );
        assert_eq!(difference.left().unwrap().size, 10);
        assert_eq!(difference.right().unwrap().size, 11);
    }
}

#[test]
fn missing_file_mtime_is_an_ambiguous_metadata_conflict() {
    let cases = [
        (Some(BASE_TIME), None),
        (None, Some(BASE_TIME)),
        (None, None),
    ];

    for (left_mtime, right_mtime) in cases {
        for (left_size, right_size) in [(10, 10), (10, 11)] {
            let difference = one_difference(
                file("file", left_size, left_mtime),
                file("file", right_size, right_mtime),
            );

            assert_eq!(
                difference.conflict_reason(),
                Some(ConflictReason::AmbiguousMetadata)
            );
        }
    }
}

#[test]
fn different_entry_kinds_are_type_mismatch_conflicts() {
    let difference = one_difference(
        file("entry", 1, Some(BASE_TIME)),
        entry("entry", EntryKind::Directory, 1, Some(BASE_TIME)),
    );

    assert_eq!(
        difference.conflict_reason(),
        Some(ConflictReason::TypeMismatch)
    );
}

#[test]
fn directories_ignore_metadata_and_permissions() {
    let mut left = entry("directory", EntryKind::Directory, 1, None);
    left.permissions = PortablePermissions {
        readonly: true,
        unix_mode: Some(0o700),
    };
    let mut right = entry(
        "directory",
        EntryKind::Directory,
        999,
        Some(BASE_TIME + Duration::from_secs(100)),
    );
    right.permissions = PortablePermissions {
        readonly: false,
        unix_mode: Some(0o777),
    };

    let difference = one_difference(left, right);

    assert!(difference.is_equal());
}

#[test]
fn symlinks_compare_only_their_available_targets() {
    let mut left = symlink("link", Some("target"), None);
    left.size = 1;
    left.permissions.readonly = true;
    let mut right = symlink("link", Some("target"), Some(BASE_TIME));
    right.size = 999;

    assert!(one_difference(left, right).is_equal());

    let different = one_difference(
        symlink("link", Some("left-target"), Some(BASE_TIME)),
        symlink("link", Some("right-target"), Some(BASE_TIME)),
    );
    assert_eq!(
        different.conflict_reason(),
        Some(ConflictReason::SymlinkTargetMismatch)
    );

    for (left_target, right_target) in
        [(None, Some("target")), (Some("target"), None), (None, None)]
    {
        let missing = one_difference(
            symlink("link", left_target, Some(BASE_TIME)),
            symlink("link", right_target, Some(BASE_TIME)),
        );
        assert_eq!(
            missing.conflict_reason(),
            Some(ConflictReason::AmbiguousMetadata)
        );
    }
}

#[test]
fn retains_all_scan_issues_with_sides_in_stable_path_order() {
    let warning = |path| {
        ScanIssue::new(
            RelativePath::new(path).unwrap(),
            IssueSeverity::Warning,
            ScanIssueKind::UnsupportedSpecialFile,
            "unsupported",
        )
    };
    let error = |path| {
        ScanIssue::new(
            RelativePath::new(path).unwrap(),
            IssueSeverity::Error,
            ScanIssueKind::Read,
            "unreadable",
        )
    };
    let mut left = scan("left", Vec::new());
    let mut right = scan("right", Vec::new());
    left.issues = vec![error("z"), warning("b")];
    right.issues = vec![warning("a"), error("b")];

    let comparison = compare(&left, &right);

    assert!(comparison.has_structural_issues());
    assert_eq!(comparison.issues.len(), 4);
    assert_eq!(
        comparison
            .issues
            .iter()
            .map(|issue| (issue.path().to_string(), issue.side))
            .collect::<Vec<_>>(),
        [
            ("a".to_string(), ScanSide::Right),
            ("b".to_string(), ScanSide::Left),
            ("b".to_string(), ScanSide::Right),
            ("z".to_string(), ScanSide::Left),
        ]
    );
    assert_eq!(comparison.issues[0].issue.severity, IssueSeverity::Warning);
    assert!(!comparison.issues[0].is_structural());
    assert!(comparison.issues[2].is_structural());

    let warnings_only = compare(
        &Scan {
            issues: vec![warning("special")],
            ..scan("left", Vec::new())
        },
        &scan("right", Vec::new()),
    );
    assert!(!warnings_only.has_structural_issues());
}
