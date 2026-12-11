use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use filetime::FileTime;
use litefilesync_core::{
    compare_with_options, execute, execute_with_progress, scan, Action, ActionErrorKind,
    ActionStatus, ApprovedPlan, CaseSensitivity, CompareOptions, ExecutionCancellation,
    ExecutionEvent, ExecutionPhase, ExecutionWorker, Mode, Plan,
};
use tempfile::TempDir;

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

fn approved(left: &Path, right: &Path, mode: Mode) -> ApprovedPlan {
    approved_with_options(left, right, mode, CompareOptions::default())
}

fn approved_with_options(
    left: &Path,
    right: &Path,
    mode: Mode,
    options: CompareOptions,
) -> ApprovedPlan {
    let comparison = compare_with_options(&scan(left).unwrap(), &scan(right).unwrap(), &options);
    Plan::automatic(comparison, mode, Default::default())
        .unwrap()
        .approve()
        .unwrap()
}

fn filesystem_is_case_sensitive(root: &Path) -> bool {
    let probe = root.join(".litefilesync-case-probe");
    fs::write(&probe, b"probe").unwrap();
    let sensitive = !root.join(".LITEFILESYNC-CASE-PROBE").exists();
    fs::remove_file(probe).unwrap();
    sensitive
}

fn result_for<'a>(
    plan: &'a ApprovedPlan,
    report: &'a litefilesync_core::ExecuteReport,
    path: &str,
) -> &'a litefilesync_core::ActionResult {
    report
        .results()
        .iter()
        .find(|result| {
            plan.difference(
                plan.item(result.item)
                    .expect("result references a plan item")
                    .diff_id(),
            )
            .unwrap()
            .path()
            .as_path()
                == Path::new(path)
        })
        .unwrap_or_else(|| panic!("missing result for {path}"))
}

#[test]
fn whole_plan_order_copies_then_deletes_and_deletes_directories_deepest_first() {
    let roots = roots();
    fs::create_dir_all(roots.left.join("new/nested")).unwrap();
    fs::create_dir(roots.left.join("new/empty")).unwrap();
    fs::write(roots.left.join("new/nested/file"), b"new").unwrap();
    fs::create_dir_all(roots.right.join("old/nested")).unwrap();
    fs::create_dir(roots.right.join("old/empty")).unwrap();
    fs::write(roots.right.join("old/nested/file"), b"old").unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror);
    let mut deleted_directories = Vec::new();

    let report = execute_with_progress(&plan, ExecutionCancellation::new(), |progress| {
        if progress.phase == ExecutionPhase::DeletingDirectories {
            if let Some(path) = &progress.current_path {
                let path = path.as_path().to_path_buf();
                if deleted_directories.last() != Some(&path) {
                    deleted_directories.push(path);
                }
            }
        }
    })
    .unwrap();

    assert_eq!(report.failed, 0, "{report:?}");
    assert_eq!(report.cancelled, 0, "{report:?}");
    assert_eq!(report.completed as usize, report.results().len());
    assert_eq!(
        fs::read(roots.right.join("new/nested/file")).unwrap(),
        b"new"
    );
    assert!(roots.right.join("new/empty").is_dir());
    assert!(!roots.right.join("old").exists());
    let run = fs::read_dir(roots.temporary.join("right.litefilesync-backup"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read(run.join("old/nested/file")).unwrap(), b"old");
    assert!(run.join("old/nested").is_dir());
    assert!(run.join("old/empty").is_dir());
    assert_eq!(deleted_directories.last(), Some(&PathBuf::from("old")));
    assert!(deleted_directories.contains(&PathBuf::from("old/nested")));
    assert!(deleted_directories.contains(&PathBuf::from("old/empty")));
}

