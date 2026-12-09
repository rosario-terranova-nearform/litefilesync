mod cli;
mod output;

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use litefilesync_core::{compare_with_options, scan, validate_roots, CompareOptions};

use crate::cli::{Cli, Commands, CompareArgs};

const EXIT_NO_DIFFERENCES: u8 = 0;
const EXIT_DIFFERENCES: u8 = 1;
const EXIT_SCAN_OR_COMPARE_FAILURE: u8 = 3;
const EXIT_INTERRUPTED: i32 = 130;

fn main() -> ExitCode {
    let cli = Cli::parse();

    if let Err(error) = ctrlc::set_handler(|| std::process::exit(EXIT_INTERRUPTED)) {
        eprintln!("litefilesync: failed to install Ctrl-C handler: {error}");
        return ExitCode::from(EXIT_SCAN_OR_COMPARE_FAILURE);
    }

    match run(cli) {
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
        None => {
            let (Some(_left), Some(_right)) = (cli.left, cli.right) else {
                unreachable!("clap requires two roots when no subcommand is used")
            };
            eprintln!("litefilesync: the interactive TUI is not yet available");
            Ok(EXIT_SCAN_OR_COMPARE_FAILURE)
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
    let left = scan(roots.left()).context("failed to scan the left root")?;
    let right = scan(roots.right()).context("failed to scan the right root")?;
    let options = CompareOptions {
        mtime_tolerance: Duration::from_millis(arguments.mtime_tolerance_ms),
        hash: arguments.hash,
        case_sensitivity: arguments.case_sensitivity.into(),
    };
    let comparison = compare_with_options(&left, &right, &options);

    let differences = comparison
        .differences
        .iter()
        .filter(|difference| !difference.is_equal())
        .count();
    let exit_code = if comparison.has_structural_issues() {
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
