mod cancel;
mod cli;
mod output;
mod sync;
mod tui;

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use litefilesync_core::{
    compare_with_options_cancellable, scan_with_options, validate_roots, CompareOptions,
    DeletionPolicy, SafetyPolicy, ScanOptions, VersioningOptions,
};

use crate::cli::{Cli, Commands, CompareArgs, DeletionPolicyValue};

const EXIT_NO_DIFFERENCES: u8 = 0;
const EXIT_DIFFERENCES: u8 = 1;
const EXIT_SCAN_OR_COMPARE_FAILURE: u8 = 3;
const EXIT_INTERRUPTED: u8 = 130;

fn main() -> ExitCode {
    let cli = Cli::parse();

    if let Err(error) = cancel::install_handler() {
        eprintln!("litefilesync: failed to install Ctrl-C handler: {error}");
        return ExitCode::from(EXIT_SCAN_OR_COMPARE_FAILURE);
    }

    let result = run(cli);
    if cancel::is_interrupted() {
        return ExitCode::from(EXIT_INTERRUPTED);
    }
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("litefilesync: {error:#}");
            ExitCode::from(EXIT_SCAN_OR_COMPARE_FAILURE)
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<u8> {
    match cli.command {
        Some(Commands::Compare(arguments)) => run_compare(&arguments),
        Some(Commands::Sync(arguments)) => sync::run(&arguments),
        None => {
            let (Some(left), Some(right)) = (cli.left, cli.right) else {
                unreachable!("clap requires two roots when no subcommand is used")
            };
            let deletion_policy = if cli.permanent_deletion {
                DeletionPolicy::Permanent
            } else {
                match cli.deletion_policy {
                    DeletionPolicyValue::Versioning => DeletionPolicy::Versioning,
                    DeletionPolicyValue::Trash => DeletionPolicy::Trash,
                }
            };
            let versioning =
                VersioningOptions::new(cli.left_versioning_path, cli.right_versioning_path)
                    .context("invalid TUI versioning configuration")?;
            tui::run(
                left,
                right,
                cli.mode.into(),
                SafetyPolicy::new(deletion_policy, versioning),
            )
        }
    }
}

fn run_compare(arguments: &CompareArgs) -> anyhow::Result<u8> {
    let roots = validate_roots(&arguments.left, &arguments.right).with_context(|| {
        format!(
            "cannot compare '{}' and '{}'",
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
    let options = CompareOptions {
        mtime_tolerance: Duration::from_millis(arguments.comparison.mtime_tolerance_ms),
        hash: arguments.comparison.hash,
        case_sensitivity: arguments.comparison.case_sensitivity.into(),
    };
    let comparison =
        compare_with_options_cancellable(&left, &right, &options, &cancel::scan_cancellation())?;

    let differences = comparison
        .differences
        .iter()
        .filter(|difference| !difference.is_equal())
        .count();
    let exit_code = if cancel::is_interrupted() {
        EXIT_INTERRUPTED
    } else if comparison.has_structural_issues() {
        EXIT_SCAN_OR_COMPARE_FAILURE
    } else if differences == 0 {
        EXIT_NO_DIFFERENCES
    } else {
        EXIT_DIFFERENCES
    };

    let stdout = io::stdout();
    let mut writer = io::BufWriter::new(stdout.lock());
    let write_result =
        output::write_comparison(&mut writer, &comparison).and_then(|_| writer.flush());
    match write_result {
        Ok(()) => Ok(exit_code),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(exit_code),
        Err(error) => Err(error).context("failed to write comparison output"),
    }
}
