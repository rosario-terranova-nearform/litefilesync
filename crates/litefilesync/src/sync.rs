use std::io::{self, BufRead, IsTerminal, Write};
use std::time::Duration;

use anyhow::Context;
use litefilesync_core::{
    compare_with_options_cancellable, execute_with_progress, scan_with_options, validate_roots,
    CompareOptions, DeletionPolicy, Mode, PermanentDeletionApproval, Plan, SafetyPolicy,
    ScanOptions, VersioningOptions,
};

use crate::cli::{DeletionPolicyValue, SyncArgs};
use crate::{cancel, output};

const EXIT_SUCCESS: u8 = 0;
const EXIT_CHANGES: u8 = 1;
const EXIT_BEFORE_EXECUTION_FAILURE: u8 = 3;
const EXIT_PARTIAL_EXECUTION: u8 = 4;
const EXIT_CONFIRMATION_DECLINED: u8 = 5;
const EXIT_INTERRUPTED: u8 = 130;

pub fn run(arguments: &SyncArgs) -> anyhow::Result<u8> {
    let stdout = io::stdout();
    let mut writer = io::BufWriter::new(stdout.lock());
    run_with_confirmation(arguments, &mut writer, &mut TerminalConfirmation)
}

trait Confirmation {
    fn is_interactive(&self) -> bool;
    fn confirm_plan(&mut self) -> io::Result<bool>;
    fn confirm_permanent(&mut self) -> io::Result<String>;
}

struct TerminalConfirmation;

impl TerminalConfirmation {
    fn read_answer(prompt: &str) -> io::Result<String> {
        let mut stderr = io::stderr().lock();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;
        let mut answer = String::new();
        io::stdin().lock().read_line(&mut answer)?;
        Ok(answer)
    }
}

impl Confirmation for TerminalConfirmation {
    fn is_interactive(&self) -> bool {
        io::stdin().is_terminal() && io::stderr().is_terminal()
    }

    fn confirm_plan(&mut self) -> io::Result<bool> {
        let answer = Self::read_answer("Execute this synchronization plan? [y/N] ")?;
        Ok(answer_is_yes(&answer))
    }

    fn confirm_permanent(&mut self) -> io::Result<String> {
        Self::read_answer("Permanent deletion cannot protect old data. Type DELETE to continue: ")
    }
}

