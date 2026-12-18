//! Profile storage and `CLI > profile > default` option resolution.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use litefilesync_core::{
    filters_ignore_case, CompareOptions, DeletionPolicy, FilterSet, Mode, ScanCancellation,
    ScanOptions, ScanRoots, VersioningOptions,
};
use serde::{Deserialize, Serialize};

use crate::cli::{
    CaseSensitivityValue, ComparisonArgs, DeletionPolicyValue, ModeValue, ProtectionArgs,
};

pub const SCHEMA_VERSION: i64 = 1;
const DEFAULT_MTIME_TOLERANCE_MS: u64 = 2_000;
const CONFIG_DIR_VARIABLE: &str = "LITEFILESYNC_CONFIG_DIR";

/// The complete `profiles.toml` document.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileFile {
    pub schema_version: i64,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

impl Default for ProfileFile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            profiles: BTreeMap::new(),
        }
    }
}

/// A named, self-contained profile. Approval and permanent deletion have no field.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub left: String,
    pub right: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ModeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_tolerance_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_sensitivity: Option<CaseSensitivityValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_policy: Option<DeletionPolicyValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_versioning_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_versioning_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<String>,
}

/// Parses and validates a profile document without touching the filesystem.
pub fn parse_profiles(text: &str) -> anyhow::Result<ProfileFile> {
    let value: toml::Value = toml::from_str(text).context("profiles.toml is not valid TOML")?;
    match value.get("schema_version") {
        Some(toml::Value::Integer(SCHEMA_VERSION)) => {}
        Some(other) => {
            bail!("unsupported profiles schema_version {other}; expected {SCHEMA_VERSION}")
        }
        None => bail!("profiles.toml has no schema_version; expected {SCHEMA_VERSION}"),
    }
    let file: ProfileFile = value
        .try_into()
        .context("profiles.toml does not match the profile schema")?;
    for (name, profile) in &file.profiles {
        validate_profile(name, profile)?;
    }
    Ok(file)
}

pub fn render_profiles(file: &ProfileFile) -> anyhow::Result<String> {
    toml::to_string_pretty(file).context("failed to serialize profiles")
}

fn is_overlapping(first: &Path, second: &Path) -> bool {
    first.starts_with(second) || second.starts_with(first)
}

/// Rejects relative paths, overlapping backup locations and invalid filters.
pub fn validate_profile(name: &str, profile: &Profile) -> anyhow::Result<()> {
    let check = || -> anyhow::Result<()> {
        if name.is_empty() {
            bail!("profile names must not be empty");
        }
        for (label, value) in [("left", &profile.left), ("right", &profile.right)] {
            if !Path::new(value).is_absolute() {
                bail!("{label} root '{value}' must be an absolute path");
            }
        }
        let backups = [
            ("left_versioning_path", &profile.left_versioning_path),
            ("right_versioning_path", &profile.right_versioning_path),
        ]
        .into_iter()
        .filter_map(|(label, value)| value.as_ref().map(|value| (label, Path::new(value))))
        .collect::<Vec<_>>();
        for (label, path) in &backups {
            if !path.is_absolute() {
                bail!("{label} '{}' must be an absolute path", path.display());
            }
            for root in [&profile.left, &profile.right] {
                if is_overlapping(path, Path::new(root)) {
                    bail!(
                        "{label} '{}' overlaps the synchronized root '{root}'",
                        path.display()
                    );
                }
            }
        }
        if let [(_, first), (_, second)] = backups[..] {
            if is_overlapping(first, second) {
                bail!("the left and right versioning paths overlap");
            }
        }
        FilterSet::parse(&profile.filters, false)?;
        Ok(())
    };
    check().with_context(|| format!("invalid profile '{name}'"))
}

