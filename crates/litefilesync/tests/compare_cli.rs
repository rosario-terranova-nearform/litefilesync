//! CLI integration tests for `litefilesync compare` (LFS-007/LFS-008).
//!
//! All filesystem time differences are created with `filetime` rather than
//! sleeps so the tests are deterministic and independent of wall-clock timing.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::SystemTime;

use filetime::FileTime;
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_litefilesync");
const BASE_MTIME: i64 = 1_700_000_000;

struct CliResult {
    code: i32,
    stdout: String,
    stderr: String,
}

fn cli_result(output: Output) -> CliResult {
    CliResult {
        code: output
            .status
            .code()
            .expect("litefilesync did not exit with a status code"),
        stdout: String::from_utf8(output.stdout).expect("stdout must be UTF-8 in these tests"),
        stderr: String::from_utf8(output.stderr).expect("stderr must be UTF-8 in these tests"),
    }
}

fn run_compare(left: &Path, right: &Path, options: &[&str]) -> CliResult {
    let output = Command::new(BINARY)
        .arg("compare")
        .arg(left)
        .arg(right)
        .args(options)
        .output()
        .expect("failed to run litefilesync compare");
    cli_result(output)
}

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

#[test]
fn identical_empty_roots_exit_zero_with_summary() {
    let (_temporary, left, right) = roots();

    let result = run_compare(&left, &right, &[]);

    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert_eq!(
        result.stdout,
        "SUMMARY differences=0 issues=0 structural_issues=0\n"
    );
    assert!(result.stderr.is_empty(), "stderr: {}", result.stderr);
}

#[test]
fn insensitive_case_conflict_prints_sorted_differences_with_both_spellings() {
    let (_temporary, left, right) = roots();
    fs::write(left.join("Report.txt"), b"left").unwrap();
    fs::write(right.join("report.txt"), b"right").unwrap();
    set_mtime(&left.join("Report.txt"), BASE_MTIME);
    set_mtime(&right.join("report.txt"), BASE_MTIME);
    fs::write(left.join("alpha.txt"), b"alpha").unwrap();
    fs::write(right.join("zeta.txt"), b"zeta").unwrap();

    let result = run_compare(&left, &right, &["--case", "insensitive"]);

    assert_eq!(result.code, 1, "stderr: {}", result.stderr);
    assert_eq!(
        result.stdout,
        "CONFLICT content-within-tolerance left=Report.txt right=report.txt\n\
         LEFT_ONLY alpha.txt\n\
         RIGHT_ONLY zeta.txt\n\
         SUMMARY differences=3 issues=0 structural_issues=0\n"
    );
    assert!(result.stderr.is_empty(), "stderr: {}", result.stderr);
}

#[test]
fn hash_detects_content_differences_that_metadata_comparison_treats_as_equal() {
    let (_temporary, left, right) = roots();
    fs::write(left.join("data.bin"), b"AAAA").unwrap();
    fs::write(right.join("data.bin"), b"BBBB").unwrap();
    set_mtime(&left.join("data.bin"), BASE_MTIME);
    set_mtime(&right.join("data.bin"), BASE_MTIME);

    let metadata_only = run_compare(&left, &right, &[]);
    assert_eq!(metadata_only.code, 0, "stderr: {}", metadata_only.stderr);
    assert_eq!(
        metadata_only.stdout,
        "SUMMARY differences=0 issues=0 structural_issues=0\n"
    );

    let hashed = run_compare(&left, &right, &["--hash"]);
    assert_eq!(hashed.code, 1, "stderr: {}", hashed.stderr);
    assert_eq!(
        hashed.stdout,
        "CONFLICT content-within-tolerance left=data.bin right=data.bin\n\
         SUMMARY differences=1 issues=0 structural_issues=0\n"
    );
    assert!(hashed.stderr.is_empty(), "stderr: {}", hashed.stderr);
}

