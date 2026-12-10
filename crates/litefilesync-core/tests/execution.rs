use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use filetime::FileTime;
use litefilesync_core::{
    compare_with_options, scan, ActionErrorKind, ActionExecutor, ActionStatus, ApprovedPlan,
    CaseSensitivity, CompareOptions, DeletionPolicy, Mode, PermanentDeletionApproval, Plan,
    PlanItemId, SafetyPolicy, Scan, VersioningOptions,
};
use tempfile::TempDir;

const BASE_MTIME: i64 = 1_700_000_000;

struct Roots {
    _temporary: TempDir,
    temporary: PathBuf,
    left: PathBuf,
    right: PathBuf,
}

fn roots() -> Roots {
    let temporary = tempfile::tempdir().unwrap();
    let left = temporary.path().join("left");
    let right = temporary.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    Roots {
        temporary: temporary.path().to_path_buf(),
        _temporary: temporary,
        left,
        right,
    }
}

fn set_mtime(path: &Path, seconds: i64) {
    let mtime = SystemTime::from(FileTime::from_unix_time(seconds, 0));
    fs::set_times(path, fs::FileTimes::new().set_modified(mtime)).unwrap();
}

fn scan_pair(left: &Path, right: &Path) -> (Scan, Scan) {
    (scan(left).unwrap(), scan(right).unwrap())
}

fn approved_with_safety(
    left: &Path,
    right: &Path,
    mode: Mode,
    safety: SafetyPolicy,
    hash: bool,
) -> Plan {
    let (left, right) = scan_pair(left, right);
    let comparison = compare_with_options(
        &left,
        &right,
        &CompareOptions {
            hash,
            case_sensitivity: CaseSensitivity::Sensitive,
            ..CompareOptions::default()
        },
    );
    Plan::automatic(comparison, mode, safety).unwrap()
}

fn approved(left: &Path, right: &Path, mode: Mode, hash: bool) -> ApprovedPlan {
    approved_with_safety(left, right, mode, SafetyPolicy::default(), hash)
        .approve()
        .unwrap()
}

fn item_at(plan: &ApprovedPlan, path: &str) -> PlanItemId {
    plan.items()
        .iter()
        .find(|item| plan.difference(item.diff_id()).unwrap().path().as_path() == Path::new(path))
        .unwrap_or_else(|| panic!("missing plan item for {path}"))
        .id()
}

fn only_run_directory(backup: &Path) -> PathBuf {
    let entries = fs::read_dir(backup)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(entries.len(), 1, "expected one per-run backup directory");
    entries[0].path()
}

#[test]
fn atomic_copies_preserve_metadata_parents_and_replaced_versioned_data() {
    let roots = roots();
    fs::create_dir(roots.left.join("dir")).unwrap();
    fs::create_dir(roots.right.join("dir")).unwrap();
    fs::write(roots.left.join("dir/file"), b"new contents").unwrap();
    fs::write(roots.right.join("dir/file"), b"old contents").unwrap();
    set_mtime(&roots.left.join("dir/file"), BASE_MTIME + 10);
    set_mtime(&roots.right.join("dir/file"), BASE_MTIME);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            roots.left.join("dir/file"),
            fs::Permissions::from_mode(0o751),
        )
        .unwrap();
    }
    fs::create_dir(roots.left.join("new-parent")).unwrap();
    fs::write(roots.left.join("new-parent/child"), b"child").unwrap();
    set_mtime(&roots.left.join("new-parent/child"), BASE_MTIME);

    let plan = approved(&roots.left, &roots.right, Mode::Mirror, true);
    let replacement = item_at(&plan, "dir/file");
    let implicit_parent = item_at(&plan, "new-parent/child");
    let right_backup = roots.temporary.join("right.litefilesync-backup");
    let mut executor = ActionExecutor::new(&plan).unwrap();
    assert!(!right_backup.exists());

    // Execute the child without its derived parent row to exercise implicit creation.
    let child = executor.execute_item(implicit_parent);
    assert_eq!(child.status, ActionStatus::Completed, "{child:?}");
    assert_eq!(
        fs::read(roots.right.join("new-parent/child")).unwrap(),
        b"child"
    );

    let replaced = executor.execute_item(replacement);
    assert_eq!(replaced.status, ActionStatus::Completed, "{replaced:?}");
    assert_eq!(
        fs::read(roots.right.join("dir/file")).unwrap(),
        b"new contents"
    );
    assert_eq!(
        fs::metadata(roots.right.join("dir/file"))
            .unwrap()
            .modified()
            .unwrap(),
        fs::metadata(roots.left.join("dir/file"))
            .unwrap()
            .modified()
            .unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(roots.right.join("dir/file"))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o751
        );
    }

    let run = only_run_directory(&right_backup);
    assert_eq!(
        fs::read(run.join("dir/file")).unwrap(),
        b"old contents",
        "replacement must retain the old destination at its relative path"
    );
    let temporary_entries = fs::read_dir(roots.right.join("dir"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().contains(".litefilesync-"))
        .count();
    assert_eq!(temporary_entries, 0);
}

