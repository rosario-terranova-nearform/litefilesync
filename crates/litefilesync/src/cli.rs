use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use litefilesync_core::{CaseSensitivity, Mode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Compare and synchronize two local directory trees",
    args_conflicts_with_subcommands = true,
    subcommand_precedence_over_arg = true,
    arg_required_else_help = true,
    group(clap::ArgGroup::new("source").args(["left", "profile"]))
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
    #[command(flatten)]
    pub profile: ProfileArg,
    /// Initial synchronization mode for the interactive TUI (default: update).
    #[arg(long, value_enum, requires = "source")]
    pub mode: Option<ModeValue>,
    #[command(flatten)]
    pub comparison: ComparisonArgs,
    #[command(flatten)]
    pub protection: ProtectionArgs,
    /// Select permanent TUI deletion for this run; the dialog still requires DELETE.
    #[arg(long, conflicts_with = "deletion_policy", requires = "source")]
    pub permanent_deletion: bool,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Print all non-equal differences without modifying either root.
    Compare(CompareArgs),
    /// Review, confirm and execute a synchronization plan.
    Sync(SyncArgs),
    /// Manage saved profiles.
    #[command(subcommand)]
    Profile(ProfileCommand),
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// Save a profile without executing any synchronization.
    Save(SaveArgs),
}

/// Selects a saved profile instead of positional roots.
#[derive(Clone, Debug, Args)]
pub struct ProfileArg {
    /// Load roots and defaults from a saved profile.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,
}

/// Comparison and filter options. Unset values fall back to the profile, then defaults.
#[derive(Clone, Debug, Default, Args)]
pub struct ComparisonArgs {
    /// Compare paired regular files using streamed BLAKE3 hashes.
    #[arg(long, overrides_with = "no_hash")]
    pub hash: bool,
    /// Disable hashing even when the profile enables it.
    #[arg(long, overrides_with = "hash")]
    pub no_hash: bool,
    /// Inclusive modification-time tolerance in milliseconds (default: 2000).
    #[arg(long, visible_alias = "mtime-tolerance")]
    pub mtime_tolerance_ms: Option<u64>,
    /// Relative-path case matching policy (default: auto).
    #[arg(long = "case", visible_alias = "case-sensitivity", value_enum)]
    pub case_sensitivity: Option<CaseSensitivityValue>,
    /// Gitignore-style filter rule; repeat for ordered rules. `!` re-includes.
    #[arg(long = "filter", value_name = "PATTERN")]
    pub filter: Vec<String>,
    /// File of filter rules, one per line; applied before any --filter rules.
    #[arg(long, value_name = "PATH")]
    pub filter_file: Vec<PathBuf>,
}

/// Protection options for deleted and replaced data.
#[derive(Clone, Debug, Default, Args)]
pub struct ProtectionArgs {
    /// Protection for deleted and replaced data (default: versioning).
    #[arg(long, value_enum)]
    pub deletion_policy: Option<DeletionPolicyValue>,
    /// Absolute versioning directory override for the left root.
    #[arg(long, value_name = "PATH")]
    pub left_versioning_path: Option<PathBuf>,
    /// Absolute versioning directory override for the right root.
    #[arg(long, value_name = "PATH")]
    pub right_versioning_path: Option<PathBuf>,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("source").required(true).args(["left", "profile"])))]
pub struct CompareArgs {
    /// Left directory tree.
    #[arg(value_name = "LEFT", requires = "right")]
    pub left: Option<PathBuf>,
    /// Right directory tree.
    #[arg(value_name = "RIGHT")]
    pub right: Option<PathBuf>,
    #[command(flatten)]
    pub profile: ProfileArg,
    #[command(flatten)]
    pub comparison: ComparisonArgs,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("source").required(true).args(["left", "profile"])))]
pub struct SyncArgs {
    /// Left directory tree.
    #[arg(value_name = "LEFT", requires = "right")]
    pub left: Option<PathBuf>,
    /// Right directory tree.
    #[arg(value_name = "RIGHT")]
    pub right: Option<PathBuf>,
    #[command(flatten)]
    pub profile: ProfileArg,
    /// Synchronization direction and right-only deletion behavior (a profile may supply it).
    #[arg(long, value_enum, required_unless_present = "profile")]
    pub mode: Option<ModeValue>,
    #[command(flatten)]
    pub comparison: ComparisonArgs,
    /// Print the plan without approval, execution or backup artifacts.
    #[arg(long)]
    pub dry_run: bool,
    /// Preauthorize the displayed plan for noninteractive execution.
    #[arg(long)]
    pub yes: bool,
    #[command(flatten)]
    pub protection: ProtectionArgs,
    /// Select permanent deletion for this run instead of data protection.
    #[arg(long, conflicts_with = "deletion_policy")]
    pub permanent_deletion: bool,
    /// Explicit DELETE token required for noninteractive permanent deletion.
    #[arg(long, value_name = "DELETE", requires = "permanent_deletion")]
    pub confirm_permanent_deletion: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("source").args(["left"])))]
pub struct SaveArgs {
    /// Profile name.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// Left directory tree.
    #[arg(value_name = "LEFT")]
    pub left: PathBuf,
    /// Right directory tree.
    #[arg(value_name = "RIGHT")]
    pub right: PathBuf,
    /// Synchronization mode to store.
    #[arg(long, value_enum)]
    pub mode: Option<ModeValue>,
    #[command(flatten)]
    pub comparison: ComparisonArgs,
    #[command(flatten)]
    pub protection: ProtectionArgs,
    /// Replace an existing profile with the same name.
    #[arg(long)]
    pub force: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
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

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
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

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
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
        assert_eq!(cli.mode, None);
        assert_eq!(cli.protection.deletion_policy, None);
        assert!(!cli.permanent_deletion);
        let cli =
            Cli::try_parse_from(["litefilesync", "left", "right", "--mode", "mirror"]).unwrap();
        assert_eq!(cli.mode, Some(ModeValue::Mirror));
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
        assert_eq!(
            cli.protection.deletion_policy,
            Some(DeletionPolicyValue::Trash)
        );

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
            cli.protection.left_versioning_path,
            Some(PathBuf::from("/backups/left"))
        );
        assert_eq!(
            cli.protection.right_versioning_path,
            Some(PathBuf::from("/backups/right"))
        );
    }

    #[test]
    fn profile_conflicts_with_positional_roots_and_permanent_cannot_be_saved() {
        for arguments in [
            vec!["litefilesync", "left", "right", "--profile", "work"],
            vec![
                "litefilesync",
                "compare",
                "left",
                "right",
                "--profile",
                "work",
            ],
            vec!["litefilesync", "sync", "left", "right", "--profile", "work"],
        ] {
            let error = Cli::try_parse_from(arguments).err().unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
        for arguments in [
            vec![
                "litefilesync",
                "profile",
                "save",
                "work",
                "l",
                "r",
                "--permanent-deletion",
            ],
            vec!["litefilesync", "profile", "save", "work", "l", "r", "--yes"],
        ] {
            let error = Cli::try_parse_from(arguments).err().unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        }
    }

    #[test]
    fn profiles_replace_positional_roots_and_the_sync_mode() {
        let cli = Cli::try_parse_from(["litefilesync", "--profile", "work"]).unwrap();
        assert_eq!(cli.profile.profile.as_deref(), Some("work"));
        Cli::try_parse_from(["litefilesync", "compare", "--profile", "work"]).unwrap();
        Cli::try_parse_from(["litefilesync", "sync", "--profile", "work", "--yes"]).unwrap();
        let error = Cli::try_parse_from(["litefilesync", "sync"]).err().unwrap();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }
}
