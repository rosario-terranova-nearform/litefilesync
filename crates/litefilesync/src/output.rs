use std::io::{self, Write};
use std::path::Path;

use litefilesync_core::{
    Action, ActionStatus, Comparison, ConflictReason, DeletionPolicy, Diff, Entry, ExecuteReport,
    IssueSeverity, Mode, Plan, PlanAssociations, RelativePath, ScanIssueKind, ScanSide,
    StructuralConflictReason,
};

pub fn write_comparison(writer: &mut impl Write, comparison: &Comparison) -> io::Result<usize> {
    let mut differences = 0_usize;

    for difference in &comparison.differences {
        if difference.is_equal() {
            continue;
        }
        differences += 1;
        write_difference(writer, difference)?;
    }

    for issue in &comparison.issues {
        writeln!(
            writer,
            "ISSUE {} {} {} {}: {}",
            side_name(issue.side),
            severity_name(issue.issue.severity),
            issue_kind_name(issue.issue.kind),
            path_text(issue.path()),
            issue.issue.message
        )?;
    }

    let structural_issues = comparison
        .issues
        .iter()
        .filter(|issue| issue.is_structural())
        .count();
    writeln!(
        writer,
        "SUMMARY differences={differences} issues={} structural_issues={structural_issues}",
        comparison.issues.len()
    )?;
    Ok(differences)
}

/// Writes every requested action, unresolved conflict and all cached plan totals.
pub fn write_plan(writer: &mut impl Write, plan: &Plan) -> io::Result<()> {
    writeln!(
        writer,
        "PLAN mode={} deletion_policy={}",
        mode_name(plan.mode()),
        deletion_policy_name(plan.safety_policy().deletion_policy())
    )?;
    let associations = PlanAssociations::new(plan);
    for item in plan.items() {
        let difference = plan
            .difference(item.diff_id())
            .expect("validated plan difference");
        match item.action() {
            Action::CopyToRight => {
                let label = if difference.right().is_some() {
                    "REPLACE_ON_RIGHT"
                } else {
                    "COPY_TO_RIGHT"
                };
                let destination = associations.copy_destination(difference, item.action());
                write_pair_paths(
                    writer,
                    label,
                    difference.left().expect("copy source").path.as_path(),
                    &destination,
                )?;
            }
            Action::CopyToLeft => {
                let label = if difference.left().is_some() {
                    "REPLACE_ON_LEFT"
                } else {
                    "COPY_TO_LEFT"
                };
                let destination = associations.copy_destination(difference, item.action());
                write_pair_paths(
                    writer,
                    label,
                    &destination,
                    difference.right().expect("copy source").path.as_path(),
                )?;
            }
            Action::DeleteLeft => writeln!(
                writer,
                "DELETE_LEFT {}",
                path_text(&difference.left().expect("deletion target").path)
            )?,
            Action::DeleteRight => writeln!(
                writer,
                "DELETE_RIGHT {}",
                path_text(&difference.right().expect("deletion target").path)
            )?,
            Action::Skip
                if matches!(
                    difference,
                    Diff::Conflict { .. } | Diff::StructuralConflict { .. }
                ) =>
            {
                write_difference(writer, difference)?;
            }
            Action::Skip => {}
        }
    }

    let summary = plan.summary();
    writeln!(
        writer,
        "SUMMARY copy_to_left={} copy_to_left_bytes={} copy_to_right={} copy_to_right_bytes={}",
        summary.copy_to_left.count,
        summary.copy_to_left.bytes,
        summary.copy_to_right.count,
        summary.copy_to_right.bytes
    )?;
    writeln!(
        writer,
        "SUMMARY replace_on_left={} replace_on_left_source_bytes={} replace_on_left_destination_bytes={} replace_on_right={} replace_on_right_source_bytes={} replace_on_right_destination_bytes={}",
        summary.replace_on_left.count,
        summary.replace_on_left.source_bytes,
        summary.replace_on_left.destination_bytes,
        summary.replace_on_right.count,
        summary.replace_on_right.source_bytes,
        summary.replace_on_right.destination_bytes
    )?;
    writeln!(
        writer,
        "SUMMARY delete_left={} delete_left_bytes={} delete_right={} delete_right_bytes={}",
        summary.delete_left.count,
        summary.delete_left.bytes,
        summary.delete_right.count,
        summary.delete_right.bytes
    )?;
    writeln!(
        writer,
        "SUMMARY conflicts={} structural_conflicts={} skip_left_only={} skip_right_only={} skip_paired={} overrides={}",
        summary.conflicts,
        summary.structural_conflicts,
        summary.skips.left_only,
        summary.skips.right_only,
        summary.skips.paired,
        summary.overrides
    )
}

