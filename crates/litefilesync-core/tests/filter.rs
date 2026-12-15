use std::fs;
use std::path::{Path, PathBuf};

use litefilesync_core::{
    compare_with_options, execute, scan_with_options, Action, CaseSensitivity, CompareOptions,
    DeletionPolicy, Diff, FilterSet, Mode, Plan, RelativePath, SafetyPolicy, Scan, ScanOptions,
    VersioningOptions,
};
use tempfile::TempDir;

fn filter(rules: &[&str]) -> FilterSet {
    FilterSet::parse(rules, false).unwrap()
}

fn excluded(set: &FilterSet, path: &str, is_dir: bool) -> bool {
    set.is_excluded(&RelativePath::new(path).unwrap(), is_dir)
}

fn roots() -> (TempDir, PathBuf, PathBuf) {
    let temporary = tempfile::tempdir().unwrap();
    let left = temporary.path().join("left");
    let right = temporary.path().join("right");
    fs::create_dir(&left).unwrap();
    fs::create_dir(&right).unwrap();
    (temporary, left, right)
}

fn scan_filtered(root: &Path, filter: &FilterSet) -> Scan {
    let options = ScanOptions {
        filter: filter.clone(),
        ..ScanOptions::default()
    };
    scan_with_options(root, &options, |_| {}).unwrap()
}

fn paths(scan: &Scan) -> Vec<String> {
    scan.entries
        .iter()
        .map(|entry| entry.path.as_path().to_string_lossy().replace('\\', "/"))
        .collect()
}

#[test]
fn last_matching_rule_wins_and_negation_reincludes() {
    let set = filter(&["*.tmp", "!keep.tmp"]);
    assert!(excluded(&set, "a.tmp", false));
    assert!(!excluded(&set, "keep.tmp", false));
    assert!(!excluded(&set, "dir/keep.tmp", false));
    assert!(!excluded(&set, "a.txt", false));

    let reversed = filter(&["!keep.tmp", "*.tmp"]);
    assert!(excluded(&reversed, "keep.tmp", false));
}

#[test]
fn comments_and_blank_lines_are_skipped_and_invalid_patterns_are_rejected() {
    let set = filter(&["# comment", "", "  ", "*.tmp", "dir/\r"]);
    assert_eq!(set.patterns().collect::<Vec<_>>(), ["*.tmp", "dir/"]);
    assert!(FilterSet::parse(["{a"], false).is_err());
    assert!(FilterSet::default().is_empty());
}

#[test]
fn anchored_directory_and_filename_patterns_follow_root_relative_rules() {
    let set = filter(&["/root-only.txt", "build/", "docs/*.md", "**/cache"]);
    assert!(excluded(&set, "root-only.txt", false));
    assert!(!excluded(&set, "sub/root-only.txt", false));
    assert!(excluded(&set, "build", true));
    assert!(
        !excluded(&set, "build", false),
        "trailing slash is dir-only"
    );
    assert!(excluded(&set, "a/build/x.o", false));
    assert!(excluded(&set, "docs/readme.md", false));
    assert!(!excluded(&set, "docs/deep/readme.md", false));
    assert!(excluded(&set, "x/y/cache", true));
}

#[test]
fn excluded_directories_exclude_descendants_unless_a_later_rule_reincludes_them() {
    let set = filter(&["target/", "!target/keep.txt"]);
    assert!(excluded(&set, "target/other", false));
    assert!(!excluded(&set, "target/keep.txt", false));
    let target = RelativePath::new("target").unwrap();
    assert!(!set.can_prune(&target), "a later negation forbids pruning");
    assert!(filter(&["target/"]).can_prune(&target));
    assert!(!filter(&["*.tmp"]).can_prune(&RelativePath::new("src").unwrap()));
    // A negation before the excluding rule cannot rescue descendants.
    assert!(filter(&["!target/keep.txt", "target/"]).can_prune(&target));
}

#[test]
fn unicode_names_match_and_case_policy_is_explicit_without_normalization() {
    let set = filter(&["資料-🙂.txt", "Straße.tmp"]);
    assert!(excluded(&set, "dir/資料-🙂.txt", false));
    assert!(!excluded(&set, "straße.tmp", false));

    let insensitive = FilterSet::parse(["README.md", "Straße.tmp"], true).unwrap();
    assert!(excluded(&insensitive, "readme.MD", false));
    assert!(!excluded(&insensitive, "STRASSE.tmp", false));
    // NFC and NFD spellings stay distinct: no implicit normalization.
    assert!(!excluded(&filter(&["\u{e9}.txt"]), "e\u{301}.txt", false));
}

#[test]
fn scanner_omits_excluded_entries_and_prunes_without_negations() {
    let (_temporary, left, _right) = roots();
    fs::create_dir_all(left.join("target/deep")).unwrap();
    fs::write(left.join("target/deep/file"), b"x").unwrap();
    fs::write(left.join("a.tmp"), b"x").unwrap();
    fs::write(left.join("a.txt"), b"x").unwrap();
    fs::write(left.join(".hidden"), b"x").unwrap();

    let scan = scan_filtered(&left, &filter(&["target/", "*.tmp"]));
    assert_eq!(paths(&scan), [".hidden", "a.txt"]);

    let unfiltered = scan_filtered(&left, &FilterSet::default());
    assert_eq!(
        unfiltered.entries.len(),
        6,
        "no implicit filtering of hidden files"
    );
}

