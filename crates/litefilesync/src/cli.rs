use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use litefilesync_core::CaseSensitivity;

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
    /// Left root for the future interactive TUI.
    #[arg(value_name = "LEFT", requires = "right")]
    pub left: Option<PathBuf>,
    /// Right root for the future interactive TUI.
    #[arg(value_name = "RIGHT")]
    pub right: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Print all non-equal differences without modifying either root.
    Compare(CompareArgs),
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// Left directory tree.
    #[arg(value_name = "LEFT", required = true)]
    pub left: PathBuf,
    /// Right directory tree.
    #[arg(value_name = "RIGHT", required = true)]
    pub right: PathBuf,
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
