use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_litefilesync");

struct Setup {
    _temporary: TempDir,
    base: PathBuf,
    left: PathBuf,
    right: PathBuf,
    config: PathBuf,
}

fn setup() -> Setup {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().to_path_buf();
    let left = base.join("left");
    let right = base.join("right");
    let config = base.join("config");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    Setup {
        _temporary: temporary,
        base,
        left,
        right,
        config,
    }
}

fn run(setup: &Setup, arguments: &[&str]) -> Output {
    Command::new(BINARY)
        .env("LITEFILESYNC_CONFIG_DIR", &setup.config)
        .args(arguments)
        .output()
        .unwrap()
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn profiles_text(setup: &Setup) -> String {
    fs::read_to_string(setup.config.join("profiles.toml")).unwrap()
}

fn save(setup: &Setup, extra: &[&str]) -> Output {
    let mut arguments = vec![
        "profile",
        "save",
        "work",
        path(&setup.left),
        path(&setup.right),
    ];
    arguments.extend(extra);
    run(setup, &arguments)
}

#[test]
fn save_writes_a_self_contained_profile_without_synchronizing() {
    let setup = setup();
    fs::write(setup.left.join("file"), b"left").unwrap();
    let rules = setup.base.join("rules");
    fs::write(&rules, "*.tmp\n").unwrap();

    let output = save(
        &setup,
        &[
            "--mode",
            "mirror",
            "--hash",
            "--mtime-tolerance-ms",
            "500",
            "--case",
            "sensitive",
            "--deletion-policy",
            "trash",
            "--filter-file",
            path(&rules),
            "--filter",
            "!keep.tmp",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert!(
        !setup.right.join("file").exists(),
        "saving never synchronizes"
    );

    let stored = profiles_text(&setup);
    for expected in [
        "schema_version = 1",
        "[profiles.work]",
        "mode = \"mirror\"",
        "hash = true",
        "mtime_tolerance_ms = 500",
        "case_sensitivity = \"sensitive\"",
        "delete_policy = \"trash\"",
        "*.tmp",
        "!keep.tmp",
    ] {
        assert!(stored.contains(expected), "{expected}\n{stored}");
    }
    assert!(
        !stored.contains("rules"),
        "filter files are inlined, not referenced"
    );
    for forbidden in ["yes", "permanent", "confirm"] {
        assert!(!stored.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn existing_profiles_need_force_and_permanent_options_cannot_be_saved() {
    let setup = setup();
    assert_eq!(save(&setup, &["--mode", "update"]).status.code(), Some(0));
    let original = profiles_text(&setup);

    let refused = save(&setup, &["--mode", "mirror"]);
    assert_eq!(refused.status.code(), Some(3));
    assert!(text(&refused.stderr).contains("--force"));
    assert_eq!(profiles_text(&setup), original);

    assert_eq!(
        save(&setup, &["--mode", "mirror", "--force"]).status.code(),
        Some(0)
    );
    assert!(profiles_text(&setup).contains("mode = \"mirror\""));

    for option in ["--permanent-deletion", "--yes"] {
        assert_eq!(save(&setup, &[option]).status.code(), Some(2), "{option}");
    }
}

#[test]
fn relative_roots_are_stored_as_absolute_paths_and_invalid_roots_fail_before_writing() {
    let setup = setup();
    let output = Command::new(BINARY)
        .current_dir(&setup.base)
        .env("LITEFILESYNC_CONFIG_DIR", &setup.config)
        .args(["profile", "save", "rel", "left", "right"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let stored: toml::Value = toml::from_str(&profiles_text(&setup)).unwrap();
    let left = stored["profiles"]["rel"]["left"].as_str().unwrap();
    assert!(Path::new(left).is_absolute());

    let missing = run(
        &setup,
        &[
            "profile",
            "save",
            "bad",
            path(&setup.base.join("nope")),
            path(&setup.right),
        ],
    );
    assert_eq!(missing.status.code(), Some(3));
    assert!(!profiles_text(&setup).contains("bad"));
}

#[test]
fn compare_and_sync_load_profiles_and_cli_options_take_precedence() {
    let setup = setup();
    fs::write(setup.left.join("a.tmp"), b"tmp").unwrap();
    fs::write(setup.left.join("b.txt"), b"txt").unwrap();
    fs::write(setup.right.join("c.log"), b"log").unwrap();
    assert_eq!(
        save(&setup, &["--mode", "mirror", "--filter", "*.tmp"])
            .status
            .code(),
        Some(0)
    );

    let compare = run(&setup, &["compare", "--profile", "work"]);
    assert_eq!(compare.status.code(), Some(1));
    assert!(text(&compare.stdout).contains("b.txt") && !text(&compare.stdout).contains("a.tmp"));

    // The CLI replaces the profile's filters; mode comes from the profile.
    let dry = run(
        &setup,
        &[
            "sync",
            "--profile",
            "work",
            "--dry-run",
            "--filter",
            "*.txt",
        ],
    );
    let stdout = text(&dry.stdout);
    assert_eq!(dry.status.code(), Some(1));
    assert!(stdout.contains("PLAN mode=mirror"));
    assert!(stdout.contains("COPY_TO_RIGHT left=a.tmp") && stdout.contains("DELETE_RIGHT c.log"));
    assert!(!stdout.contains("b.txt"));
    assert!(stdout.contains("SETTINGS profile=work"));
    assert!(stdout.contains("filters=1"));
    assert!(listing_is_unchanged(&setup));

    // An explicit CLI mode overrides the stored mode.
    let update = run(
        &setup,
        &["sync", "--profile", "work", "--mode", "update", "--dry-run"],
    );
    assert!(text(&update.stdout).contains("PLAN mode=update"));
    assert!(!text(&update.stdout).contains("DELETE_RIGHT"));

    let applied = run(&setup, &["sync", "--profile", "work", "--yes"]);
    assert_eq!(applied.status.code(), Some(0), "{}", text(&applied.stderr));
    assert_eq!(fs::read(setup.right.join("b.txt")).unwrap(), b"txt");
    assert!(!setup.right.join("a.tmp").exists());
    assert!(!setup.right.join("c.log").exists());
    assert!(setup.base.join("right.litefilesync-backup").exists());
}

fn listing_is_unchanged(setup: &Setup) -> bool {
    !setup.right.join("a.tmp").exists() && setup.right.join("c.log").exists()
}

#[test]
fn profiles_without_a_mode_and_unknown_profiles_cannot_synchronize() {
    let setup = setup();
    fs::write(setup.left.join("file"), b"left").unwrap();
    assert_eq!(save(&setup, &[]).status.code(), Some(0));

    let no_mode = run(&setup, &["sync", "--profile", "work", "--yes"]);
    assert_eq!(no_mode.status.code(), Some(3));
    assert!(text(&no_mode.stderr).contains("--mode"));
    let unknown = run(
        &setup,
        &["sync", "--profile", "other", "--mode", "mirror", "--yes"],
    );
    assert_eq!(unknown.status.code(), Some(3));
    assert!(!setup.right.join("file").exists());
}

#[test]
fn malformed_profiles_fail_before_scanning_and_never_cause_a_partial_sync() {
    let setup = setup();
    fs::write(setup.left.join("file"), b"left").unwrap();
    fs::create_dir(&setup.config).unwrap();
    let left = path(&setup.left).replace('\\', "\\\\");
    let right = path(&setup.right).replace('\\', "\\\\");
    let valid = format!(
        "schema_version = 1\n[profiles.work]\nleft = \"{left}\"\nright = \"{right}\"\nmode = \"mirror\"\n"
    );
    for (label, contents) in [
        (
            "unsupported schema",
            valid.replace("schema_version = 1", "schema_version = 2"),
        ),
        ("unknown field", format!("{valid}typo = true\n")),
        ("relative root", valid.replace(&left, "relative/left")),
        (
            "invalid policy",
            format!("{valid}delete_policy = \"permanent\"\n"),
        ),
        ("invalid filter", format!("{valid}filters = [\"{{a\"]\n")),
        ("not toml", String::from("this is not toml")),
    ] {
        fs::write(setup.config.join("profiles.toml"), contents).unwrap();
        for arguments in [
            ["compare", "--profile", "work"],
            ["sync", "--profile", "work"],
        ] {
            let command = arguments[0];
            let mut arguments = arguments.to_vec();
            if command == "sync" {
                arguments.push("--yes");
            }
            let output = run(&setup, &arguments);
            assert_eq!(output.status.code(), Some(3), "{label} {command}");
            assert!(!setup.right.join("file").exists(), "{label}");
        }
    }
    assert_eq!(fs::read_dir(&setup.right).unwrap().count(), 0);
}

#[test]
fn profile_cannot_be_combined_with_positional_roots() {
    let setup = setup();
    let output = run(
        &setup,
        &[
            "compare",
            path(&setup.left),
            path(&setup.right),
            "--profile",
            "work",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    let output = run(
        &setup,
        &[
            "sync",
            path(&setup.left),
            path(&setup.right),
            "--profile",
            "work",
            "--mode",
            "mirror",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
}