/// The profiles file: `$LITEFILESYNC_CONFIG_DIR/profiles.toml` or the platform config directory.
pub fn profiles_path() -> anyhow::Result<PathBuf> {
    if let Some(directory) = std::env::var_os(CONFIG_DIR_VARIABLE) {
        return Ok(PathBuf::from(directory).join("profiles.toml"));
    }
    let directories = directories::ProjectDirs::from("", "", "litefilesync")
        .ok_or_else(|| anyhow!("cannot determine a configuration directory"))?;
    Ok(directories.config_dir().join("profiles.toml"))
}

fn load_file(path: &Path) -> anyhow::Result<Option<ProfileFile>> {
    match fs::read_to_string(path) {
        Ok(text) => parse_profiles(&text)
            .with_context(|| format!("cannot use '{}'", path.display()))
            .map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read '{}'", path.display())),
    }
}

pub fn load_profile(path: &Path, name: &str) -> anyhow::Result<Profile> {
    load_file(path)?
        .and_then(|mut file| file.profiles.remove(name))
        .ok_or_else(|| anyhow!("profile '{name}' was not found in '{}'", path.display()))
}

/// Stores a profile, refusing to replace one without `force`. The whole file is
/// rewritten through a temporary file and a rename.
pub fn save_profile(path: &Path, name: &str, profile: Profile, force: bool) -> anyhow::Result<()> {
    validate_profile(name, &profile)?;
    let mut file = load_file(path)?.unwrap_or_default();
    if file.profiles.contains_key(name) && !force {
        bail!("profile '{name}' already exists; use --force to replace it");
    }
    file.profiles.insert(name.to_owned(), profile);
    let text = render_profiles(&file)?;
    let directory = path
        .parent()
        .ok_or_else(|| anyhow!("'{}' has no parent directory", path.display()))?;
    fs::create_dir_all(directory)
        .with_context(|| format!("cannot create '{}'", directory.display()))?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)
        .context("cannot create a temporary profiles file")?;
    temporary.write_all(text.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("cannot replace '{}'", path.display()))?;
    Ok(())
}

/// Effective options after applying `CLI > profile > default`.
#[derive(Clone, Debug)]
pub struct Settings {
    pub left: PathBuf,
    pub right: PathBuf,
    pub profile: Option<String>,
    pub mode: Option<Mode>,
    pub compare: CompareOptions,
    pub deletion_policy: DeletionPolicy,
    pub versioning: VersioningOptions,
    pub filters: Vec<String>,
}

pub struct SettingsInput<'a> {
    pub roots: Option<(&'a Path, &'a Path)>,
    pub profile: Option<&'a str>,
    pub mode: Option<ModeValue>,
    pub comparison: &'a ComparisonArgs,
    pub protection: &'a ProtectionArgs,
    pub permanent_deletion: bool,
}

impl Settings {
    /// Resolves settings, reading `profiles.toml` only when a profile is named.
    pub fn resolve(input: &SettingsInput<'_>) -> anyhow::Result<Self> {
        let profile = match input.profile {
            Some(name) => Some((name, load_profile(&profiles_path()?, name)?)),
            None => None,
        };
        Self::resolve_with(input, profile)
    }

