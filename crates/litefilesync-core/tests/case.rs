use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use litefilesync_core::{
    compare_with_options, detect_case_sensitivity, CaseSensitivity, CaseSensitivityCapability,
    CompareOptions, Comparison, Diff, Entry, EntryKind, PortablePermissions, RelativePath, Scan,
    StructuralConflictReason,
};

fn file(path: impl Into<PathBuf>) -> Entry {
    Entry {
        path: RelativePath::new(path.into()).unwrap(),
        kind: EntryKind::File,
        size: 0,
        mtime: Some(UNIX_EPOCH + std::time::Duration::from_secs(1)),
        symlink_target: None,
        content_hash: None,
        permissions: PortablePermissions::default(),
    }
}

fn scan(root: impl Into<PathBuf>, entries: Vec<Entry>) -> Scan {
    Scan {
        root: root.into(),
        entries,
        issues: Vec::new(),
    }
}

fn compare(left: &Scan, right: &Scan, case_sensitivity: CaseSensitivity) -> Comparison {
    compare_with_options(
        left,
        right,
        &CompareOptions {
            case_sensitivity,
            ..CompareOptions::default()
        },
    )
}

fn paths(comparison: &Comparison) -> Vec<&Path> {
    comparison
        .differences
        .iter()
        .map(|difference| difference.path().as_path())
        .collect()
}

#[test]
fn explicit_sensitive_mode_keeps_case_distinct_paths_separate() {
    let left = scan(
        "missing-sensitive-left",
        vec![file("Readme"), file("README")],
    );
    let right = scan("missing-sensitive-right", vec![file("readme")]);

    let comparison = compare(&left, &right, CaseSensitivity::Sensitive);

    assert_eq!(
        paths(&comparison),
        [
            Path::new("README"),
            Path::new("Readme"),
            Path::new("readme")
        ]
    );
    assert!(matches!(comparison.differences[0], Diff::LeftOnly { .. }));
    assert!(matches!(comparison.differences[1], Diff::LeftOnly { .. }));
    assert!(matches!(comparison.differences[2], Diff::RightOnly { .. }));
}

#[test]
fn explicit_insensitive_mode_preserves_both_path_spellings() {
    let left = scan("missing-insensitive-left", vec![file("Dir/File.TXT")]);
    let right = scan("missing-insensitive-right", vec![file("dir/file.txt")]);

    let comparison = compare(&left, &right, CaseSensitivity::Insensitive);

    assert_eq!(comparison.differences.len(), 1);
    assert!(comparison.differences[0].is_equal());
    assert_eq!(
        comparison.differences[0].left().unwrap().path.as_path(),
        Path::new("Dir/File.TXT")
    );
    assert_eq!(
        comparison.differences[0].right().unwrap().path.as_path(),
        Path::new("dir/file.txt")
    );
}

#[test]
fn insensitive_mode_retains_every_entry_in_a_case_collision() {
    let left = scan(
        "missing-collision-left",
        vec![file("Readme"), file("README")],
    );
    let right = scan("missing-collision-right", vec![file("readme")]);

    let comparison = compare(&left, &right, CaseSensitivity::Insensitive);

    assert_eq!(comparison.differences.len(), 1);
    let difference = &comparison.differences[0];
    assert_eq!(
        difference.structural_conflict_reason(),
        Some(StructuralConflictReason::CaseCollision)
    );
    assert_eq!(difference.left_entries().len(), 2);
    assert_eq!(difference.right_entries().len(), 1);
    assert_eq!(
        difference.left_entries()[0].path.as_path(),
        Path::new("README")
    );
    assert_eq!(
        difference.left_entries()[1].path.as_path(),
        Path::new("Readme")
    );
}