#[test]
fn mtime_tolerance_option_is_configurable_and_inclusive() {
    let (_temporary, left, right) = roots();
    fs::write(left.join("file.txt"), b"same").unwrap();
    fs::write(right.join("file.txt"), b"same").unwrap();
    set_mtime(&left.join("file.txt"), BASE_MTIME + 10);
    set_mtime(&right.join("file.txt"), BASE_MTIME);

    let newer_left_output = "NEWER_LEFT left=file.txt right=file.txt\n\
         SUMMARY differences=1 issues=0 structural_issues=0\n";

    let default_tolerance = run_compare(&left, &right, &[]);
    assert_eq!(
        default_tolerance.code, 1,
        "stderr: {}",
        default_tolerance.stderr
    );
    assert_eq!(default_tolerance.stdout, newer_left_output);

    let within_tolerance = run_compare(&left, &right, &["--mtime-tolerance-ms", "10000"]);
    assert_eq!(
        within_tolerance.code, 0,
        "stderr: {}",
        within_tolerance.stderr
    );
    assert_eq!(
        within_tolerance.stdout,
        "SUMMARY differences=0 issues=0 structural_issues=0\n"
    );

    let beyond_tolerance = run_compare(&left, &right, &["--mtime-tolerance-ms", "9999"]);
    assert_eq!(
        beyond_tolerance.code, 1,
        "stderr: {}",
        beyond_tolerance.stderr
    );
    assert_eq!(beyond_tolerance.stdout, newer_left_output);
}

#[test]
fn missing_compare_argument_is_a_clap_usage_error() {
    let (_temporary, left, _right) = roots();

    let output = Command::new(BINARY)
        .arg("compare")
        .arg(&left)
        .output()
        .expect("failed to run litefilesync compare");
    let result = cli_result(output);

    assert_eq!(result.code, 2, "stderr: {}", result.stderr);
    assert!(result.stdout.is_empty(), "stdout: {}", result.stdout);
    assert!(result.stderr.contains("Usage"), "stderr: {}", result.stderr);
    assert!(
        result.stderr.contains("<RIGHT>"),
        "stderr: {}",
        result.stderr
    );
}

#[test]
fn missing_root_is_a_fatal_error() {
    let (temporary, _left, right) = roots();
    let missing = temporary.path().join("missing");

    let result = run_compare(&missing, &right, &[]);

    assert_eq!(result.code, 3, "stderr: {}", result.stderr);
    assert!(result.stdout.is_empty(), "stdout: {}", result.stdout);
    assert!(
        result.stderr.contains("litefilesync: cannot compare"),
        "stderr: {}",
        result.stderr
    );
}

#[test]
fn positional_root_help_exposes_the_tui_mode_without_starting_a_terminal() {
    let (_temporary, left, right) = roots();

    let output = Command::new(BINARY)
        .arg(&left)
        .arg(&right)
        .arg("--help")
        .output()
        .expect("failed to run litefilesync");
    let result = cli_result(output);

    assert_eq!(result.code, 0, "stderr: {}", result.stderr);
    assert!(
        result.stdout.contains("--mode"),
        "stdout: {}",
        result.stdout
    );
    assert!(result.stderr.is_empty(), "stderr: {}", result.stderr);
}

#[derive(Debug, Eq, PartialEq)]
struct TreeEntry {
    relative: PathBuf,
    is_directory: bool,
    size: u64,
    mtime: SystemTime,
    contents: Option<Vec<u8>>,
}

fn snapshot(root: &Path) -> Vec<TreeEntry> {
    fn walk(root: &Path, directory: &Path, entries: &mut Vec<TreeEntry>) {
        let mut children = fs::read_dir(directory)
            .unwrap()
            .map(|child| child.unwrap().path())
            .collect::<Vec<_>>();
        children.sort();

        for child in children {
            let metadata = fs::symlink_metadata(&child).unwrap();
            let is_directory = metadata.is_dir();
            let contents = if metadata.is_file() {
                Some(fs::read(&child).unwrap())
            } else {
                None
            };
            entries.push(TreeEntry {
                relative: child.strip_prefix(root).unwrap().to_path_buf(),
                is_directory,
                size: metadata.len(),
                mtime: metadata.modified().unwrap(),
                contents,
            });
            if is_directory {
                walk(root, &child, entries);
            }
        }
    }

    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries
}