    pub fn resolve_with(
        input: &SettingsInput<'_>,
        profile: Option<(&str, Profile)>,
    ) -> anyhow::Result<Self> {
        let name = profile.as_ref().map(|(name, _)| (*name).to_owned());
        let profile = profile.map(|(_, profile)| profile);
        let stored = profile.clone().unwrap_or_default();
        let (left, right) = match (input.roots, &profile) {
            (Some((left, right)), None) => (left.to_path_buf(), right.to_path_buf()),
            (None, Some(profile)) => (PathBuf::from(&profile.left), PathBuf::from(&profile.right)),
            _ => bail!("exactly one of two roots or --profile is required"),
        };
        let comparison = input.comparison;
        let hash = if comparison.no_hash {
            false
        } else if comparison.hash {
            true
        } else {
            stored.hash.unwrap_or(false)
        };
        let compare = CompareOptions {
            mtime_tolerance: Duration::from_millis(
                comparison
                    .mtime_tolerance_ms
                    .or(stored.mtime_tolerance_ms)
                    .unwrap_or(DEFAULT_MTIME_TOLERANCE_MS),
            ),
            hash,
            case_sensitivity: comparison
                .case_sensitivity
                .or(stored.case_sensitivity)
                .unwrap_or_default()
                .into(),
        };
        // Permanent deletion is a per-run CLI opt-in and never comes from a profile.
        let deletion_policy = if input.permanent_deletion {
            DeletionPolicy::Permanent
        } else {
            match input
                .protection
                .deletion_policy
                .or(stored.delete_policy)
                .unwrap_or_default()
            {
                DeletionPolicyValue::Versioning => DeletionPolicy::Versioning,
                DeletionPolicyValue::Trash => DeletionPolicy::Trash,
            }
        };
        let versioning = VersioningOptions::new(
            input
                .protection
                .left_versioning_path
                .clone()
                .or_else(|| stored.left_versioning_path.map(PathBuf::from)),
            input
                .protection
                .right_versioning_path
                .clone()
                .or_else(|| stored.right_versioning_path.map(PathBuf::from)),
        )
        .context("invalid versioning configuration")?;
        let filters = if comparison.filter.is_empty() && comparison.filter_file.is_empty() {
            stored.filters
        } else {
            read_cli_filters(comparison)?
        };
        FilterSet::parse(&filters, false)?;

        Ok(Self {
            left,
            right,
            profile: name,
            mode: input.mode.or(stored.mode).map(Mode::from),
            compare,
            deletion_policy,
            versioning,
            filters,
        })
    }

    /// Scan options with this run's filters, applied identically to both roots.
    pub fn scan_options(
        &self,
        roots: &ScanRoots,
        cancellation: ScanCancellation,
    ) -> anyhow::Result<ScanOptions> {
        let ignore_case =
            filters_ignore_case(self.compare.case_sensitivity, roots.left(), roots.right());
        Ok(ScanOptions {
            cancellation,
            filter: FilterSet::parse(&self.filters, ignore_case)?,
        })
    }

    /// One line naming every effective option, printed with the plan.
    pub fn describe(&self) -> String {
        format!(
            "SETTINGS profile={} hash={} mtime_tolerance_ms={} case={} filters={}",
            self.profile.as_deref().unwrap_or("none"),
            self.compare.hash,
            self.compare.mtime_tolerance.as_millis(),
            format!("{:?}", self.compare.case_sensitivity).to_lowercase(),
            self.filters.len()
        )
    }
}