fn answer_is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn run_with_confirmation(
    arguments: &SyncArgs,
    writer: &mut impl Write,
    confirmation: &mut dyn Confirmation,
) -> anyhow::Result<u8> {
    let roots = validate_roots(&arguments.left, &arguments.right).with_context(|| {
        format!(
            "cannot synchronize '{}' and '{}'",
            arguments.left.display(),
            arguments.right.display()
        )
    })?;
    let scan_options = ScanOptions {
        cancellation: cancel::scan_cancellation(),
    };
    let left = scan_with_options(roots.left(), &scan_options, |_| {})
        .context("failed to scan the left root")?;
    let right = scan_with_options(roots.right(), &scan_options, |_| {})
        .context("failed to scan the right root")?;
    if cancel::is_interrupted() {
        return Ok(EXIT_INTERRUPTED);
    }
    let comparison = compare_with_options_cancellable(
        &left,
        &right,
        &CompareOptions {
            mtime_tolerance: Duration::from_millis(arguments.comparison.mtime_tolerance_ms),
            hash: arguments.comparison.hash,
            case_sensitivity: arguments.comparison.case_sensitivity.into(),
        },
        &cancel::scan_cancellation(),
    )?;
    if cancel::is_interrupted() {
        return Ok(EXIT_INTERRUPTED);
    }
    if comparison.has_structural_issues() {
        output::write_comparison(writer, &comparison)
            .and_then(|_| writer.flush())
            .context("failed to write structural comparison issues")?;
        return Ok(EXIT_BEFORE_EXECUTION_FAILURE);
    }

    let deletion_policy = if arguments.permanent_deletion {
        DeletionPolicy::Permanent
    } else {
        match arguments.deletion_policy {
            DeletionPolicyValue::Versioning => DeletionPolicy::Versioning,
            DeletionPolicyValue::Trash => DeletionPolicy::Trash,
        }
    };
    let versioning = VersioningOptions::new(
        arguments.left_versioning_path.clone(),
        arguments.right_versioning_path.clone(),
    )
    .context("invalid versioning configuration")?;
    let plan = Plan::automatic(
        comparison,
        Mode::from(arguments.mode),
        SafetyPolicy::new(deletion_policy, versioning),
    )
    .context("failed to create a synchronization plan")?;

    output::write_plan(writer, &plan)
        .and_then(|_| writer.flush())
        .context("failed to write the synchronization plan")?;

    let proposed_changes = plan
        .items()
        .iter()
        .any(|item| item.action() != litefilesync_core::Action::Skip);
    if arguments.dry_run {
        return Ok(if proposed_changes || plan_has_conflicts(&plan) {
            EXIT_CHANGES
        } else {
            EXIT_SUCCESS
        });
    }

    if !arguments.yes {
        if !confirmation.is_interactive() {
            eprintln!("litefilesync: interactive confirmation is unavailable; use --yes to preauthorize the displayed plan");
            return Ok(EXIT_CONFIRMATION_DECLINED);
        }
        match confirmation.confirm_plan() {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("litefilesync: synchronization declined");
                return Ok(EXIT_CONFIRMATION_DECLINED);
            }
            Err(error) => {
                eprintln!(
                    "litefilesync: confirmation failed without modifying either root: {error}"
                );
                return Ok(EXIT_CONFIRMATION_DECLINED);
            }
        }
    }

    let approved = if deletion_policy == DeletionPolicy::Permanent {
        let permanent_confirmation = match &arguments.confirm_permanent_deletion {
            Some(value) => value.clone(),
            None if confirmation.is_interactive() => match confirmation.confirm_permanent() {
                Ok(value) => value.trim_end_matches(&['\r', '\n'][..]).to_owned(),
                Err(error) => {
                    eprintln!(
                        "litefilesync: permanent-deletion confirmation failed without modifying either root: {error}"
                    );
                    return Ok(EXIT_CONFIRMATION_DECLINED);
                }
            },
            None => {
                eprintln!("litefilesync: noninteractive permanent deletion requires --confirm-permanent-deletion DELETE");
                return Ok(EXIT_CONFIRMATION_DECLINED);
            }
        };
        let token = match PermanentDeletionApproval::new(&permanent_confirmation) {
            Ok(token) => token,
            Err(_) => {
                eprintln!("litefilesync: permanent deletion was not confirmed with the exact DELETE token");
                return Ok(EXIT_CONFIRMATION_DECLINED);
            }
        };
        plan.approve_permanent(token)
            .context("failed to approve permanent deletion")?
    } else {
        plan.approve().context("failed to approve the plan")?
    };

    let report = execute_with_progress(&approved, cancel::execution_cancellation(), |_| {})
        .context("execution validation failed before running the plan")?;
    if let Err(error) =
        output::write_execution(writer, approved.plan(), &report).and_then(|_| writer.flush())
    {
        eprintln!("litefilesync: failed to write execution results: {error}");
        return Ok(EXIT_PARTIAL_EXECUTION);
    }

    if cancel::is_interrupted() || report.is_cancelled() {
        Ok(EXIT_INTERRUPTED)
    } else if has_partial_execution(approved.plan(), &report) {
        Ok(EXIT_PARTIAL_EXECUTION)
    } else {
        Ok(EXIT_SUCCESS)
    }
}

pub(crate) fn has_partial_execution(
    plan: &Plan,
    report: &litefilesync_core::ExecuteReport,
) -> bool {
    plan_has_conflicts(plan) || report.has_incomplete_actions()
}

