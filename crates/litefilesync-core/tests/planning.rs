use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use litefilesync_core::{
    Action, ActionOrigin, CompareOptions, Comparison, ConflictReason, DeletionPolicy, Diff, DiffId,
    Entry, EntryKind, Mode, PermanentDeletionApproval, Plan, PlanError, PlanItemId,
    PortablePermissions, RelativePath, SafetyPolicy, StructuralConflictReason, VersioningOptions,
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

fn file(path: &str) -> Entry {
    entry(path, EntryKind::File, 10)
}

fn comparison(differences: Vec<Diff>) -> Comparison {
    Comparison {
        left_root: PathBuf::from("left"),
        right_root: PathBuf::from("right"),
        options: CompareOptions::default(),
        differences,
        issues: Vec::new(),
    }
}

fn matrix_differences() -> Vec<Diff> {
    vec![
        Diff::LeftOnly { left: file("left") },
        Diff::RightOnly {
            right: file("right"),
        },
        Diff::NewerLeft {
            left: file("newer-left"),
            right: file("newer-left"),
        },
        Diff::NewerRight {
            left: file("newer-right"),
            right: file("newer-right"),
        },
        Diff::Conflict {
            left: file("conflict"),
            right: file("conflict"),
            reason: ConflictReason::ContentWithinTolerance,
        },
        Diff::Equal {
            left: file("equal"),
            right: file("equal"),
        },
    ]
}

fn actions(plan: &Plan) -> Vec<Action> {
    plan.items().iter().map(|item| item.action()).collect()
}

#[test]
fn automatic_plans_apply_the_complete_mirror_and_update_matrices() {
    let mirror = Plan::automatic(
        comparison(matrix_differences()),
        Mode::Mirror,
        SafetyPolicy::default(),
    )
    .unwrap();
    assert_eq!(
        actions(&mirror),
        vec![
            Action::CopyToRight,
            Action::DeleteRight,
            Action::CopyToRight,
            Action::CopyToRight,
            Action::Skip,
            Action::Skip,
        ]
    );

    let update = Plan::automatic(
        comparison(matrix_differences()),
        Mode::Update,
        SafetyPolicy::default(),
    )
    .unwrap();
    assert_eq!(
        actions(&update),
        vec![
            Action::CopyToRight,
            Action::Skip,
            Action::CopyToRight,
            Action::Skip,
            Action::Skip,
            Action::Skip,
        ]
    );
    assert!(update.items().iter().all(|item| {
        item.origin() == ActionOrigin::Proposed && item.proposed_action() == item.action()
    }));
}

#[test]
fn nonempty_directories_follow_descendant_edits_without_losing_summary_totals() {
    let differences = vec![
        Diff::LeftOnly {
            left: entry("dir", EntryKind::Directory, 0),
        },
        Diff::LeftOnly {
            left: entry("dir/nested", EntryKind::Directory, 0),
        },
        Diff::LeftOnly {
            left: file("dir/nested/file"),
        },
        Diff::LeftOnly {
            left: entry("empty", EntryKind::Directory, 0),
        },
    ];
    let mut plan = Plan::automatic(
        comparison(differences),
        Mode::Mirror,
        SafetyPolicy::default(),
    )
    .unwrap();
    let original_summary = *plan.summary();

    assert_eq!(plan.items()[0].origin(), ActionOrigin::Derived);
    assert_eq!(plan.items()[1].origin(), ActionOrigin::Derived);
    assert_eq!(plan.items()[0].action(), Action::CopyToRight);
    assert_eq!(plan.items()[2].origin(), ActionOrigin::Proposed);
    assert_eq!(plan.items()[3].origin(), ActionOrigin::Proposed);
    assert_eq!(
        plan.set_action(PlanItemId::from_index(0), Action::Skip),
        Err(PlanError::NonemptyDirectory {
            item: PlanItemId::from_index(0)
        })
    );

    plan.set_action(PlanItemId::from_index(2), Action::DeleteLeft)
        .unwrap();
    assert_eq!(plan.items()[0].action(), Action::DeleteLeft);
    assert_eq!(plan.items()[1].action(), Action::DeleteLeft);
    assert_eq!(plan.summary().delete_left.count, 3);
    assert_eq!(plan.summary().delete_left.bytes, 10);
    assert_eq!(plan.summary().copy_to_right.count, 1);
    assert_eq!(plan.summary().overrides, 1);

    plan.set_action(PlanItemId::from_index(2), Action::Skip)
        .unwrap();
    assert_eq!(plan.items()[0].action(), Action::Skip);
    assert_eq!(plan.items()[1].action(), Action::Skip);
    assert_eq!(plan.summary().delete_left.count, 0);
    assert_eq!(plan.summary().skips.left_only, 3);
    assert_eq!(plan.summary().copy_to_right.count, 1);

    plan.set_action(PlanItemId::from_index(2), Action::CopyToRight)
        .unwrap();
    assert_eq!(plan.items()[2].origin(), ActionOrigin::Proposed);
    assert_eq!(*plan.summary(), original_summary);

    for _ in 0..3 {
        plan.set_action(PlanItemId::from_index(2), Action::DeleteLeft)
            .unwrap();
        plan.set_action(PlanItemId::from_index(2), Action::DeleteLeft)
            .unwrap();
        plan.set_action(PlanItemId::from_index(2), Action::CopyToRight)
            .unwrap();
    }
    assert_eq!(*plan.summary(), original_summary);
}

#[test]
fn override_matrix_covers_orphans_equal_rows_and_ordinary_conflicts() {
    let differences = vec![
        Diff::LeftOnly { left: file("left") },
        Diff::RightOnly {
            right: file("right"),
        },
        Diff::Equal {
            left: file("equal"),
            right: file("equal"),
        },
        Diff::Conflict {
            left: file("conflict"),
            right: file("conflict"),
            reason: ConflictReason::ContentWithinTolerance,
        },
        Diff::StructuralConflict {
            left: vec![file("Name")],
            right: vec![file("name")],
            reason: StructuralConflictReason::AmbiguousCase,
        },
    ];
    let mut plan = Plan::automatic(
        comparison(differences),
        Mode::Update,
        SafetyPolicy::default(),
    )
    .unwrap();

    plan.set_action(PlanItemId::from_index(0), Action::DeleteLeft)
        .unwrap();
    plan.set_action(PlanItemId::from_index(1), Action::DeleteRight)
        .unwrap();
    plan.set_action(PlanItemId::from_index(2), Action::CopyToLeft)
        .unwrap();
    plan.set_action(PlanItemId::from_index(3), Action::CopyToRight)
        .unwrap();
    assert_eq!(plan.summary().overrides, 4);
    assert_eq!(plan.summary().conflicts, 0);
    assert_eq!(plan.summary().structural_conflicts, 1);

    assert!(matches!(
        plan.set_action(PlanItemId::from_index(2), Action::DeleteLeft),
        Err(PlanError::InvalidAction { .. })
    ));
    assert!(matches!(
        plan.set_action(PlanItemId::from_index(4), Action::CopyToRight),
        Err(PlanError::InvalidAction { .. })
    ));
    assert!(matches!(
        plan.set_action(PlanItemId::from_index(99), Action::Skip),
        Err(PlanError::UnknownItem { .. })
    ));

    let approved = plan.approve().unwrap();
    assert_eq!(approved.items()[2].origin(), ActionOrigin::UserOverride);
    assert_eq!(approved.items()[4].action(), Action::Skip);
    assert_eq!(
        approved
            .difference(DiffId::from_index(0))
            .unwrap()
            .path()
            .as_path(),
        Path::new("left")
    );
}

#[test]
fn structural_conflict_descendants_are_skipped_and_cannot_be_overridden() {
    let differences = vec![
        Diff::StructuralConflict {
            left: vec![entry("Dir", EntryKind::Directory, 0)],
            right: vec![entry("dir", EntryKind::Directory, 0)],
            reason: StructuralConflictReason::AmbiguousCase,
        },
        Diff::LeftOnly {
            left: file("Dir/new"),
        },
        Diff::RightOnly {
            right: file("dir/old"),
        },
    ];
    let mut plan = Plan::automatic(
        comparison(differences),
        Mode::Mirror,
        SafetyPolicy::default(),
    )
    .unwrap();

    assert_eq!(
        actions(&plan),
        vec![Action::Skip, Action::Skip, Action::Skip]
    );
    assert_eq!(plan.summary().copy_to_right.count, 0);
    assert_eq!(plan.summary().delete_right.count, 0);
    assert_eq!(plan.summary().structural_conflicts, 1);
    assert_eq!(plan.summary().skips.left_only, 1);
    assert_eq!(plan.summary().skips.right_only, 1);
    assert_eq!(
        plan.set_action(PlanItemId::from_index(1), Action::CopyToRight),
        Err(PlanError::StructuralAncestor {
            item: PlanItemId::from_index(1)
        })
    );
    assert_eq!(
        plan.set_action(PlanItemId::from_index(2), Action::DeleteRight),
        Err(PlanError::StructuralAncestor {
            item: PlanItemId::from_index(2)
        })
    );
}

#[test]
fn permanent_deletion_has_a_separate_explicit_approval_boundary() {
    let plan = || {
        Plan::automatic(
            comparison(vec![Diff::RightOnly {
                right: file("right"),
            }]),
            Mode::Mirror,
            SafetyPolicy::new(DeletionPolicy::Permanent, VersioningOptions::default()),
        )
        .unwrap()
    };

    assert_eq!(
        plan().approve().unwrap_err(),
        PlanError::PermanentApprovalRequired
    );
    assert_eq!(
        PermanentDeletionApproval::new("delete").unwrap_err(),
        PlanError::InvalidPermanentConfirmation
    );
    let approval = PermanentDeletionApproval::new("DELETE").unwrap();
    let approved = plan().approve_permanent(approval).unwrap();
    assert_eq!(
        approved.safety_policy().deletion_policy(),
        DeletionPolicy::Permanent
    );

    let ordinary = Plan::automatic(
        comparison(Vec::new()),
        Mode::Mirror,
        SafetyPolicy::default(),
    )
    .unwrap();
    assert_eq!(
        ordinary
            .approve_permanent(PermanentDeletionApproval::new("DELETE").unwrap())
            .unwrap_err(),
        PlanError::UnexpectedPermanentApproval
    );
}

#[test]
fn planning_and_approval_create_no_backup_artifacts() {
    let temporary = tempfile::tempdir().unwrap();
    let backup = temporary.path().join("backup");
    let mut comparison = comparison(vec![Diff::LeftOnly { left: file("file") }]);
    comparison.left_root = temporary.path().join("left");
    comparison.right_root = temporary.path().join("right");
    let plan = Plan::automatic(
        comparison,
        Mode::Mirror,
        SafetyPolicy::new(
            DeletionPolicy::Versioning,
            VersioningOptions::new(Some(backup.clone()), None).unwrap(),
        ),
    )
    .unwrap();
    assert!(!backup.exists());
    let approved = plan.approve().unwrap();
    assert_eq!(approved.summary().copy_to_right.count, 1);
    assert!(!backup.exists());
}