#[test]
fn progress_phases_and_byte_totals_match_plan_ordered_results() {
    let roots = roots();
    fs::create_dir(roots.left.join("directory")).unwrap();
    fs::write(roots.left.join("directory/a"), vec![b'a'; 70_000]).unwrap();
    fs::write(roots.left.join("b"), b"bbb").unwrap();
    fs::write(roots.right.join("delete"), b"delete").unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror);
    let mut phases = Vec::new();
    let mut final_progress = None;

    let report = execute_with_progress(&plan, ExecutionCancellation::new(), |progress| {
        if progress.current_path.is_some() && phases.last() != Some(&progress.phase) {
            phases.push(progress.phase);
        }
        assert!(progress.processed_actions <= progress.total_actions);
        assert!(progress.completed_actions <= progress.processed_actions);
        if progress.phase == ExecutionPhase::Finished {
            final_progress = Some(progress);
        }
    })
    .unwrap();

    assert_eq!(
        phases,
        [
            ExecutionPhase::CreatingDirectories,
            ExecutionPhase::Copying,
            ExecutionPhase::DeletingFiles,
        ]
    );
    assert_eq!(report.copied_bytes, 70_003);
    assert_eq!(report.completed, 4);
    assert_eq!(report.skipped, 0);
    assert_eq!(report.failed, 0);
    assert_eq!(report.cancelled, 0);
    assert_eq!(
        report.completed + report.skipped + report.cancelled + report.failed,
        report.results().len() as u64
    );
    let final_progress = final_progress.unwrap();
    assert_eq!(final_progress.current_path, None);
    assert_eq!(final_progress.processed_actions, 4);
    assert_eq!(final_progress.completed_actions, report.completed);
    assert_eq!(final_progress.copied_bytes, report.copied_bytes);
}

#[test]
fn cancellation_finishes_the_current_action_and_cancels_every_later_action() {
    let roots = roots();
    fs::write(roots.left.join("a"), b"a").unwrap();
    fs::write(roots.left.join("b"), b"b").unwrap();
    fs::write(roots.left.join("c"), b"c").unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror);
    let cancellation = ExecutionCancellation::new();
    let from_progress = cancellation.clone();

    let report = execute_with_progress(&plan, cancellation, move |progress| {
        if progress.processed_actions == 1 {
            from_progress.cancel();
        }
    })
    .unwrap();

    assert_eq!(report.completed, 1);
    assert_eq!(report.cancelled, 2);
    assert_eq!(report.failed, 0);
    assert_eq!(
        result_for(&plan, &report, "a").status,
        ActionStatus::Completed
    );
    assert_eq!(
        result_for(&plan, &report, "b").status,
        ActionStatus::Cancelled
    );
    assert_eq!(
        result_for(&plan, &report, "c").status,
        ActionStatus::Cancelled
    );
    assert_eq!(fs::read(roots.right.join("a")).unwrap(), b"a");
    assert!(!roots.right.join("b").exists());
    assert!(!roots.right.join("c").exists());
}

#[test]
fn failed_parent_creation_skips_only_its_descendants() {
    let roots = roots();
    fs::create_dir(roots.left.join("blocked")).unwrap();
    fs::write(roots.left.join("blocked/child"), b"child").unwrap();
    fs::create_dir(roots.left.join("independent")).unwrap();
    fs::write(roots.left.join("independent/child"), b"independent").unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror);
    fs::create_dir(roots.right.join("blocked")).unwrap();
    fs::write(roots.right.join("blocked/external"), b"keep").unwrap();

    let report = execute(&plan).unwrap();

    let parent = result_for(&plan, &report, "blocked");
    assert_eq!(parent.status, ActionStatus::Skipped);
    assert_eq!(
        parent.error.as_ref().unwrap().kind,
        ActionErrorKind::DestinationUnexpectedlyPresent
    );
    let child = result_for(&plan, &report, "blocked/child");
    assert_eq!(child.status, ActionStatus::Skipped);
    assert_eq!(
        child.error.as_ref().unwrap().kind,
        ActionErrorKind::ParentFailed
    );
    assert_eq!(
        result_for(&plan, &report, "independent").status,
        ActionStatus::Completed
    );
    assert_eq!(
        result_for(&plan, &report, "independent/child").status,
        ActionStatus::Completed
    );
    assert_eq!(
        fs::read(roots.right.join("blocked/external")).unwrap(),
        b"keep"
    );
    assert!(!roots.right.join("blocked/child").exists());
    assert_eq!(
        fs::read(roots.right.join("independent/child")).unwrap(),
        b"independent"
    );
}