#[test]
fn unknown_auto_behavior_conflicts_only_ambiguous_case_associations() {
    let left = scan(
        "missing-unknown-auto-left",
        vec![file("Exact"), file("Name"), file("orphan")],
    );
    let right = scan(
        "missing-unknown-auto-right",
        vec![file("Exact"), file("name")],
    );

    let comparison = compare(&left, &right, CaseSensitivity::Auto);

    assert_eq!(comparison.differences.len(), 3);
    assert!(comparison
        .differences
        .iter()
        .find(|difference| difference.path().as_path() == Path::new("Exact"))
        .unwrap()
        .is_equal());
    let ambiguous = comparison
        .differences
        .iter()
        .find(|difference| difference.path().as_path() == Path::new("Name"))
        .unwrap();
    assert_eq!(
        ambiguous.structural_conflict_reason(),
        Some(StructuralConflictReason::AmbiguousCase)
    );
    assert!(comparison
        .differences
        .iter()
        .any(|difference| matches!(difference, Diff::LeftOnly { left } if left.path.as_path() == Path::new("orphan"))));
}

#[test]
fn insensitive_matching_does_not_apply_unicode_normalization() {
    let left = scan("missing-normalization-left", vec![file("é")]);
    let right = scan("missing-normalization-right", vec![file("e\u{301}")]);

    let comparison = compare(&left, &right, CaseSensitivity::Insensitive);

    assert_eq!(comparison.differences.len(), 2);
    assert!(comparison
        .differences
        .iter()
        .any(|difference| matches!(difference, Diff::LeftOnly { .. })));
    assert!(comparison
        .differences
        .iter()
        .any(|difference| matches!(difference, Diff::RightOnly { .. })));
}

#[cfg(unix)]
#[test]
fn insensitive_matching_preserves_non_utf8_native_paths() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let left_path = PathBuf::from(OsString::from_vec(b"A\xff".to_vec()));
    let right_path = PathBuf::from(OsString::from_vec(b"a\xff".to_vec()));
    let different_path = PathBuf::from(OsString::from_vec(b"a\xfe".to_vec()));
    let left = scan("missing-non-utf8-left", vec![file(left_path.clone())]);
    let right = scan(
        "missing-non-utf8-right",
        vec![file(right_path.clone()), file(different_path)],
    );

    let comparison = compare(&left, &right, CaseSensitivity::Insensitive);

    assert!(comparison
        .differences
        .iter()
        .all(|difference| !difference.is_structural_conflict()));
    let pair = comparison
        .differences
        .iter()
        .find(|difference| difference.left().is_some() && difference.right().is_some())
        .unwrap();
    assert_eq!(pair.left().unwrap().path.as_path(), left_path);
    assert_eq!(pair.right().unwrap().path.as_path(), right_path);
}

#[test]
fn collisions_include_exact_pairs_extras_and_one_sided_groups() {
    let exact_plus_extra = compare(
        &scan(
            "missing-exact-collision-left",
            vec![file("Name"), file("NAME")],
        ),
        &scan("missing-exact-collision-right", vec![file("Name")]),
        CaseSensitivity::Insensitive,
    );
    assert_eq!(exact_plus_extra.differences.len(), 1);
    assert_eq!(
        exact_plus_extra.differences[0].structural_conflict_reason(),
        Some(StructuralConflictReason::CaseCollision)
    );
    assert_eq!(exact_plus_extra.differences[0].left_entries().len(), 2);

    let one_sided = compare(
        &scan(
            "missing-one-sided-collision-left",
            vec![file("Name"), file("name")],
        ),
        &scan("missing-one-sided-collision-right", Vec::new()),
        CaseSensitivity::Auto,
    );
    assert_eq!(one_sided.differences.len(), 1);
    assert_eq!(
        one_sided.differences[0].structural_conflict_reason(),
        Some(StructuralConflictReason::CaseCollision)
    );
    assert!(one_sided.differences[0].right_entries().is_empty());
}

#[test]
fn parent_components_participate_in_case_matching_and_order_is_deterministic() {
    let left = scan(
        "missing-parent-left",
        vec![file("Z/file"), file("A/file"), file("A/other")],
    );
    let right = scan(
        "missing-parent-right",
        vec![file("a/FILE"), file("z/FILE"), file("a/OTHER")],
    );

    let comparison = compare(&left, &right, CaseSensitivity::Insensitive);
    assert_eq!(comparison.differences.len(), 3);
    assert!(comparison.differences.iter().all(Diff::is_equal));
    assert!(comparison.differences.iter().any(|difference| {
        difference.left().unwrap().path.as_path() == Path::new("A/file")
            && difference.right().unwrap().path.as_path() == Path::new("a/FILE")
    }));

    for _ in 0..5 {
        assert_eq!(
            compare(&left, &right, CaseSensitivity::Insensitive),
            comparison
        );
    }
}

