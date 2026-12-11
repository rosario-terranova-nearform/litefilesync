use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use filetime::FileTime;
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_litefilesync");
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

fn run_sync(roots: &Roots, options: &[&str]) -> Output {
    Command::new(BINARY)
        .arg("sync")
        .arg(&roots.left)
        .arg(&roots.right)
        .args(options)
        .output()
        .expect("failed to run litefilesync sync")
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

fn only_run_directory(backup: &Path) -> PathBuf {
    let entries = fs::read_dir(backup)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    entries[0].path()
}

#[test]
fn mirror_executes_the_complete_matrix_and_preserves_replaced_and_deleted_data() {
    let roots = roots();
    fs::write(roots.left.join("left-only"), b"left only").unwrap();
    fs::write(roots.right.join("right-only"), b"right only").unwrap();
    fs::create_dir(roots.left.join("empty-directory")).unwrap();
    for name in ["newer-left", "newer-right"] {
        fs::write(roots.left.join(name), format!("left {name}")).unwrap();
        fs::write(roots.right.join(name), format!("right {name}")).unwrap();
    }
    set_mtime(&roots.left.join("newer-left"), BASE_MTIME + 20);
    set_mtime(&roots.right.join("newer-left"), BASE_MTIME);
    set_mtime(&roots.left.join("newer-right"), BASE_MTIME);
    set_mtime(&roots.right.join("newer-right"), BASE_MTIME + 20);

    let output = run_sync(&roots, &["--mode", "mirror", "--yes"]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        fs::read(roots.right.join("left-only")).unwrap(),
        b"left only"
    );
    assert!(roots.right.join("empty-directory").is_dir());
    assert_eq!(
        fs::read(roots.right.join("newer-left")).unwrap(),
        b"left newer-left"
    );
    assert_eq!(
        fs::read(roots.right.join("newer-right")).unwrap(),
        b"left newer-right",
        "mirror intentionally overwrites a newer right-side file"
    );
    assert!(!roots.right.join("right-only").exists());
    let run = only_run_directory(&roots.temporary.join("right.litefilesync-backup"));
    assert_eq!(fs::read(run.join("right-only")).unwrap(), b"right only");
    assert_eq!(
        fs::read(run.join("newer-left")).unwrap(),
        b"right newer-left"
    );
    assert_eq!(
        fs::read(run.join("newer-right")).unwrap(),
        b"right newer-right"
    );
    let text = stdout(&output);
    assert!(text.starts_with("PLAN mode=mirror deletion_policy=versioning\n"));
    assert!(text.contains("COPY_TO_RIGHT"));
    assert!(text.contains("REPLACE_ON_RIGHT"));
    assert!(text.contains("DELETE_RIGHT right-only"));
    assert!(text.contains("EXECUTION completed="));
}

#[test]
fn update_skips_right_only_and_newer_right_without_failing_or_creating_backups() {
    let roots = roots();
    fs::write(roots.left.join("left-only"), b"left only").unwrap();
    fs::write(roots.right.join("right-only"), b"right only").unwrap();
    fs::create_dir(roots.left.join("empty-directory")).unwrap();
    fs::write(roots.left.join("newer-left"), b"left newer").unwrap();
    fs::write(roots.right.join("newer-left"), b"right older").unwrap();
    set_mtime(&roots.left.join("newer-left"), BASE_MTIME + 20);
    set_mtime(&roots.right.join("newer-left"), BASE_MTIME);
    fs::write(roots.left.join("newer-right"), b"left older").unwrap();
    fs::write(roots.right.join("newer-right"), b"right newer").unwrap();
    set_mtime(&roots.left.join("newer-right"), BASE_MTIME);
    set_mtime(&roots.right.join("newer-right"), BASE_MTIME + 20);

    let output = run_sync(&roots, &["--mode", "update", "--yes"]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        fs::read(roots.right.join("left-only")).unwrap(),
        b"left only"
    );
    assert!(roots.right.join("empty-directory").is_dir());
    assert_eq!(
        fs::read(roots.right.join("right-only")).unwrap(),
        b"right only"
    );
    assert_eq!(
        fs::read(roots.right.join("newer-left")).unwrap(),
        b"left newer"
    );
    assert_eq!(
        fs::read(roots.right.join("newer-right")).unwrap(),
        b"right newer"
    );
    assert_eq!(
        fs::read(
            only_run_directory(&roots.temporary.join("right.litefilesync-backup"))
                .join("newer-left")
        )
        .unwrap(),
        b"right older"
    );
    let text = stdout(&output);
    assert!(!text.contains("SKIP right-only"));
    assert!(text.contains("skip_right_only=1"));
    assert!(text.contains("skip_paired=1"));
}

#[test]
fn dry_run_and_unavailable_confirmation_leave_both_trees_and_siblings_unchanged() {
    let roots = roots();
    fs::write(roots.left.join("copy"), b"left").unwrap();
    fs::write(roots.right.join("delete"), b"right").unwrap();

    let dry_run = run_sync(&roots, &["--mode", "mirror", "--dry-run", "--yes"]);
    assert_eq!(
        dry_run.status.code(),
        Some(1),
        "stderr: {}",
        stderr(&dry_run)
    );
    assert!(!roots.right.join("copy").exists());
    assert_eq!(fs::read(roots.right.join("delete")).unwrap(), b"right");
    assert_eq!(fs::read_dir(&roots.temporary).unwrap().count(), 2);
    assert!(!stdout(&dry_run).contains("EXECUTION"));

    let declined = run_sync(&roots, &["--mode", "mirror"]);
    assert_eq!(
        declined.status.code(),
        Some(5),
        "stderr: {}",
        stderr(&declined)
    );
    assert!(!roots.right.join("copy").exists());
    assert_eq!(fs::read(roots.right.join("delete")).unwrap(), b"right");
    assert_eq!(fs::read_dir(&roots.temporary).unwrap().count(), 2);
    assert!(stdout(&declined).contains("PLAN mode=mirror"));
    assert!(stderr(&declined).contains("confirmation is unavailable"));
}

#[test]
fn dry_run_without_changes_or_conflicts_exits_zero() {
    let roots = roots();
    let output = run_sync(&roots, &["--mode", "mirror", "--dry-run"]);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("conflicts=0"));
    assert!(!stdout(&output).contains("EXECUTION"));
}