#[test]
fn changed_sources_destinations_and_unexpected_destinations_are_skipped() {
    let roots = roots();
    fs::write(roots.left.join("source"), b"before").unwrap();
    set_mtime(&roots.left.join("source"), BASE_MTIME);
    let plan = approved(&roots.left, &roots.right, Mode::Mirror, false);
    let id = item_at(&plan, "source");
    fs::write(roots.left.join("source"), b"changed").unwrap();
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Skipped);
    assert_eq!(result.error.unwrap().kind, ActionErrorKind::SourceChanged);
    assert!(!roots.right.join("source").exists());

    fs::write(roots.left.join("unexpected"), b"source").unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror, false);
    let id = item_at(&plan, "unexpected");
    fs::write(roots.right.join("unexpected"), b"external").unwrap();
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Skipped);
    assert_eq!(
        result.error.unwrap().kind,
        ActionErrorKind::DestinationUnexpectedlyPresent
    );
    assert_eq!(
        fs::read(roots.right.join("unexpected")).unwrap(),
        b"external"
    );

    fs::write(roots.left.join("replace"), b"left").unwrap();
    fs::write(roots.right.join("replace"), b"right").unwrap();
    set_mtime(&roots.left.join("replace"), BASE_MTIME + 10);
    set_mtime(&roots.right.join("replace"), BASE_MTIME);
    let plan = approved(&roots.left, &roots.right, Mode::Mirror, false);
    let id = item_at(&plan, "replace");
    fs::write(roots.right.join("replace"), b"external change").unwrap();
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Skipped);
    assert_eq!(
        result.error.unwrap().kind,
        ActionErrorKind::DestinationChanged
    );
    assert_eq!(
        fs::read(roots.right.join("replace")).unwrap(),
        b"external change"
    );
    assert!(!roots.temporary.join("right.litefilesync-backup").exists());
}

#[test]
fn deepest_first_versioned_deletion_preserves_relative_paths() {
    let roots = roots();
    fs::create_dir_all(roots.right.join("dir/nested")).unwrap();
    fs::create_dir(roots.right.join("dir/empty")).unwrap();
    fs::write(roots.right.join("dir/nested/file"), b"protected").unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror, false);
    let mut deletions = plan
        .items()
        .iter()
        .filter(|item| {
            item.action() == litefilesync_core::Action::DeleteRight
                && plan
                    .difference(item.diff_id())
                    .unwrap()
                    .path()
                    .as_path()
                    .starts_with(Path::new("dir"))
        })
        .map(|item| {
            (
                Reverse(
                    plan.difference(item.diff_id())
                        .unwrap()
                        .path()
                        .as_path()
                        .components()
                        .count(),
                ),
                item.id(),
            )
        })
        .collect::<Vec<_>>();
    deletions.sort_by_key(|(depth, _)| *depth);

    let mut executor = ActionExecutor::new(&plan).unwrap();
    for (_, id) in deletions {
        let result = executor.execute_item(id);
        assert_eq!(result.status, ActionStatus::Completed, "{result:?}");
    }
    assert_eq!(fs::read_dir(&roots.right).unwrap().count(), 0);
    let run = only_run_directory(&roots.temporary.join("right.litefilesync-backup"));
    assert_eq!(fs::read(run.join("dir/nested/file")).unwrap(), b"protected");
    assert!(run.join("dir/empty").is_dir());
    assert!(run.join("dir/nested").is_dir());
}

#[test]
fn a_new_directory_child_prevents_deletion_and_preexisting_temps_remain() {
    let roots = roots();
    fs::create_dir(roots.right.join("dir")).unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror, false);
    let id = item_at(&plan, "dir");
    let preexisting = roots.right.join(".litefilesync-copy-123-0.tmp");
    fs::write(&preexisting, b"not owned by this run").unwrap();
    fs::write(roots.right.join("dir/new-child"), b"new").unwrap();
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Skipped);
    assert_eq!(
        result.error.unwrap().kind,
        ActionErrorKind::DirectoryNotEmpty
    );
    assert_eq!(fs::read(roots.right.join("dir/new-child")).unwrap(), b"new");
    assert_eq!(fs::read(preexisting).unwrap(), b"not owned by this run");
}