fn plan_has_conflicts(plan: &Plan) -> bool {
    plan.summary().conflicts > 0 || plan.summary().structural_conflicts > 0
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::cli::{CaseSensitivityValue, ComparisonArgs, ModeValue};

    struct Declined;

    impl Confirmation for Declined {
        fn is_interactive(&self) -> bool {
            true
        }

        fn confirm_plan(&mut self) -> io::Result<bool> {
            Ok(false)
        }

        fn confirm_permanent(&mut self) -> io::Result<String> {
            panic!("permanent confirmation must not follow a declined plan")
        }
    }

    struct Unavailable;

    impl Confirmation for Unavailable {
        fn is_interactive(&self) -> bool {
            false
        }

        fn confirm_plan(&mut self) -> io::Result<bool> {
            panic!("noninteractive --yes must not prompt for plan approval")
        }

        fn confirm_permanent(&mut self) -> io::Result<String> {
            panic!("missing permanent token must not read interactive input")
        }
    }

    fn arguments(temporary: &TempDir) -> SyncArgs {
        SyncArgs {
            left: temporary.path().join("left"),
            right: temporary.path().join("right"),
            mode: ModeValue::Mirror,
            comparison: ComparisonArgs {
                hash: false,
                mtime_tolerance_ms: 2_000,
                case_sensitivity: CaseSensitivityValue::Sensitive,
            },
            dry_run: false,
            yes: false,
            deletion_policy: DeletionPolicyValue::Versioning,
            permanent_deletion: false,
            confirm_permanent_deletion: None,
            left_versioning_path: None,
            right_versioning_path: None,
        }
    }

    fn roots() -> (TempDir, PathBuf, PathBuf) {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        fs::create_dir(&left).unwrap();
        fs::create_dir(&right).unwrap();
        (temporary, left, right)
    }

    #[test]
    fn empty_and_unrecognized_confirmation_answers_default_to_no() {
        assert!(!answer_is_yes(""));
        assert!(!answer_is_yes("\n"));
        assert!(!answer_is_yes("perhaps\n"));
        assert!(answer_is_yes("y\n"));
        assert!(answer_is_yes("YES\r\n"));
    }

    #[test]
    fn declined_confirmation_preserves_trees_and_creates_no_backup_artifacts() {
        let (temporary, left, right) = roots();
        fs::write(left.join("copy"), b"left").unwrap();
        fs::write(right.join("delete"), b"right").unwrap();
        let arguments = arguments(&temporary);
        let mut output = Vec::new();

        let code = run_with_confirmation(&arguments, &mut output, &mut Declined).unwrap();

        assert_eq!(code, EXIT_CONFIRMATION_DECLINED);
        assert!(!right.join("copy").exists());
        assert_eq!(fs::read(right.join("delete")).unwrap(), b"right");
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 2);
        assert!(String::from_utf8(output)
            .unwrap()
            .contains("PLAN mode=mirror"));
    }

    #[test]
    fn dry_run_has_changes_but_never_requests_approval_or_creates_artifacts() {
        let (temporary, left, right) = roots();
        fs::write(left.join("copy"), b"left").unwrap();
        let mut arguments = arguments(&temporary);
        arguments.dry_run = true;
        arguments.yes = true;
        let mut output = Vec::new();

        let code = run_with_confirmation(&arguments, &mut output, &mut Unavailable).unwrap();

        assert_eq!(code, EXIT_CHANGES);
        assert!(!right.join("copy").exists());
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 2);
    }

    #[test]
    fn noninteractive_permanent_deletion_requires_the_separate_delete_token() {
        let (temporary, _left, right) = roots();
        fs::write(right.join("delete"), b"keep").unwrap();
        let mut arguments = arguments(&temporary);
        arguments.yes = true;
        arguments.permanent_deletion = true;
        let mut output = Vec::new();

        let code = run_with_confirmation(&arguments, &mut output, &mut Unavailable).unwrap();

        assert_eq!(code, EXIT_CONFIRMATION_DECLINED);
        assert_eq!(fs::read(right.join("delete")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 2);
    }
}
