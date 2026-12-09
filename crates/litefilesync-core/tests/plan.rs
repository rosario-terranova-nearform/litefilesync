use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use litefilesync_core::{
    Action, ActionOrigin, CompareOptions, Comparison, ConflictReason, DeletionPolicy, Diff, DiffId,
    Entry, EntryKind, IssueSeverity, Mode, Plan, PlanError, PlanItem, PlanItemId,
    PortablePermissions, RelativePath, SafetyPolicy, ScanIssue, ScanIssueKind,
    StructuralConflictReason, VersioningOptions,
};

fn entry(path: &str, kind: EntryKind, size: u64) -> Entry {
    Entry {
        path: RelativePath::new(path).unwrap(),
        kind,
        size,
        mtime: Some(UNIX_EPOCH + Duration::from_secs(1)),
        symlink_target: (kind == EntryKind::Symlink).then(|| PathBuf::from("target")),
        content_hash: None,
        permissions: PortablePermissions::default(),
    }
}

fn file(path: &str, size: u64) -> Entry {
    entry(path, EntryKind::File, size)
}

fn comparison(differences: Vec<Diff>) -> Comparison {
    Comparison {
        left_root: PathBuf::from("left-root"),
        right_root: PathBuf::from("right-root"),
        options: CompareOptions::default(),
        differences,
        issues: Vec::new(),
    }
}

fn item(index: usize, proposed: Action, action: Action, origin: ActionOrigin) -> PlanItem {
    let index = u32::try_from(index).unwrap();
    PlanItem::new(
        PlanItemId::from_index(index),
        DiffId::from_index(index),
        proposed,
        action,
        origin,
    )
}

fn proposed(index: usize, action: Action) -> PlanItem {
    item(index, action, action, ActionOrigin::Proposed)
}

fn build_plan(differences: Vec<Diff>, items: Vec<PlanItem>) -> Result<Plan, PlanError> {
    Plan::new(
        comparison(differences),
        Mode::Mirror,
        SafetyPolicy::default(),
        items,
    )
}

#[test]
fn summary_distinguishes_all_action_categories_and_byte_totals() {
    let differences = vec![
        Diff::LeftOnly {
            left: file("new-right", 10),
        },
        Diff::RightOnly {
            right: file("new-left", 20),
        },
        Diff::NewerLeft {
            left: file("replace-right", 30),
            right: file("replace-right", 5),
        },
        Diff::NewerRight {
            left: file("replace-left", 7),
            right: file("replace-left", 40),
        },
        Diff::LeftOnly {
            left: file("delete-left", 11),
        },
        Diff::RightOnly {
            right: entry("delete-link", EntryKind::Symlink, 999),
        },
        Diff::LeftOnly {
            left: entry("new-directory", EntryKind::Directory, 4_096),
        },
        Diff::Equal {
            left: file("skip-pair", 50),
            right: file("skip-pair", 50),
        },
        Diff::Conflict {
            left: file("conflict", 60),
            right: file("conflict", 61),
            reason: ConflictReason::ContentWithinTolerance,
        },
        Diff::StructuralConflict {
            left: vec![file("Case", 100), file("case", 200)],
            right: vec![file("CASE", 300)],
            reason: StructuralConflictReason::CaseCollision,
        },
        Diff::LeftOnly {
            left: file("skip-left", 70),
        },
        Diff::RightOnly {
            right: entry("skip-right", EntryKind::Directory, 4_096),
        },
        Diff::Equal {
            left: file("forced-right", 80),
            right: file("forced-right", 80),
        },
        Diff::Equal {
            left: file("forced-left", 90),
            right: file("forced-left", 90),
        },
        Diff::LeftOnly {
            left: file("empty", 0),
        },
    ];
    let items = vec![
        proposed(0, Action::CopyToRight),
        proposed(1, Action::CopyToLeft),
        proposed(2, Action::CopyToRight),
        proposed(3, Action::CopyToLeft),
        proposed(4, Action::DeleteLeft),
        proposed(5, Action::DeleteRight),
        proposed(6, Action::CopyToRight),
        proposed(7, Action::Skip),
        proposed(8, Action::Skip),
        proposed(9, Action::Skip),
        proposed(10, Action::Skip),
        proposed(11, Action::Skip),
        item(
            12,
            Action::Skip,
            Action::CopyToRight,
            ActionOrigin::UserOverride,
        ),
        item(
            13,
            Action::Skip,
            Action::CopyToLeft,
            ActionOrigin::UserOverride,
        ),
        proposed(14, Action::CopyToRight),
    ];

    let plan = build_plan(differences, items).unwrap();
    let summary = plan.summary();

    assert_eq!(summary.copy_to_right.count, 3);
    assert_eq!(summary.copy_to_right.bytes, 10);
    assert_eq!(summary.copy_to_left.count, 1);
    assert_eq!(summary.copy_to_left.bytes, 20);
    assert_eq!(summary.replace_on_right.count, 2);
    assert_eq!(summary.replace_on_right.source_bytes, 110);
    assert_eq!(summary.replace_on_right.destination_bytes, 85);
    assert_eq!(summary.replace_on_left.count, 2);
    assert_eq!(summary.replace_on_left.source_bytes, 130);
    assert_eq!(summary.replace_on_left.destination_bytes, 97);
    assert_eq!(summary.delete_left.count, 1);
    assert_eq!(summary.delete_left.bytes, 11);
    assert_eq!(summary.delete_right.count, 1);
    assert_eq!(summary.delete_right.bytes, 0);
    assert_eq!(summary.conflicts, 1);
    assert_eq!(summary.structural_conflicts, 1);
    assert_eq!(summary.skips.left_only, 1);
    assert_eq!(summary.skips.right_only, 1);
    assert_eq!(summary.skips.paired, 1);
    assert_eq!(summary.overrides, 2);
    assert_eq!(plan.mode(), Mode::Mirror);
    assert_eq!(
        plan.safety_policy().deletion_policy(),
        DeletionPolicy::Versioning
    );
    assert_eq!(plan.item(PlanItemId::from_index(0)), plan.items().first());
    assert_eq!(
        plan.item_for_diff(DiffId::from_index(1)),
        plan.items().get(1)
    );
    assert!(plan.difference(DiffId::from_index(14)).is_some());
    assert!(plan.item(PlanItemId::from_index(15)).is_none());
}