/// Filter files come first, in order, followed by `--filter` rules in order.
fn read_cli_filters(comparison: &ComparisonArgs) -> anyhow::Result<Vec<String>> {
    let mut filters = Vec::new();
    for path in &comparison.filter_file {
        let text = fs::read_to_string(path)
            .with_context(|| format!("cannot read filter file '{}'", path.display()))?;
        filters.extend(
            text.lines()
                .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
                .map(str::to_owned),
        );
    }
    filters.extend(comparison.filter.iter().cloned());
    Ok(filters)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute(name: &str) -> String {
        std::env::temp_dir()
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    fn profile() -> Profile {
        Profile {
            left: absolute("left"),
            right: absolute("right"),
            mode: Some(ModeValue::Mirror),
            hash: Some(true),
            mtime_tolerance_ms: Some(500),
            case_sensitivity: Some(CaseSensitivityValue::Insensitive),
            delete_policy: Some(DeletionPolicyValue::Trash),
            left_versioning_path: Some(absolute("backup-left")),
            right_versioning_path: Some(absolute("backup-right")),
            filters: vec![String::from("target/"), String::from("!keep.tmp")],
        }
    }

    fn input<'a>(
        comparison: &'a ComparisonArgs,
        protection: &'a ProtectionArgs,
    ) -> SettingsInput<'a> {
        SettingsInput {
            roots: None,
            profile: Some("work"),
            mode: None,
            comparison,
            protection,
            permanent_deletion: false,
        }
    }

    #[test]
    fn profiles_round_trip_through_toml() {
        let mut file = ProfileFile::default();
        file.profiles.insert(String::from("work"), profile());
        let text = render_profiles(&file).unwrap();
        assert!(text.contains("schema_version = 1"));
        assert!(text.contains("[profiles.work]"));
        assert_eq!(parse_profiles(&text).unwrap(), file);
    }

    #[test]
    fn serialized_profiles_have_no_approval_or_permanent_fields() {
        let mut file = ProfileFile::default();
        file.profiles.insert(String::from("work"), profile());
        let text = render_profiles(&file).unwrap();
        for forbidden in ["yes", "permanent", "confirm"] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
        for field in [
            "yes = true",
            "permanent_deletion = true",
            "delete_policy = \"permanent\"",
        ] {
            let text = format!(
                "schema_version = 1\n[profiles.p]\nleft = {:?}\nright = {:?}\n{field}\n",
                absolute("l"),
                absolute("r")
            );
            assert!(parse_profiles(&text).is_err(), "{field}");
        }
    }

    #[test]
    fn invalid_documents_are_rejected_before_use() {
        let base = |extra: &str| {
            format!(
                "schema_version = 1\n[profiles.p]\nleft = {:?}\nright = {:?}\n{extra}\n",
                absolute("l"),
                absolute("r")
            )
        };
        assert!(parse_profiles(&base("")).is_ok());
        assert!(parse_profiles("[profiles]").is_err());
        assert!(parse_profiles("schema_version = 2").is_err());
        assert!(parse_profiles("schema_version = \"1\"").is_err());
        assert!(parse_profiles(&format!("{}\nunknown = 1", base(""))).is_err());
        assert!(parse_profiles(&base("surprise = 1")).is_err());
        assert!(parse_profiles(&base("mode = \"bidirectional\"")).is_err());
        assert!(parse_profiles(&base("case_sensitivity = \"maybe\"")).is_err());
        assert!(parse_profiles(&base("filters = [\"{a\"]")).is_err());
        assert!(parse_profiles(
            "schema_version = 1\n[profiles.p]\nleft = \"relative\"\nright = \"/r\"\n"
        )
        .is_err());
        assert!(parse_profiles(&base("left_versioning_path = \"relative\"")).is_err());
    }

    #[test]
    fn backup_paths_must_not_overlap_roots_or_each_other() {
        let mut inside = profile();
        inside.left_versioning_path = Some(format!("{}/backup", inside.left));
        assert!(validate_profile("p", &inside).is_err());
        let mut contains = profile();
        contains.right_versioning_path = Some(absolute(""));
        assert!(validate_profile("p", &contains).is_err());
        let mut same = profile();
        same.right_versioning_path = same.left_versioning_path.clone();
        assert!(validate_profile("p", &same).is_err());
    }

    #[test]
    fn save_refuses_overwrite_unless_forced_and_writes_atomically() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested").join("profiles.toml");
        save_profile(&path, "work", profile(), false).unwrap();
        let original = fs::read_to_string(&path).unwrap();

        let mut changed = profile();
        changed.hash = Some(false);
        assert!(save_profile(&path, "work", changed.clone(), false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        save_profile(&path, "other", profile(), false).unwrap();
        save_profile(&path, "work", changed.clone(), true).unwrap();
        assert_eq!(load_profile(&path, "work").unwrap(), changed);
        assert_eq!(load_profile(&path, "other").unwrap(), profile());
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert!(load_profile(&path, "missing").is_err());
    }

    #[test]
    fn malformed_files_are_never_overwritten_by_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.toml");
        fs::write(&path, "schema_version = 99").unwrap();
        assert!(save_profile(&path, "work", profile(), true).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "schema_version = 99");
        assert!(load_profile(&path, "work").is_err());
    }

    #[test]
    fn cli_overrides_profile_which_overrides_defaults_for_every_category() {
        let none = ComparisonArgs::default();
        let protection = ProtectionArgs::default();

        // Profile values apply when the CLI is silent.
        let settings =
            Settings::resolve_with(&input(&none, &protection), Some(("work", profile()))).unwrap();
        assert_eq!(settings.mode, Some(Mode::Mirror));
        assert!(settings.compare.hash);
        assert_eq!(settings.compare.mtime_tolerance, Duration::from_millis(500));
        assert_eq!(
            settings.compare.case_sensitivity,
            litefilesync_core::CaseSensitivity::Insensitive
        );
        assert_eq!(settings.deletion_policy, DeletionPolicy::Trash);
        assert_eq!(
            settings.versioning.left(),
            Some(Path::new(&absolute("backup-left")))
        );
        assert_eq!(settings.filters, ["target/", "!keep.tmp"]);

        // The CLI wins in each category.
        let comparison = ComparisonArgs {
            no_hash: true,
            mtime_tolerance_ms: Some(10),
            case_sensitivity: Some(CaseSensitivityValue::Sensitive),
            filter: vec![String::from("*.log")],
            ..ComparisonArgs::default()
        };
        let protection = ProtectionArgs {
            deletion_policy: Some(DeletionPolicyValue::Versioning),
            left_versioning_path: Some(PathBuf::from(absolute("cli-left"))),
            right_versioning_path: None,
        };
        let mut cli = input(&comparison, &protection);
        cli.mode = Some(ModeValue::Update);
        let settings = Settings::resolve_with(&cli, Some(("work", profile()))).unwrap();
        assert_eq!(settings.mode, Some(Mode::Update));
        assert!(!settings.compare.hash);
        assert_eq!(settings.compare.mtime_tolerance, Duration::from_millis(10));
        assert_eq!(
            settings.compare.case_sensitivity,
            litefilesync_core::CaseSensitivity::Sensitive
        );
        assert_eq!(settings.deletion_policy, DeletionPolicy::Versioning);
        assert_eq!(
            settings.versioning.left(),
            Some(Path::new(&absolute("cli-left")))
        );
        assert_eq!(
            settings.versioning.right(),
            Some(Path::new(&absolute("backup-right")))
        );
        assert_eq!(settings.filters, ["*.log"]);

        // Without a profile the documented defaults apply.
        let protection = ProtectionArgs::default();
        let roots = (Path::new("l"), Path::new("r"));
        let defaults = SettingsInput {
            roots: Some(roots),
            profile: None,
            ..input(&none, &protection)
        };
        let settings = Settings::resolve_with(&defaults, None).unwrap();
        assert_eq!(settings.mode, None);
        assert!(!settings.compare.hash);
        assert_eq!(
            settings.compare.mtime_tolerance,
            Duration::from_millis(2_000)
        );
        assert_eq!(settings.deletion_policy, DeletionPolicy::Versioning);
        assert!(settings.filters.is_empty());
    }

    #[test]
    fn permanent_deletion_comes_only_from_the_cli_and_filter_files_precede_flags() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("rules");
        fs::write(&file, "# comment\n*.tmp\r\n\n!keep.tmp\n").unwrap();
        let comparison = ComparisonArgs {
            filter: vec![String::from("last/")],
            filter_file: vec![file],
            ..ComparisonArgs::default()
        };
        let protection = ProtectionArgs::default();
        let mut cli = input(&comparison, &protection);
        cli.permanent_deletion = true;
        let settings = Settings::resolve_with(&cli, Some(("work", profile()))).unwrap();
        assert_eq!(settings.deletion_policy, DeletionPolicy::Permanent);
        assert_eq!(settings.filters, ["*.tmp", "!keep.tmp", "last/"]);
        assert!(settings.describe().contains("profile=work"));
        assert!(settings.describe().contains("filters=3"));
    }
}