#[cfg(unix)]
#[test]
fn symlink_copy_and_deletion_never_follow_the_referent() {
    let roots = roots();
    std::os::unix::fs::symlink("missing-target", roots.left.join("new-link")).unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror, false);
    let id = item_at(&plan, "new-link");
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Completed, "{result:?}");
    assert_eq!(
        fs::read_link(roots.right.join("new-link")).unwrap(),
        PathBuf::from("missing-target")
    );
    assert!(!roots.right.join("missing-target").exists());

    fs::write(roots.temporary.join("referent"), b"unchanged").unwrap();
    std::os::unix::fs::symlink(
        roots.temporary.join("referent"),
        roots.right.join("delete-link"),
    )
    .unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror, false);
    let id = item_at(&plan, "delete-link");
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Completed, "{result:?}");
    assert_eq!(
        fs::read(roots.temporary.join("referent")).unwrap(),
        b"unchanged"
    );
    let run = only_run_directory(&roots.temporary.join("right.litefilesync-backup"));
    assert_eq!(
        fs::read_link(run.join("delete-link")).unwrap(),
        roots.temporary.join("referent")
    );
}

#[test]
fn independent_versioning_paths_cover_both_roots_and_empty_directories_copy() {
    let roots = roots();
    fs::write(roots.left.join("left-file"), b"left").unwrap();
    fs::write(roots.right.join("right-file"), b"right").unwrap();
    fs::create_dir(roots.left.join("empty-directory")).unwrap();
    let left_backup = roots.temporary.join("custom-left-backup");
    let right_backup = roots.temporary.join("custom-right-backup");
    let safety = SafetyPolicy::new(
        DeletionPolicy::Versioning,
        VersioningOptions::new(Some(left_backup.clone()), Some(right_backup.clone())).unwrap(),
    );
    let mut plan = approved_with_safety(&roots.left, &roots.right, Mode::Mirror, safety, false);
    let left_id = plan
        .items()
        .iter()
        .find(|item| {
            plan.difference(item.diff_id()).unwrap().path().as_path() == Path::new("left-file")
        })
        .unwrap()
        .id();
    plan.set_action(left_id, litefilesync_core::Action::DeleteLeft)
        .unwrap();
    let plan = plan.approve().unwrap();
    let mut executor = ActionExecutor::new(&plan).unwrap();

    for path in ["left-file", "right-file", "empty-directory"] {
        let result = executor.execute_item(item_at(&plan, path));
        assert_eq!(result.status, ActionStatus::Completed, "{result:?}");
    }
    assert!(!roots.left.join("left-file").exists());
    assert!(!roots.right.join("right-file").exists());
    assert!(roots.right.join("empty-directory").is_dir());
    assert_eq!(
        fs::read(only_run_directory(&left_backup).join("left-file")).unwrap(),
        b"left"
    );
    assert_eq!(
        fs::read(only_run_directory(&right_backup).join("right-file")).unwrap(),
        b"right"
    );
}

#[test]
fn protection_failure_never_falls_back_to_permanent_deletion() {
    let roots = roots();
    fs::write(roots.right.join("file"), b"keep").unwrap();
    let invalid_backup = roots.temporary.join("not-a-directory");
    fs::write(&invalid_backup, b"blocking file").unwrap();
    let safety = SafetyPolicy::new(
        DeletionPolicy::Versioning,
        VersioningOptions::new(None, Some(invalid_backup)).unwrap(),
    );
    let plan = approved_with_safety(&roots.left, &roots.right, Mode::Mirror, safety, false)
        .approve()
        .unwrap();
    let id = item_at(&plan, "file");
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Failed);
    assert_eq!(result.error.unwrap().kind, ActionErrorKind::Protection);
    assert_eq!(fs::read(roots.right.join("file")).unwrap(), b"keep");
}

#[test]
fn overlapping_backup_paths_are_rejected_before_action_artifacts() {
    let roots = roots();
    fs::write(roots.right.join("file"), b"keep").unwrap();
    let backup = roots.left.join("backup");
    let safety = SafetyPolicy::new(
        DeletionPolicy::Versioning,
        VersioningOptions::new(Some(backup.clone()), None).unwrap(),
    );
    let plan = approved_with_safety(&roots.left, &roots.right, Mode::Mirror, safety, false)
        .approve()
        .unwrap();
    let error = ActionExecutor::new(&plan).err().unwrap();
    assert!(matches!(
        error,
        litefilesync_core::ExecuteError::OverlappingVersioningPath { .. }
    ));
    assert!(!backup.exists());
}

#[test]
fn permanent_deletion_requires_the_distinct_token_and_leaves_no_backup() {
    let roots = roots();
    fs::write(roots.right.join("file"), b"delete").unwrap();
    let safety = SafetyPolicy::new(DeletionPolicy::Permanent, VersioningOptions::default());
    let plan = approved_with_safety(&roots.left, &roots.right, Mode::Mirror, safety, false)
        .approve_permanent(PermanentDeletionApproval::new("DELETE").unwrap())
        .unwrap();
    let id = item_at(&plan, "file");
    let mut executor = ActionExecutor::new(&plan).unwrap();
    let result = executor.execute_item(id);
    assert_eq!(result.status, ActionStatus::Completed, "{result:?}");
    assert!(!roots.right.join("file").exists());
    assert!(!roots.temporary.join("right.litefilesync-backup").exists());
}
