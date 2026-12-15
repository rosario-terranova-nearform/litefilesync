use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_litefilesync");

struct Roots {
    _temporary: TempDir,
    base: PathBuf,
    left: PathBuf,
    right: PathBuf,
}

fn roots() -> Roots {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().to_path_buf();
    let left = base.join("left");
    let right = base.join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    Roots {
        _temporary: temporary,
        base,
        left,
        right,
    }
}

fn run(command: &str, roots: &Roots, options: &[&str]) -> Output {
    Command::new(BINARY)
        .arg(command)
        .arg(&roots.left)
        .arg(&roots.right)
        .args(options)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn listing(root: &Path) -> Vec<String> {
    fn walk(root: &Path, directory: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            found.push(relative);
            if path.is_dir() {
                walk(root, &path, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found.sort();
    found
}

#[test]
fn repeated_filters_apply_in_order_with_reinclusion() {
    let roots = roots();
    fs::write(roots.left.join("a.tmp"), b"a").unwrap();
    fs::write(roots.left.join("keep.tmp"), b"keep").unwrap();
    fs::write(roots.left.join("plain.txt"), b"plain").unwrap();

    let output = run(
        "compare",
        &roots,
        &["--filter", "*.tmp", "--filter", "!keep.tmp"],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = text(&output.stdout);
    assert!(stdout.contains("keep.tmp") && stdout.contains("plain.txt"));
    assert!(!stdout.contains("a.tmp"));

    // Reversed order excludes keep.tmp again.
    let output = run(
        "compare",
        &roots,
        &["--filter", "!keep.tmp", "--filter", "*.tmp"],
    );
    assert!(!text(&output.stdout).contains("keep.tmp"));
}

#[test]
fn filter_files_support_comments_and_precede_flag_rules() {
    let roots = roots();
    fs::write(roots.left.join("a.tmp"), b"a").unwrap();
    fs::write(roots.left.join("keep.tmp"), b"keep").unwrap();
    let file = roots.base.join("rules.txt");
    fs::write(&file, "# temporary files\n*.tmp\r\n\n").unwrap();

    let output = run(
        "compare",
        &roots,
        &[
            "--filter",
            "!keep.tmp",
            "--filter-file",
            file.to_str().unwrap(),
        ],
    );
    let stdout = text(&output.stdout);
    assert!(stdout.contains("keep.tmp"));
    assert!(!stdout.contains("a.tmp"));

    let missing = run("compare", &roots, &["--filter-file", "does-not-exist"]);
    assert_eq!(missing.status.code(), Some(3));
    let invalid = run("compare", &roots, &["--filter", "{a"]);
    assert_eq!(invalid.status.code(), Some(3));
    assert!(text(&invalid.stderr).contains("invalid filter pattern"));
}

#[test]
fn excluded_paths_leave_the_destination_untouched_in_mirror_and_dry_runs() {
    let roots = roots();
    fs::write(roots.left.join("copy.txt"), b"copy").unwrap();
    fs::write(roots.left.join("skip.tmp"), b"left").unwrap();
    fs::write(roots.right.join("skip.tmp"), b"right tmp").unwrap();
    fs::create_dir(roots.right.join("target")).unwrap();
    fs::write(roots.right.join("target/artifact"), b"artifact").unwrap();
    fs::write(roots.right.join("資料-🙂.log"), b"unicode").unwrap();
    let filters = [
        "--filter",
        "*.tmp",
        "--filter",
        "target/",
        "--filter",
        "資料-🙂.log",
    ];

    let before = (
        listing(&roots.left),
        listing(&roots.right),
        listing(&roots.base),
    );
    let mut dry = vec!["--mode", "mirror", "--dry-run"];
    dry.extend(filters);
    let output = run("sync", &roots, &dry);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stdout).contains("COPY_TO_RIGHT left=copy.txt"));
    assert!(!text(&output.stdout).contains("DELETE_RIGHT"));
    assert_eq!(
        before,
        (
            listing(&roots.left),
            listing(&roots.right),
            listing(&roots.base)
        ),
        "dry runs must not write"
    );

    let mut apply = vec!["--mode", "mirror", "--yes"];
    apply.extend(filters);
    let output = run("sync", &roots, &apply);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(fs::read(roots.right.join("copy.txt")).unwrap(), b"copy");
    assert_eq!(
        fs::read(roots.right.join("skip.tmp")).unwrap(),
        b"right tmp"
    );
    assert_eq!(
        fs::read(roots.right.join("target/artifact")).unwrap(),
        b"artifact"
    );
    assert_eq!(
        fs::read(roots.right.join("資料-🙂.log")).unwrap(),
        b"unicode"
    );
    assert!(!roots.base.join("right.litefilesync-backup").exists());
    assert!(text(&output.stdout).contains("filters=3"));
}

#[test]
fn filters_do_not_hide_files_without_rules_and_never_use_gitignore() {
    let roots = roots();
    fs::write(roots.left.join(".gitignore"), b"ignored.txt\n").unwrap();
    fs::write(roots.left.join("ignored.txt"), b"x").unwrap();
    fs::write(roots.left.join(".hidden"), b"x").unwrap();
    let output = run("compare", &roots, &["--filter", "other"]);
    let stdout = text(&output.stdout);
    for name in [".gitignore", "ignored.txt", ".hidden"] {
        assert!(stdout.contains(name), "{name}");
    }
}

#[test]
fn case_policy_controls_whether_filters_cover_case_variants() {
    let roots = roots();
    fs::write(roots.left.join("Notes.TMP"), b"left").unwrap();
    fs::write(roots.right.join("notes.tmp"), b"right").unwrap();

    let insensitive = run(
        "compare",
        &roots,
        &["--case", "insensitive", "--filter", "Notes.TMP"],
    );
    assert_eq!(
        insensitive.status.code(),
        Some(0),
        "{}",
        text(&insensitive.stdout)
    );

    let sensitive = run(
        "compare",
        &roots,
        &["--case", "sensitive", "--filter", "Notes.TMP"],
    );
    assert_eq!(sensitive.status.code(), Some(1));
    assert!(text(&sensitive.stdout).contains("notes.tmp"));
}

#[cfg(unix)]
#[test]
fn denied_directories_block_only_outside_completely_excluded_trees() {
    use std::os::unix::fs::PermissionsExt;

    let roots = roots();
    for name in ["excluded", "included"] {
        let directory = roots.left.join(name);
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let restore = || {
        for name in ["excluded", "included"] {
            let _ = fs::set_permissions(roots.left.join(name), fs::Permissions::from_mode(0o755));
        }
    };
    if fs::read_dir(roots.left.join("excluded")).is_ok() {
        restore();
        eprintln!("skipping permission test: current user can bypass directory permissions");
        return;
    }

    let both = run(
        "compare",
        &roots,
        &["--filter", "excluded/", "--filter", "included/"],
    );
    let one = run("compare", &roots, &["--filter", "excluded/"]);
    let sync = run(
        "sync",
        &roots,
        &["--mode", "mirror", "--yes", "--filter", "excluded/"],
    );
    restore();

    assert_ne!(both.status.code(), Some(3), "{}", text(&both.stdout));
    assert_eq!(one.status.code(), Some(3));
    assert!(text(&one.stdout).contains("included"));
    assert!(!text(&one.stdout).contains("excluded"));
    assert_eq!(sync.status.code(), Some(3));
    assert!(listing(&roots.right).is_empty());
}