#[test]
fn byte_counters_support_large_files_and_reject_overflow() {
    let large = u64::from(u32::MAX) + 10;
    let plan = build_plan(
        vec![
            Diff::LeftOnly {
                left: file("large", large),
            },
            Diff::LeftOnly {
                left: file("small", 1),
            },
        ],
        vec![
            proposed(0, Action::CopyToRight),
            proposed(1, Action::CopyToRight),
        ],
    )
    .unwrap();
    assert_eq!(plan.summary().copy_to_right.bytes, large + 1);

    let overflow = build_plan(
        vec![
            Diff::LeftOnly {
                left: file("maximum", u64::MAX),
            },
            Diff::LeftOnly {
                left: file("overflow", 1),
            },
        ],
        vec![
            proposed(0, Action::CopyToRight),
            proposed(1, Action::CopyToRight),
        ],
    );
    assert_eq!(overflow.unwrap_err(), PlanError::SummaryOverflow);
}

#[test]
fn validates_item_ids_origins_and_legal_row_actions() {
    let left_only = || Diff::LeftOnly {
        left: file("left", 1),
    };
    let count = build_plan(vec![left_only()], Vec::new()).unwrap_err();
    assert_eq!(
        count,
        PlanError::ItemCount {
            expected: 1,
            actual: 0
        }
    );

    let invalid_id = build_plan(
        vec![left_only()],
        vec![PlanItem::proposed(
            PlanItemId::from_index(1),
            DiffId::from_index(0),
            Action::CopyToRight,
        )],
    )
    .unwrap_err();
    assert!(matches!(invalid_id, PlanError::InvalidItemId { .. }));

    let invalid_diff = build_plan(
        vec![left_only()],
        vec![PlanItem::proposed(
            PlanItemId::from_index(0),
            DiffId::from_index(1),
            Action::CopyToRight,
        )],
    )
    .unwrap_err();
    assert!(matches!(invalid_diff, PlanError::InvalidDiffId { .. }));

    let invalid_origin = build_plan(
        vec![left_only()],
        vec![item(
            0,
            Action::Skip,
            Action::CopyToRight,
            ActionOrigin::Proposed,
        )],
    )
    .unwrap_err();
    assert_eq!(
        invalid_origin,
        PlanError::InvalidOrigin {
            item: PlanItemId::from_index(0)
        }
    );

    let same_override = build_plan(
        vec![left_only()],
        vec![item(
            0,
            Action::CopyToRight,
            Action::CopyToRight,
            ActionOrigin::UserOverride,
        )],
    )
    .unwrap_err();
    assert!(matches!(same_override, PlanError::InvalidOrigin { .. }));

    let illegal_delete = build_plan(
        vec![Diff::Equal {
            left: file("both", 1),
            right: file("both", 1),
        }],
        vec![proposed(0, Action::DeleteLeft)],
    )
    .unwrap_err();
    assert!(matches!(illegal_delete, PlanError::InvalidAction { .. }));

    let illegal_proposal = build_plan(
        vec![Diff::Equal {
            left: file("both", 1),
            right: file("both", 1),
        }],
        vec![item(
            0,
            Action::DeleteLeft,
            Action::Skip,
            ActionOrigin::UserOverride,
        )],
    )
    .unwrap_err();
    assert!(matches!(
        illegal_proposal,
        PlanError::InvalidAction {
            action: Action::DeleteLeft,
            ..
        }
    ));

    let structural = Diff::StructuralConflict {
        left: vec![file("Name", 1)],
        right: vec![file("name", 1)],
        reason: StructuralConflictReason::AmbiguousCase,
    };
    let forced = build_plan(
        vec![structural.clone()],
        vec![proposed(0, Action::CopyToRight)],
    )
    .unwrap_err();
    assert!(matches!(forced, PlanError::InvalidAction { .. }));
    assert!(build_plan(vec![structural], vec![proposed(0, Action::Skip)]).is_ok());
}