/// Writes action failures and totals after execution.
pub fn write_execution(
    writer: &mut impl Write,
    plan: &Plan,
    report: &ExecuteReport,
) -> io::Result<()> {
    for result in report.results() {
        if result.action == Action::Skip || result.status == ActionStatus::Completed {
            continue;
        }
        let item = plan.item(result.item).expect("execution result plan item");
        let difference = plan
            .difference(item.diff_id())
            .expect("execution result difference");
        write!(
            writer,
            "{} {:?} {}",
            execution_status_name(result.status),
            result.action,
            path_text(difference.path())
        )?;
        if let Some(error) = &result.error {
            write!(writer, ": {error}")?;
            if error.severe {
                write!(
                    writer,
                    " [SEVERE: old data remains at the reported protected location]"
                )?;
            }
        }
        writeln!(writer)?;
    }
    writeln!(
        writer,
        "EXECUTION completed={} skipped={} cancelled={} failed={} copied_bytes={}",
        report.completed, report.skipped, report.cancelled, report.failed, report.copied_bytes
    )
}

fn execution_status_name(status: ActionStatus) -> &'static str {
    match status {
        ActionStatus::Completed => "COMPLETED",
        ActionStatus::Skipped => "SKIPPED",
        ActionStatus::Cancelled => "CANCELLED",
        ActionStatus::Failed => "FAILED",
    }
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Mirror => "mirror",
        Mode::Update => "update",
    }
}

fn deletion_policy_name(policy: DeletionPolicy) -> &'static str {
    match policy {
        DeletionPolicy::Versioning => "versioning",
        DeletionPolicy::Trash => "trash",
        DeletionPolicy::Permanent => "permanent",
    }
}

fn write_difference(writer: &mut impl Write, difference: &Diff) -> io::Result<()> {
    match difference {
        Diff::LeftOnly { left } => writeln!(writer, "LEFT_ONLY {}", path_text(&left.path)),
        Diff::RightOnly { right } => writeln!(writer, "RIGHT_ONLY {}", path_text(&right.path)),
        Diff::NewerLeft { left, right } => write_pair(writer, "NEWER_LEFT", left, right),
        Diff::NewerRight { left, right } => write_pair(writer, "NEWER_RIGHT", left, right),
        Diff::Conflict {
            left,
            right,
            reason,
        } => writeln!(
            writer,
            "CONFLICT {} left={} right={}",
            conflict_reason_name(*reason),
            path_text(&left.path),
            path_text(&right.path),
        ),
        Diff::StructuralConflict {
            left,
            right,
            reason,
        } => {
            write!(
                writer,
                "STRUCTURAL_CONFLICT {} left=",
                structural_reason_name(*reason)
            )?;
            write_entry_list(writer, left)?;
            write!(writer, " right=")?;
            write_entry_list(writer, right)?;
            writeln!(writer)
        }
        Diff::Equal { .. } => Ok(()),
    }
}

fn write_pair(writer: &mut impl Write, label: &str, left: &Entry, right: &Entry) -> io::Result<()> {
    write_pair_paths(writer, label, left.path.as_path(), right.path.as_path())
}

fn write_pair_paths(
    writer: &mut impl Write,
    label: &str,
    left: &Path,
    right: &Path,
) -> io::Result<()> {
    writeln!(
        writer,
        "{label} left={} right={}",
        native_path_text(left),
        native_path_text(right)
    )
}

fn write_entry_list(writer: &mut impl Write, entries: &[Entry]) -> io::Result<()> {
    write!(writer, "[")?;
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            write!(writer, ", ")?;
        }
        write!(writer, "{}", path_text(&entry.path))?;
    }
    write!(writer, "]")
}

fn path_text(path: &RelativePath) -> String {
    native_path_text(path.as_path())
}

fn native_path_text(path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        let bytes = path.as_os_str().as_bytes();
        std::str::from_utf8(bytes)
            .map(escape_text)
            .unwrap_or_else(|_| escape_native_bytes(bytes))
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        path.as_os_str()
            .to_str()
            .map(escape_text)
            .unwrap_or_else(|| escape_wide(path.as_os_str().encode_wide()))
    }

    #[cfg(not(any(unix, windows)))]
    {
        format!("{:?}", path.as_path())
    }
}

fn escape_text(text: &str) -> String {
    use std::fmt::Write as _;

    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                write!(escaped, "\\u{{{:X}}}", character as u32)
                    .expect("writing to a String cannot fail");
            }
            character => escaped.push(character),
        }
    }
    escaped
}

#[cfg(unix)]
fn escape_native_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut escaped = String::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            b'\\' => escaped.push_str("\\\\"),
            b'\n' => escaped.push_str("\\n"),
            b'\r' => escaped.push_str("\\r"),
            b'\t' => escaped.push_str("\\t"),
            0x20..=0x7e => escaped.push(char::from(byte)),
            _ => write!(escaped, "\\x{byte:02X}").expect("writing to a String cannot fail"),
        }
    }
    escaped
}

