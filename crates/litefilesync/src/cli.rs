use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use litefilesync_core::{CaseSensitivity, Mode};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Compare and synchronize two local directory trees",
    args_conflicts_with_subcommands = true,
    subcommand_precedence_over_arg = true,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,
    /// Left root for the interactive TUI.
    #[arg(value_name = "LEFT", requires = "right")]
    pub left: Option<PathBuf>,
    /// Right root for the interactive TUI.
    #[arg(value_name = "RIGHT")]
    pub right: Option<PathBuf>,
    /// Initial synchronization mode for the interactive TUI.
    #[arg(long, value_enum, default_value_t = ModeValue::Update, requires = "left")]
    pub mode: ModeValue,
    /// Protection for deleted and replaced data in the interactive TUI.
    #[arg(long, value_enum, default_value_t = DeletionPolicyValue::Versioning, requires = "left")]
    pub deletion_policy: DeletionPolicyValue,
    /// Select permanent TUI deletion for this run; the dialog still requires DELETE.
    #[arg(long, conflicts_with = "deletion_policy", requires = "left")]
    pub permanent_deletion: bool,
    /// Absolute versioning directory override for the left TUI root.
    #[arg(long, value_name = "PATH", requires = "left")]
    pub left_versioning_path: Option<PathBuf>,
    /// Absolute versioning directory override for the right TUI root.
    #[arg(long, value_name = "PATH", requires = "left")]
    pub right_versioning_path: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Print all non-equal differences without modifying either root.
    Compare(CompareArgs),
    /// Review, confirm and execute a synchronization plan.
    Sync(SyncArgs),
}

#[derive(Clone, Debug, Args)]
pub struct ComparisonArgs {
    /// Compare paired regular files using streamed BLAKE3 hashes.
    #[arg(long)]
    pub hash: bool,
    /// Inclusive modification-time tolerance in milliseconds.
    #[arg(long, visible_alias = "mtime-tolerance", default_value_t = 2_000)]
    pub mtime_tolerance_ms: u64,
    /// Relative-path case matching policy.
    #[arg(
        long = "case",
        visible_alias = "case-sensitivity",
        value_enum,
        default_value_t = CaseSensitivityValue::Auto
    )]
    pub case_sensitivity: CaseSensitivityValue,
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// Left directory tree.
    #[arg(value_name = "LEFT", required = true)]
    pub left: PathBuf,
    /// Right directory tree.
    #[arg(value_name = "RIGHT", required = true)]
    pub right: PathBuf,
    #[command(flatten)]
    pub comparison: ComparisonArgs,
}

#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Left directory tree.
    #[arg(value_name = "LEFT", required = true)]
    pub left: PathBuf,
    /// Right directory tree.
    #[arg(value_name = "RIGHT", required = true)]
    pub right: PathBuf,
    /// Synchronization direction and right-only deletion behavior.
    #[arg(long, value_enum, required = true)]
    pub mode: ModeValue,
    #[command(flatten)]
    pub comparison: ComparisonArgs,
    /// Print the plan without approval, execution or backup artifacts.
    #[arg(long)]
    pub dry_run: bool,
    /// Preauthorize the displayed plan for noninteractive execution.
    #[arg(long)]
    pub yes: bool,
    /// Protection for deleted and replaced data.
    #[arg(long, value_enum, default_value_t = DeletionPolicyValue::Versioning)]
    pub deletion_policy: DeletionPolicyValue,
    /// Select permanent deletion for this run instead of data protection.
    #[arg(long, conflicts_with = "deletion_policy")]
    pub permanent_deletion: bool,
    /// Explicit DELETE token required for noninteractive permanent deletion.
    #[arg(long, value_name = "DELETE", requires = "permanent_deletion")]
    pub confirm_permanent_deletion: Option<String>,
    /// Absolute versioning directory override for the left root.
    #[arg(long, value_name = "PATH")]
    pub left_versioning_path: Option<PathBuf>,
    /// Absolute versioning directory override for the right root.
    #[arg(long, value_name = "PATH")]
    pub right_versioning_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum CaseSensitivityValue {
    #[default]
    Auto,
    Sensitive,
    Insensitive,
}

impl From<CaseSensitivityValue> for CaseSensitivity {
    fn from(value: CaseSensitivityValue) -> Self {
        match value {
            CaseSensitivityValue::Auto => Self::Auto,
            CaseSensitivityValue::Sensitive => Self::Sensitive,
            CaseSensitivityValue::Insensitive => Self::Insensitive,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum ModeValue {
    Mirror,
    #[default]
    Update,
}

impl From<ModeValue> for Mode {
    fn from(value: ModeValue) -> Self {
        match value {
            ModeValue::Mirror => Self::Mirror,
            ModeValue::Update => Self::Update,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum DeletionPolicyValue {
    #[default]
    Versioning,
    Trash,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_requires_an_explicit_mode_for_positional_roots() {
        let error = Cli::try_parse_from(["litefilesync", "sync", "left", "right"])
            .err()
            .unwrap();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn permanent_confirmation_requires_the_permanent_opt_in() {
        let error = Cli::try_parse_from([
            "litefilesync",
            "sync",
            "left",
            "right",
            "--mode",
            "mirror",
            "--confirm-permanent-deletion",
            "DELETE",
        ])
        .err()
        .unwrap();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn top_level_mode_without_roots_is_a_usage_error() {
        let error = Cli::try_parse_from(["litefilesync", "--mode", "mirror"])
            .err()
            .unwrap();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn tui_roots_default_to_update_and_accept_mirror() {
        let cli = Cli::try_parse_from(["litefilesync", "left", "right"]).unwrap();
        assert_eq!(cli.mode, ModeValue::Update);
        assert_eq!(cli.deletion_policy, DeletionPolicyValue::Versioning);
        assert!(!cli.permanent_deletion);
        let cli =
            Cli::try_parse_from(["litefilesync", "left", "right", "--mode", "mirror"]).unwrap();
        assert_eq!(cli.mode, ModeValue::Mirror);
    }

    #[test]
    fn tui_permanent_deletion_is_startup_only_and_custom_paths_are_accepted() {
        let cli = Cli::try_parse_from([
            "litefilesync",
            "left",
            "right",
            "--deletion-policy",
            "trash",
        ])
        .unwrap();
        assert_eq!(cli.deletion_policy, DeletionPolicyValue::Trash);

        let cli =
            Cli::try_parse_from(["litefilesync", "left", "right", "--permanent-deletion"]).unwrap();
        assert!(cli.permanent_deletion);

        let cli = Cli::try_parse_from([
            "litefilesync",
            "left",
            "right",
            "--left-versioning-path",
            "/backups/left",
            "--right-versioning-path",
            "/backups/right",
        ])
        .unwrap();
        assert_eq!(
            cli.left_versioning_path,
            Some(PathBuf::from("/backups/left"))
        );
        assert_eq!(
            cli.right_versioning_path,
            Some(PathBuf::from("/backups/right"))
        );
    }
}
