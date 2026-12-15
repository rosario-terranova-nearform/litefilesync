mod cancel;
mod cli;
mod config;
mod output;
mod sync;
mod tui;

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context;
use clap::{CommandFactory, Parser};
use litefilesync_core::{
    compare_with_options_cancellable, scan_with_options, validate_roots, Mode, SafetyPolicy,
};

use crate::cli::{Cli, Commands, CompareArgs, ProfileCommand, SaveArgs};
use crate::config::{Settings, SettingsInput};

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
        Some(Commands::Profile(ProfileCommand::Save(arguments))) => save_profile(&arguments),
        None => {
            let roots = match (&cli.left, &cli.right) {
                (Some(left), Some(right)) => Some((left.as_path(), right.as_path())),
                _ => None,
            };
            if roots.is_none() && cli.profile.profile.is_none() {
                Cli::command()
                    .error(
                        clap::error::ErrorKind::MissingRequiredArgument,
                        "two roots or --profile <NAME> are required",
                    )
                    .exit();
            }
            let settings = Settings::resolve(&SettingsInput {
                roots,
                profile: cli.profile.profile.as_deref(),
                mode: cli.mode,
                comparison: &cli.comparison,
                protection: &cli.protection,
                permanent_deletion: cli.permanent_deletion,
            })?;
            let safety = SafetyPolicy::new(settings.deletion_policy, settings.versioning.clone());
            tui::run(
                settings.left.clone(),
                settings.right.clone(),
                settings.mode.unwrap_or(Mode::Update),
                settings.compare.clone(),
                settings.filters.clone(),
                safety,
            )
        }
    }
}

fn save_profile(arguments: &SaveArgs) -> anyhow::Result<u8> {
    validate_roots(&arguments.left, &arguments.right).with_context(|| {
        format!(
            "cannot save a profile for '{}' and '{}'",
            arguments.left.display(),
            arguments.right.display()
        )
    })?;
    let absolute = |path: &Path| -> anyhow::Result<String> {
        std::path::absolute(path)?
            .into_os_string()
            .into_string()
            .map_err(|path| anyhow::anyhow!("profile paths must be UTF-8: {path:?}"))
    };
    let settings = Settings::resolve_with(
        &SettingsInput {
            roots: Some((&arguments.left, &arguments.right)),
            profile: None,
            mode: arguments.mode,
            comparison: &arguments.comparison,
            protection: &arguments.protection,
            permanent_deletion: false,
        },
        None,
    )?;
    let profile = config::Profile {
        left: absolute(&arguments.left)?,
        right: absolute(&arguments.right)?,
        mode: arguments.mode,
        hash: (arguments.comparison.hash || arguments.comparison.no_hash)
            .then_some(settings.compare.hash),
        mtime_tolerance_ms: arguments.comparison.mtime_tolerance_ms,
        case_sensitivity: arguments.comparison.case_sensitivity,
        delete_policy: arguments.protection.deletion_policy,
        left_versioning_path: arguments
            .protection
            .left_versioning_path
            .as_deref()
            .map(absolute)
            .transpose()?,
        right_versioning_path: arguments
            .protection
            .right_versioning_path
            .as_deref()
            .map(absolute)
            .transpose()?,
        filters: settings.filters,
    };
    let path = config::profiles_path()?;
    config::save_profile(&path, &arguments.name, profile, arguments.force)?;
    println!("Saved profile '{}' to {}", arguments.name, path.display());
    Ok(EXIT_NO_DIFFERENCES)
}

fn run_compare(arguments: &CompareArgs) -> anyhow::Result<u8> {
    let roots = match (&arguments.left, &arguments.right) {
        (Some(left), Some(right)) => Some((left.as_path(), right.as_path())),
        _ => None,
    };
    let settings = Settings::resolve(&SettingsInput {
        roots,
        profile: arguments.profile.profile.as_deref(),
        mode: None,
        comparison: &arguments.comparison,
        protection: &Default::default(),
        permanent_deletion: false,
    })?;
    let roots = validate_roots(&settings.left, &settings.right).with_context(|| {
        format!(
            "cannot compare '{}' and '{}'",
            settings.left.display(),
            settings.right.display()
        )
    })?;
    let scan_options = settings.scan_options(&roots, cancel::scan_cancellation())?;
    let left = scan_with_options(roots.left(), &scan_options, |_| {})
        .context("failed to scan the left root")?;
    let right = scan_with_options(roots.right(), &scan_options, |_| {})
        .context("failed to scan the right root")?;
    let comparison = compare_with_options_cancellable(
        &left,
        &right,
        &settings.compare,
        &cancel::scan_cancellation(),
    )?;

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