#[test]
fn copies_reuse_actual_destination_ancestor_spelling_in_both_directions() {
    let roots = roots();
    if !filesystem_is_case_sensitive(&roots.temporary) {
        eprintln!("skipping case-spelling execution test on a case-insensitive filesystem");
        return;
    }
    fs::create_dir(roots.left.join("Dir")).unwrap();
    fs::create_dir(roots.right.join("dir")).unwrap();
    fs::write(roots.left.join("Dir/new"), b"new").unwrap();
    fs::write(roots.right.join("dir/existing"), b"existing").unwrap();
    let comparison = compare_with_options(
        &scan(&roots.left).unwrap(),
        &scan(&roots.right).unwrap(),
        &CompareOptions {
            case_sensitivity: CaseSensitivity::Insensitive,
            ..CompareOptions::default()
        },
    );
    let mut plan = Plan::automatic(comparison, Mode::Mirror, Default::default()).unwrap();
    let copy_to_left = plan
        .items()
        .iter()
        .find(|item| {
            plan.difference(item.diff_id()).unwrap().path().as_path() == Path::new("dir/existing")
        })
        .unwrap()
        .id();
    plan.set_action(copy_to_left, Action::CopyToLeft).unwrap();
    let plan = plan.approve().unwrap();

    let report = execute(&plan).unwrap();

    assert_eq!(
        result_for(&plan, &report, "Dir/new").status,
        ActionStatus::Completed
    );
    assert_eq!(
        result_for(&plan, &report, "dir/existing").status,
        ActionStatus::Completed
    );
    assert_eq!(fs::read(roots.right.join("dir/new")).unwrap(), b"new");
    assert_eq!(
        fs::read(roots.left.join("Dir/existing")).unwrap(),
        b"existing"
    );
    assert!(!roots.right.join("Dir").exists());
    assert!(!roots.left.join("dir").exists());
}

#[test]
fn structural_conflict_ancestors_block_descendant_copies_and_deletions() {
    let roots = roots();
    fs::create_dir(roots.left.join("Dir")).unwrap();
    fs::create_dir(roots.right.join("dir")).unwrap();
    fs::write(roots.left.join("Dir/new"), b"new").unwrap();
    fs::write(roots.right.join("dir/old"), b"old").unwrap();
    let comparison = compare_with_options(
        &scan(&roots.left).unwrap(),
        &scan(&roots.right).unwrap(),
        &CompareOptions::default(),
    );
    if !comparison
        .differences
        .iter()
        .any(|difference| difference.is_structural_conflict())
    {
        eprintln!(
            "skipping unknown-case execution test because automatic case detection is available"
        );
        return;
    }
    let plan = Plan::automatic(comparison, Mode::Mirror, Default::default())
        .unwrap()
        .approve()
        .unwrap();

    let report = execute(&plan).unwrap();

    assert_eq!(plan.summary().copy_to_right.count, 0);
    assert_eq!(plan.summary().delete_right.count, 0);
    assert_eq!(plan.summary().structural_conflicts, 1);
    for path in ["Dir/new", "dir/old"] {
        let result = result_for(&plan, &report, path);
        assert_eq!(result.action, Action::Skip, "{result:?}");
        assert_eq!(result.status, ActionStatus::Skipped, "{result:?}");
        assert!(result.error.is_none(), "{result:?}");
    }
    assert_eq!(fs::read(roots.left.join("Dir/new")).unwrap(), b"new");
    assert_eq!(fs::read(roots.right.join("dir/old")).unwrap(), b"old");
    assert!(!roots.right.join("Dir/new").exists());
    assert!(!roots.temporary.join("right.litefilesync-backup").exists());
}