#[test]
fn structural_scan_issues_block_planning_but_warnings_do_not() {
    let difference = Diff::LeftOnly {
        left: file("file", 1),
    };
    let mut with_error = comparison(vec![difference.clone()]);
    with_error.issues.push(litefilesync_core::ComparisonIssue {
        side: litefilesync_core::ScanSide::Left,
        issue: ScanIssue::new(
            RelativePath::new("unreadable").unwrap(),
            IssueSeverity::Error,
            ScanIssueKind::Read,
            "denied",
        ),
    });
    let error = Plan::new(
        with_error,
        Mode::Update,
        SafetyPolicy::default(),
        vec![proposed(0, Action::CopyToRight)],
    )
    .unwrap_err();
    assert_eq!(error, PlanError::StructuralIssues);

    let mut with_warning = comparison(vec![difference]);
    with_warning
        .issues
        .push(litefilesync_core::ComparisonIssue {
            side: litefilesync_core::ScanSide::Right,
            issue: ScanIssue::unsupported_special_file(RelativePath::new("socket").unwrap()),
        });
    assert!(Plan::new(
        with_warning,
        Mode::Update,
        SafetyPolicy::default(),
        vec![proposed(0, Action::CopyToRight)],
    )
    .is_ok());
}

#[test]
fn plan_owns_comparison_snapshots_without_duplicating_them_in_items() {
    let mut left = file("Dir/File", 123);
    left.content_hash = Some(blake3::hash(b"left"));
    left.permissions = PortablePermissions {
        readonly: true,
        unix_mode: Some(0o751),
    };
    left.mtime = Some(UNIX_EPOCH + Duration::from_secs(123_456));
    let mut right = file("dir/file", 456);
    right.content_hash = Some(blake3::hash(b"right"));
    let expected_left = left.clone();
    let expected_right = right.clone();
    let plan = build_plan(
        vec![
            Diff::Equal { left, right },
            Diff::Equal {
                left: entry("link", EntryKind::Symlink, 999),
                right: entry("link", EntryKind::Symlink, 888),
            },
        ],
        vec![
            item(
                0,
                Action::Skip,
                Action::CopyToRight,
                ActionOrigin::UserOverride,
            ),
            proposed(1, Action::Skip),
        ],
    )
    .unwrap();

    let retained = plan.difference(DiffId::from_index(0)).unwrap();
    assert_eq!(retained.left(), Some(&expected_left));
    assert_eq!(retained.right(), Some(&expected_right));
    assert_eq!(
        retained.left().unwrap().path.as_path(),
        Path::new("Dir/File")
    );
    assert_eq!(
        retained.right().unwrap().path.as_path(),
        Path::new("dir/file")
    );
    assert_eq!(plan.comparison().left_root, PathBuf::from("left-root"));
    assert_eq!(
        plan.difference(DiffId::from_index(1))
            .unwrap()
            .left()
            .unwrap()
            .symlink_target,
        Some(PathBuf::from("target"))
    );
    assert_eq!(plan.items()[0].diff_id(), DiffId::from_index(0));
}

#[test]
fn versioning_defaults_are_safe_and_overrides_are_absolute_and_lazy() {
    let safety = SafetyPolicy::default();
    assert_eq!(safety.deletion_policy(), DeletionPolicy::Versioning);
    assert_eq!(safety.versioning().left(), None);
    assert_eq!(safety.versioning().right(), None);

    let temporary = tempfile::tempdir().unwrap();
    let left = temporary.path().join("left-backup");
    let right = temporary.path().join("right-backup");
    let options = VersioningOptions::new(Some(left.clone()), Some(right.clone())).unwrap();
    assert_eq!(options.left(), Some(left.as_path()));
    assert_eq!(options.right(), Some(right.as_path()));
    assert!(!left.exists());
    assert!(!right.exists());

    let relative = VersioningOptions::new(Some(PathBuf::from("relative")), None).unwrap_err();
    assert!(matches!(relative, PlanError::RelativeVersioningPath { .. }));
}

#[cfg(unix)]
#[test]
fn versioning_paths_preserve_non_utf8_values() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let temporary = tempfile::tempdir().unwrap();
    let path = temporary
        .path()
        .join(OsString::from_vec(b"backup-\xff".to_vec()));
    let options = VersioningOptions::new(Some(path.clone()), None).unwrap();

    assert_eq!(options.left(), Some(path.as_path()));
    assert!(!path.exists());
}