#[test]
fn unresolved_conflicts_exit_four_without_overwriting_either_side() {
    let roots = roots();
    fs::write(roots.left.join("conflict"), b"left").unwrap();
    fs::write(roots.right.join("conflict"), b"right-longer").unwrap();
    set_mtime(&roots.left.join("conflict"), BASE_MTIME);
    set_mtime(&roots.right.join("conflict"), BASE_MTIME);

    let output = run_sync(&roots, &["--mode", "mirror", "--yes"]);

    assert_eq!(output.status.code(), Some(4), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("CONFLICT ambiguous-metadata")
            || stdout(&output).contains("CONFLICT content-within-tolerance")
    );
    assert_eq!(fs::read(roots.left.join("conflict")).unwrap(), b"left");
    assert_eq!(
        fs::read(roots.right.join("conflict")).unwrap(),
        b"right-longer"
    );
    assert_eq!(fs::read_dir(&roots.temporary).unwrap().count(), 2);
}

#[test]
fn structural_case_conflicts_are_printed_and_exit_four_without_modifications() {
    let roots = roots();
    fs::write(roots.left.join("Report"), b"first").unwrap();
    fs::write(roots.left.join("report"), b"second").unwrap();
    fs::write(roots.right.join("REPORT"), b"right").unwrap();
    if fs::read_dir(&roots.left).unwrap().count() != 2 {
        eprintln!("skipping case-collision CLI test on a case-insensitive filesystem");
        return;
    }

    let dry_run = run_sync(
        &roots,
        &["--mode", "mirror", "--dry-run", "--case", "insensitive"],
    );
    assert_eq!(dry_run.status.code(), Some(1));
    assert!(stdout(&dry_run).contains("STRUCTURAL_CONFLICT case-collision"));

    let output = run_sync(
        &roots,
        &["--mode", "mirror", "--yes", "--case", "insensitive"],
    );

    assert_eq!(output.status.code(), Some(4), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("STRUCTURAL_CONFLICT case-collision"));
    assert!(stdout(&output).contains("structural_conflicts=1"));
    assert_eq!(fs::read(roots.left.join("Report")).unwrap(), b"first");
    assert_eq!(fs::read(roots.left.join("report")).unwrap(), b"second");
    assert_eq!(fs::read(roots.right.join("REPORT")).unwrap(), b"right");
    assert_eq!(fs::read_dir(&roots.temporary).unwrap().count(), 2);
}

