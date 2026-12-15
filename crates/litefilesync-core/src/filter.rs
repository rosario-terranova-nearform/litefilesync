//! Ordered, explicit gitignore-style filter rules.
//!
//! A path is excluded when the last rule that matches it (or one of its
//! ancestor directories) is an exclusion. `!pattern` re-includes, so a
//! negated rule can rescue a descendant of an excluded directory. There is no
//! separate whitelist precedence, and nothing is read implicitly: no
//! `.gitignore`, no global Git excludes and no hidden-file rules.

use std::path::{Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::case::{resolve_case_matching, CaseMatching};
use crate::{CaseSensitivity, RelativePath};

/// A filter rule that could not be compiled.
#[derive(Debug, thiserror::Error)]
#[error("invalid filter pattern '{pattern}': {message}")]
pub struct FilterError {
    pub pattern: String,
    pub message: String,
}

#[derive(Clone, Debug)]
struct Rule {
    line: String,
    negated: bool,
    matcher: Gitignore,
}

/// An ordered list of exclusion and re-inclusion rules shared by both roots.
#[derive(Clone, Debug, Default)]
pub struct FilterSet {
    rules: Vec<Rule>,
}

impl PartialEq for FilterSet {
    fn eq(&self, other: &Self) -> bool {
        self.patterns().eq(other.patterns())
    }
}

impl Eq for FilterSet {}

impl FilterSet {
    /// Compiles rules in order. Blank lines and lines starting with `#` are skipped.
    ///
    /// `case_insensitive` makes every rule ignore ASCII and Unicode case
    /// differences; no Unicode normalization is applied.
    pub fn parse<S: AsRef<str>>(
        lines: impl IntoIterator<Item = S>,
        case_insensitive: bool,
    ) -> Result<Self, FilterError> {
        let mut rules = Vec::new();
        for line in lines {
            let line = line.as_ref().trim_end_matches(['\r', '\n']);
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let mut builder = GitignoreBuilder::new("");
            builder
                .case_insensitive(case_insensitive)
                .map_err(|error| FilterError {
                    pattern: line.to_owned(),
                    message: error.to_string(),
                })?;
            builder.add_line(None, line).map_err(|error| FilterError {
                pattern: line.to_owned(),
                message: error.to_string(),
            })?;
            let matcher = builder.build().map_err(|error| FilterError {
                pattern: line.to_owned(),
                message: error.to_string(),
            })?;
            rules.push(Rule {
                line: line.to_owned(),
                negated: line.starts_with('!'),
                matcher,
            });
        }
        Ok(Self { rules })
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// The accepted rules in order, suitable for storing in a profile.
    pub fn patterns(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().map(|rule| rule.line.as_str())
    }

    /// Returns the index of the rule that decides `path`, if any matches.
    fn deciding_rule(&self, path: &Path, is_dir: bool) -> Option<usize> {
        let mut decided = None;
        for (index, rule) in self.rules.iter().enumerate() {
            if rule_matches(&rule.matcher, path, is_dir) {
                decided = Some(index);
            }
        }
        decided
    }

    /// Whether the entry at `path` is excluded.
    pub fn is_excluded(&self, path: &RelativePath, is_dir: bool) -> bool {
        self.deciding_rule(path.as_path(), is_dir)
            .is_some_and(|index| !self.rules[index].negated)
    }

    /// Whether an excluded directory can be skipped without visiting its contents.
    ///
    /// Pruning is unsafe when a later negated rule could re-include a descendant.
    pub fn can_prune(&self, path: &RelativePath) -> bool {
        match self.deciding_rule(path.as_path(), true) {
            Some(index) if !self.rules[index].negated => {
                !self.rules[index + 1..].iter().any(|rule| rule.negated)
            }
            _ => false,
        }
    }
}

/// A rule matches a path when it matches the path itself or any ancestor directory.
fn rule_matches(matcher: &Gitignore, path: &Path, is_dir: bool) -> bool {
    let mut prefix = PathBuf::new();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        prefix.push(component);
        let directory = components.peek().is_some() || is_dir;
        if !matcher.matched(&prefix, directory).is_none() {
            return true;
        }
    }
    false
}

/// Reports whether filters must ignore case for this comparison.
///
/// Filters follow the effective path policy: only a known case-insensitive
/// match makes them case-insensitive, so an excluded path and its
/// case-variant counterpart are treated alike.
pub fn filters_ignore_case(requested: CaseSensitivity, left: &Path, right: &Path) -> bool {
    resolve_case_matching(requested, left, right) == CaseMatching::Insensitive
}
