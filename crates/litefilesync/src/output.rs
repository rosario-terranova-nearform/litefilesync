use std::io::{self, Write};

use litefilesync_core::{
    Comparison, ConflictReason, Diff, Entry, IssueSeverity, RelativePath, ScanIssueKind, ScanSide,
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
    writeln!(
        writer,
        "{label} left={} right={}",
        path_text(&left.path),
        path_text(&right.path)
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