#[test]
fn scanner_keeps_reincluded_descendants_of_excluded_directories() {
    let (_temporary, left, _right) = roots();
    fs::create_dir_all(left.join("target/deep")).unwrap();
    fs::write(left.join("target/keep.txt"), b"x").unwrap();
    fs::write(left.join("target/deep/other"), b"x").unwrap();

    let scan = scan_filtered(&left, &filter(&["target/", "!target/keep.txt"]));
    assert_eq!(paths(&scan), ["target/keep.txt"]);
}

fn mirror_plan(left: &Path, right: &Path, filter: &FilterSet) -> Plan {
    let comparison = compare_with_options(
        &scan_filtered(left, filter),
        &scan_filtered(right, filter),
        &CompareOptions {
            case_sensitivity: CaseSensitivity::Sensitive,
            ..CompareOptions::default()
        },
    );
    Plan::automatic(comparison, Mode::Mirror, SafetyPolicy::default()).unwrap()
}

#[test]
fn excluded_paths_never_produce_copies_or_deletions_and_stay_untouched() {
    let (temporary, left, right) = roots();
    fs::write(left.join("only-left.tmp"), b"left").unwrap();
    fs::write(right.join("only-right.tmp"), b"right").unwrap();
    fs::write(left.join("left.tmp"), b"left").unwrap();
    fs::write(right.join("left.tmp"), b"different destination").unwrap();
    fs::create_dir(right.join("target")).unwrap();
    fs::write(right.join("target/artifact"), b"artifact").unwrap();
    fs::write(left.join("copy.txt"), b"copy").unwrap();

    let set = filter(&["*.tmp", "target/"]);
    let plan = mirror_plan(&left, &right, &set);
    let actions: Vec<_> = plan
        .items()
        .iter()
        .filter(|item| item.action() != Action::Skip)
        .map(|item| item.action())
        .collect();
    assert_eq!(actions, [Action::CopyToRight]);

    let versioning = VersioningOptions::new(
        Some(temporary.path().join("backup-left")),
        Some(temporary.path().join("backup-right")),
    )
    .unwrap();
    let plan = Plan::automatic(
        plan.comparison().clone(),
        Mode::Mirror,
        SafetyPolicy::new(DeletionPolicy::Versioning, versioning),
    )
    .unwrap();
    execute(&plan.approve().unwrap()).unwrap();

    assert_eq!(fs::read(right.join("copy.txt")).unwrap(), b"copy");
    assert_eq!(fs::read(right.join("only-right.tmp")).unwrap(), b"right");
    assert_eq!(
        fs::read(right.join("left.tmp")).unwrap(),
        b"different destination"
    );
    assert_eq!(
        fs::read(right.join("target/artifact")).unwrap(),
        b"artifact"
    );
    assert!(!temporary.path().join("backup-right").exists());
}

#[test]
fn case_variant_counterparts_of_excluded_paths_follow_the_case_policy() {
    let (_temporary, left, right) = roots();
    fs::write(left.join("Notes.TMP"), b"left").unwrap();
    fs::write(right.join("notes.tmp"), b"right").unwrap();

    // Case-sensitive: the right-only variant is an ordinary mirror deletion.
    let sensitive = mirror_plan(&left, &right, &filter(&["Notes.TMP"]));
    assert!(sensitive
        .items()
        .iter()
        .any(|item| item.action() == Action::DeleteRight));

    // Case-insensitive filters exclude both spellings, so nothing is planned.
    let insensitive = FilterSet::parse(["Notes.TMP"], true).unwrap();
    let plan = mirror_plan(&left, &right, &insensitive);
    assert!(
        plan.items().is_empty()
            || plan
                .items()
                .iter()
                .all(|item| item.action() == Action::Skip)
    );
    assert!(
        plan.comparison().differences.iter().all(Diff::is_equal)
            || plan.comparison().differences.is_empty()
    );
}

#[cfg(unix)]
#[test]
fn denied_directories_only_block_when_they_are_not_completely_excluded() {
    use std::os::unix::fs::PermissionsExt;

    let (_temporary, left, _right) = roots();
    for name in ["excluded", "included"] {
        let directory = left.join(name);
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("file"), b"x").unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let restore = || {
        for name in ["excluded", "included"] {
            let _ = fs::set_permissions(left.join(name), fs::Permissions::from_mode(0o755));
        }
    };
    if fs::read_dir(left.join("excluded")).is_ok() {
        restore();
        eprintln!("skipping permission test: current user can bypass directory permissions");
        return;
    }

    let scan = scan_filtered(&left, &filter(&["excluded/"]));
    restore();
    assert!(scan.has_structural_issues());
    assert!(scan
        .issues
        .iter()
        .all(|issue| issue.path.as_path() == Path::new("included")));
    assert!(!paths(&scan).contains(&String::from("excluded")));
}