#[test]
fn whole_plan_stale_checks_skip_changed_rows_and_continue_independent_copies() {
    let roots = roots();
    fs::write(roots.left.join("source-change"), b"before").unwrap();
    fs::write(roots.left.join("unexpected"), b"source").unwrap();
    fs::write(roots.left.join("destination-change"), b"left").unwrap();
    fs::write(roots.right.join("destination-change"), b"right").unwrap();
    fs::write(roots.left.join("independent"), b"independent").unwrap();
    let base = SystemTime::from(FileTime::from_unix_time(1_700_000_000, 0));
    let newer = SystemTime::from(FileTime::from_unix_time(1_700_000_010, 0));
    fs::set_times(
        roots.left.join("destination-change"),
        fs::FileTimes::new().set_modified(newer),
    )
    .unwrap();
    fs::set_times(
        roots.right.join("destination-change"),
        fs::FileTimes::new().set_modified(base),
    )
    .unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Mirror);
    fs::write(roots.left.join("source-change"), b"after-longer").unwrap();
    fs::write(roots.right.join("unexpected"), b"external").unwrap();
    fs::write(roots.right.join("destination-change"), b"external-change").unwrap();

    let report = execute(&plan).unwrap();

    assert_eq!(report.completed, 1);
    assert_eq!(report.skipped, 3);
    assert_eq!(report.failed, 0);
    assert!(report.has_incomplete_actions());
    assert_eq!(
        result_for(&plan, &report, "source-change")
            .error
            .as_ref()
            .unwrap()
            .kind,
        ActionErrorKind::SourceChanged
    );
    assert_eq!(
        result_for(&plan, &report, "unexpected")
            .error
            .as_ref()
            .unwrap()
            .kind,
        ActionErrorKind::DestinationUnexpectedlyPresent
    );
    assert_eq!(
        result_for(&plan, &report, "destination-change")
            .error
            .as_ref()
            .unwrap()
            .kind,
        ActionErrorKind::DestinationChanged
    );
    assert_eq!(
        fs::read(roots.right.join("unexpected")).unwrap(),
        b"external"
    );
    assert_eq!(
        fs::read(roots.right.join("destination-change")).unwrap(),
        b"external-change"
    );
    assert_eq!(
        fs::read(roots.right.join("independent")).unwrap(),
        b"independent"
    );
    assert!(!roots.temporary.join("right.litefilesync-backup").exists());
}

#[test]
fn worker_emits_progress_and_a_consistent_final_report() {
    let roots = roots();
    fs::write(roots.left.join("file"), b"contents").unwrap();
    fs::write(roots.right.join("intentional-skip"), b"skip").unwrap();
    let plan = approved(&roots.left, &roots.right, Mode::Update);
    let worker = ExecutionWorker::spawn(plan);
    let mut saw_progress = false;
    let report = loop {
        match worker.receiver().recv().unwrap() {
            ExecutionEvent::Progress(progress) => {
                saw_progress = true;
                assert_eq!(progress.total_actions, 1);
            }
            ExecutionEvent::Finished(result) => break result.unwrap(),
        }
    };
    worker.join().unwrap();

    assert!(saw_progress);
    assert_eq!(report.completed, 1);
    assert_eq!(
        report.skipped, 1,
        "the update-mode right-only row is skipped"
    );
    assert_eq!(report.failed, 0);
    assert!(!report.has_incomplete_actions());
    assert_eq!(fs::read(roots.right.join("file")).unwrap(), b"contents");
    assert_eq!(
        fs::read(roots.right.join("intentional-skip")).unwrap(),
        b"skip"
    );
}