#[test]
fn case_aware_hashing_uses_each_sides_actual_spelling() {
    let temporary = tempfile::tempdir().unwrap();
    let left_root = temporary.path().join("left");
    let right_root = temporary.path().join("right");
    fs::create_dir_all(left_root.join("Dir")).unwrap();
    fs::create_dir_all(right_root.join("dir")).unwrap();
    fs::write(left_root.join("Dir/File.txt"), b"same content").unwrap();
    fs::write(right_root.join("dir/FILE.TXT"), b"same content").unwrap();
    let left = litefilesync_core::scan(&left_root).unwrap();
    let right = litefilesync_core::scan(&right_root).unwrap();

    let comparison = compare_with_options(
        &left,
        &right,
        &CompareOptions {
            hash: true,
            case_sensitivity: CaseSensitivity::Insensitive,
            ..CompareOptions::default()
        },
    );

    assert!(comparison.issues.is_empty());
    assert!(comparison.differences.iter().all(Diff::is_equal));
    let pair = comparison
        .differences
        .iter()
        .find(|difference| difference.left().unwrap().kind == EntryKind::File)
        .unwrap();
    assert_eq!(
        pair.left().unwrap().path.as_path(),
        Path::new("Dir/File.txt")
    );
    assert_eq!(
        pair.right().unwrap().path.as_path(),
        Path::new("dir/FILE.TXT")
    );
    assert!(pair.left().unwrap().content_hash.is_some());
    assert!(pair.right().unwrap().content_hash.is_some());
}

#[test]
fn ambiguous_and_colliding_groups_are_not_hashed() {
    let left = scan(
        "missing-hash-conflict-left",
        vec![file("Name"), file("NAME")],
    );
    let right = scan("missing-hash-conflict-right", vec![file("name")]);
    let comparison = compare_with_options(
        &left,
        &right,
        &CompareOptions {
            hash: true,
            case_sensitivity: CaseSensitivity::Auto,
            ..CompareOptions::default()
        },
    );

    assert_eq!(comparison.differences.len(), 1);
    assert!(comparison.differences[0].is_structural_conflict());
    assert!(comparison.issues.is_empty());
    assert!(comparison.differences[0]
        .left_entries()
        .iter()
        .chain(comparison.differences[0].right_entries())
        .all(|entry| entry.content_hash.is_none()));
}

#[test]
fn auto_detection_is_read_only_and_comparison_follows_reliable_results() {
    let temporary = tempfile::tempdir().unwrap();
    let left_root = temporary.path().join("left");
    let right_root = temporary.path().join("right");
    fs::create_dir(&left_root).unwrap();
    fs::create_dir(&right_root).unwrap();
    let left_capability = detect_case_sensitivity(&left_root);
    let right_capability = detect_case_sensitivity(&right_root);

    if left_capability == CaseSensitivityCapability::Unknown
        || right_capability == CaseSensitivityCapability::Unknown
    {
        eprintln!(
            "auto detection is unavailable for this filesystem; checking conservative conflicts"
        );
    }

    let left = scan(&left_root, vec![file("Name")]);
    let right = scan(&right_root, vec![file("name")]);
    let comparison = compare(&left, &right, CaseSensitivity::Auto);

    if left_capability == CaseSensitivityCapability::Insensitive
        || right_capability == CaseSensitivityCapability::Insensitive
    {
        assert!(comparison.differences[0].is_equal());
    } else if left_capability == CaseSensitivityCapability::Sensitive
        && right_capability == CaseSensitivityCapability::Sensitive
    {
        assert_eq!(comparison.differences.len(), 2);
    } else {
        assert_eq!(
            comparison.differences[0].structural_conflict_reason(),
            Some(StructuralConflictReason::AmbiguousCase)
        );
    }

    assert_eq!(fs::read_dir(&left_root).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&right_root).unwrap().count(), 0);
}