#[test]
fn dry_run_suppresses_descendant_actions_below_structural_conflicts() {
    let roots = roots();
    fs::create_dir(roots.left.join("Dir")).unwrap();
    fs::create_dir(roots.right.join("dir")).unwrap();
    fs::write(roots.left.join("Dir/new"), b"new").unwrap();
    fs::write(roots.right.join("dir/old"), b"old").unwrap();

    let output = run_sync(&roots, &["--mode", "mirror", "--dry-run"]);
    if !stdout(&output).contains("STRUCTURAL_CONFLICT ambiguous-case") {
        eprintln!(
            "skipping unknown-case dry-run test because automatic case detection is available"
        );
        return;
    }

    assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
    assert!(!stdout(&output).contains("COPY_TO_RIGHT"));
    assert!(!stdout(&output).contains("DELETE_RIGHT"));
    assert!(stdout(&output).contains("copy_to_right=0"));
    assert!(stdout(&output).contains("delete_right=0"));
    assert!(stdout(&output).contains("structural_conflicts=1"));
    assert_eq!(fs::read(roots.left.join("Dir/new")).unwrap(), b"new");
    assert_eq!(fs::read(roots.right.join("dir/old")).unwrap(), b"old");
    assert_eq!(fs::read_dir(&roots.temporary).unwrap().count(), 2);
}

#[test]
fn permanent_deletion_requires_a_distinct_exact_confirmation() {
    let roots = roots();
    fs::write(roots.right.join("delete"), b"user data").unwrap();

    let missing = run_sync(
        &roots,
        &["--mode", "mirror", "--yes", "--permanent-deletion"],
    );
    assert_eq!(
        missing.status.code(),
        Some(5),
        "stderr: {}",
        stderr(&missing)
    );
    assert_eq!(fs::read(roots.right.join("delete")).unwrap(), b"user data");

    let wrong = run_sync(
        &roots,
        &[
            "--mode",
            "mirror",
            "--yes",
            "--permanent-deletion",
            "--confirm-permanent-deletion",
            "delete",
        ],
    );
    assert_eq!(wrong.status.code(), Some(5), "stderr: {}", stderr(&wrong));
    assert_eq!(fs::read(roots.right.join("delete")).unwrap(), b"user data");

    let trailing_newline = run_sync(
        &roots,
        &[
            "--mode",
            "mirror",
            "--yes",
            "--permanent-deletion",
            "--confirm-permanent-deletion",
            "DELETE\n",
        ],
    );
    assert_eq!(
        trailing_newline.status.code(),
        Some(5),
        "stderr: {}",
        stderr(&trailing_newline)
    );
    assert_eq!(fs::read(roots.right.join("delete")).unwrap(), b"user data");

    let confirmed = run_sync(
        &roots,
        &[
            "--mode",
            "mirror",
            "--yes",
            "--permanent-deletion",
            "--confirm-permanent-deletion",
            "DELETE",
        ],
    );
    assert_eq!(
        confirmed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&confirmed)
    );
    assert!(!roots.right.join("delete").exists());
    assert_eq!(fs::read_dir(&roots.temporary).unwrap().count(), 2);
}

#[test]
fn top_level_mode_without_roots_is_a_clap_usage_error_not_a_panic() {
    let output = Command::new(BINARY)
        .args(["--mode", "mirror"])
        .output()
        .expect("failed to run litefilesync");

    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("Usage"));
    assert!(!stderr(&output).contains("panicked"));
}

#[test]
fn sync_mode_and_permanent_confirmation_are_clap_validated() {
    let roots = roots();
    let missing_mode = run_sync(&roots, &["--yes"]);
    assert_eq!(missing_mode.status.code(), Some(2));
    assert!(stderr(&missing_mode).contains("--mode"));

    let misplaced_token = run_sync(
        &roots,
        &[
            "--mode",
            "mirror",
            "--yes",
            "--confirm-permanent-deletion",
            "DELETE",
        ],
    );
    assert_eq!(misplaced_token.status.code(), Some(2));
    assert_eq!(fs::read_dir(&roots.temporary).unwrap().count(), 2);
}