#[cfg(windows)]
fn escape_wide(units: impl Iterator<Item = u16>) -> String {
    use std::fmt::Write as _;

    let mut escaped = String::new();
    for unit in units {
        match unit {
            unit if unit == u16::from(b'\\') => escaped.push_str("\\\\"),
            unit if unit == u16::from(b'\n') => escaped.push_str("\\n"),
            unit if unit == u16::from(b'\r') => escaped.push_str("\\r"),
            unit if unit == u16::from(b'\t') => escaped.push_str("\\t"),
            0x20..=0x7e => escaped.push(char::from_u32(u32::from(unit)).unwrap()),
            _ => write!(escaped, "\\u{unit:04X}").expect("writing to a String cannot fail"),
        }
    }
    escaped
}

fn side_name(side: ScanSide) -> &'static str {
    match side {
        ScanSide::Left => "left",
        ScanSide::Right => "right",
    }
}

fn severity_name(severity: IssueSeverity) -> &'static str {
    match severity {
        IssueSeverity::Warning => "warning",
        IssueSeverity::Error => "error",
    }
}

fn issue_kind_name(kind: ScanIssueKind) -> &'static str {
    match kind {
        ScanIssueKind::UnsupportedSpecialFile => "unsupported-special-file",
        ScanIssueKind::Metadata => "metadata",
        ScanIssueKind::Read => "read",
    }
}

fn conflict_reason_name(reason: ConflictReason) -> &'static str {
    match reason {
        ConflictReason::TypeMismatch => "type-mismatch",
        ConflictReason::AmbiguousMetadata => "ambiguous-metadata",
        ConflictReason::ContentWithinTolerance => "content-within-tolerance",
        ConflictReason::SymlinkTargetMismatch => "symlink-target-mismatch",
    }
}

fn structural_reason_name(reason: StructuralConflictReason) -> &'static str {
    match reason {
        StructuralConflictReason::CaseCollision => "case-collision",
        StructuralConflictReason::AmbiguousCase => "ambiguous-case",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_paths_escape_controls_and_literal_escape_prefixes() {
        let path = RelativePath::new("line\nnext\\literal").unwrap();
        assert_eq!(path_text(&path), "line\\nnext\\\\literal");
    }

    #[test]
    fn plan_output_uses_resolved_destination_ancestors_in_both_directions() {
        use litefilesync_core::{CompareOptions, PortablePermissions};

        let entry = |path: &str, kind: litefilesync_core::EntryKind| Entry {
            path: RelativePath::new(path).unwrap(),
            kind,
            size: 0,
            mtime: None,
            symlink_target: None,
            content_hash: None,
            permissions: PortablePermissions::default(),
        };
        let comparison = Comparison {
            left_root: "left".into(),
            right_root: "right".into(),
            options: CompareOptions::default(),
            differences: vec![
                Diff::Equal {
                    left: entry("Dir", litefilesync_core::EntryKind::Directory),
                    right: entry("dir", litefilesync_core::EntryKind::Directory),
                },
                Diff::LeftOnly {
                    left: entry("Dir/new", litefilesync_core::EntryKind::File),
                },
                Diff::RightOnly {
                    right: entry("dir/existing", litefilesync_core::EntryKind::File),
                },
            ],
            issues: Vec::new(),
        };
        let mut plan = Plan::automatic(comparison, Mode::Mirror, Default::default()).unwrap();
        plan.set_action(
            litefilesync_core::PlanItemId::from_index(2),
            Action::CopyToLeft,
        )
        .unwrap();
        let mut output = Vec::new();

        write_plan(&mut output, &plan).unwrap();

        let output = String::from_utf8(output).unwrap();
        let copy_right = format!(
            "COPY_TO_RIGHT left={} right={}",
            native_path_text(&Path::new("Dir").join("new")),
            native_path_text(&Path::new("dir").join("new"))
        );
        let copy_left = format!(
            "COPY_TO_LEFT left={} right={}",
            native_path_text(&Path::new("Dir").join("existing")),
            native_path_text(&Path::new("dir").join("existing"))
        );
        assert!(output.contains(&copy_right), "output: {output}");
        assert!(output.contains(&copy_left), "output: {output}");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_unambiguous_and_reversible_by_inspection() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::path::PathBuf;

        let native = |bytes: &[u8]| {
            RelativePath::new(PathBuf::from(OsString::from_vec(bytes.to_vec()))).unwrap()
        };
        let invalid_ff = native(b"A\xff");
        let invalid_fe = native(b"A\xfe");
        let literal_escape = native(b"A\\xFF");

        assert_eq!(path_text(&invalid_ff), r"A\xFF");
        assert_eq!(path_text(&invalid_fe), r"A\xFE");
        assert_ne!(path_text(&invalid_ff), path_text(&invalid_fe));
        assert_eq!(path_text(&literal_escape), r"A\\xFF");
    }

    #[cfg(windows)]
    #[test]
    fn unpaired_surrogates_are_unambiguous() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::path::PathBuf;

        let path = RelativePath::new(PathBuf::from(OsString::from_wide(&[
            u16::from(b'A'),
            0xd800,
        ])))
        .unwrap();
        assert_eq!(path_text(&path), r"A\uD800");
    }
}