fn child_names(directory: &Path) -> Vec<std::ffi::OsString> {
    let mut names = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn compare_does_not_modify_either_tree() {
    let (temporary, left, right) = roots();
    fs::create_dir(left.join("nested")).unwrap();
    fs::write(left.join("nested/shared.txt"), b"left contents").unwrap();
    fs::write(left.join("only-left.txt"), b"left only").unwrap();
    fs::create_dir(right.join("nested")).unwrap();
    fs::write(right.join("nested/shared.txt"), b"right contents").unwrap();
    fs::write(right.join("only-right.txt"), b"right only").unwrap();
    set_mtime(&left.join("nested/shared.txt"), BASE_MTIME);
    set_mtime(&right.join("nested/shared.txt"), BASE_MTIME);

    let before_left = snapshot(&left);
    let before_right = snapshot(&right);
    let before_siblings = child_names(temporary.path());

    let result = run_compare(&left, &right, &["--hash"]);
    assert_eq!(result.code, 1, "stderr: {}", result.stderr);

    assert_eq!(snapshot(&left), before_left);
    assert_eq!(snapshot(&right), before_right);
    assert_eq!(
        child_names(temporary.path()),
        before_siblings,
        "compare must not create backup or temporary entries beside the roots"
    );
}

#[test]
fn closed_stdout_pipe_preserves_the_comparison_exit_code_without_an_error() {
    let (_temporary, left, right) = roots();
    fs::write(left.join("only-left.txt"), b"left only").unwrap();

    let mut child = Command::new(BINARY)
        .arg("compare")
        .arg(&left)
        .arg(&right)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn litefilesync compare");
    drop(child.stdout.take());
    let result = cli_result(
        child
            .wait_with_output()
            .expect("failed to wait for litefilesync compare"),
    );

    assert_eq!(result.code, 1, "stderr: {}", result.stderr);
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty(), "stderr: {}", result.stderr);
}

#[cfg(unix)]
#[test]
fn non_utf8_output_uses_distinct_native_escapes() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let (_temporary, left, right) = roots();
    let left_name = OsString::from_vec(b"A\xff".to_vec());
    let right_name = OsString::from_vec(b"A\xfe".to_vec());
    if let Err(error) = fs::write(left.join(&left_name), b"left")
        .and_then(|()| fs::write(right.join(&right_name), b"right"))
    {
        if error.kind() == std::io::ErrorKind::InvalidInput
            || matches!(error.raw_os_error(), Some(84 | 92))
        {
            eprintln!("skipping non-UTF-8 CLI test: filesystem rejects invalid UTF-8 names");
            return;
        }
        panic!("failed to create non-UTF-8 test files: {error}");
    }

    let result = run_compare(&left, &right, &["--case", "sensitive"]);

    assert_eq!(result.code, 1, "stderr: {}", result.stderr);
    assert!(result.stdout.contains(r"LEFT_ONLY A\xFF"));
    assert!(result.stdout.contains(r"RIGHT_ONLY A\xFE"));
    assert!(!result.stdout.contains('\u{fffd}'));
}

#[cfg(unix)]
struct RestorePermissions {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestorePermissions {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;

        if let Err(error) = fs::set_permissions(&self.path, fs::Permissions::from_mode(self.mode)) {
            eprintln!(
                "failed to restore permissions on {}: {error}",
                self.path.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn denied_directory_prints_structural_issue_and_exits_three_despite_differences() {
    use std::os::unix::fs::PermissionsExt;

    let (_temporary, left, right) = roots();
    let blocked = left.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("hidden.txt"), b"hidden").unwrap();
    fs::write(left.join("only-left.txt"), b"left only").unwrap();

    let original_mode = fs::metadata(&blocked).unwrap().permissions().mode();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
    let _restore = RestorePermissions {
        path: blocked.clone(),
        mode: original_mode,
    };

    if fs::read_dir(&blocked).is_ok() {
        eprintln!(
            "skipping denied-directory CLI test: current user can bypass directory permissions"
        );
        return;
    }

    let result = run_compare(&left, &right, &[]);

    assert_eq!(result.code, 3, "stdout: {}", result.stdout);
    let lines = result.stdout.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 4, "stdout: {}", result.stdout);
    assert_eq!(lines[0], "LEFT_ONLY blocked");
    assert_eq!(lines[1], "LEFT_ONLY only-left.txt");
    assert!(
        lines[2].starts_with("ISSUE left error read blocked: "),
        "stdout: {}",
        result.stdout
    );
    assert_eq!(
        lines[3],
        "SUMMARY differences=2 issues=1 structural_issues=1"
    );
}
