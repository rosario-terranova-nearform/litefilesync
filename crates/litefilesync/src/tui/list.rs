use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

#[cfg(test)]
use std::cell::Cell;

use litefilesync_core::{
    Action, ActionOrigin, ComparisonIssue, Diff, Entry, EntryKind, IssueSeverity, Plan, PlanItemId,
    RelativePath, ScanIssueKind, ScanSide,
};
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Cell as TableCell, Row as TableRow, Table};
use ratatui::Frame;

use super::worker::PreparedComparison;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Navigation {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowDifference {
    LeftOnly,
    RightOnly,
    NewerLeft,
    NewerRight,
    Equal,
    Conflict,
    StructuralConflict,
    Issue,
}

impl RowDifference {
    fn from_difference(difference: &Diff) -> Self {
        match difference {
            Diff::LeftOnly { .. } => Self::LeftOnly,
            Diff::RightOnly { .. } => Self::RightOnly,
            Diff::NewerLeft { .. } => Self::NewerLeft,
            Diff::NewerRight { .. } => Self::NewerRight,
            Diff::Equal { .. } => Self::Equal,
            Diff::Conflict { .. } => Self::Conflict,
            Diff::StructuralConflict { .. } => Self::StructuralConflict,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::LeftOnly => "left only",
            Self::RightOnly => "right only",
            Self::NewerLeft => "newer left",
            Self::NewerRight => "newer right",
            Self::Equal => "equal",
            Self::Conflict => "conflict",
            Self::StructuralConflict => "structural conflict",
            Self::Issue => "scan issue",
        }
    }
}

#[derive(Clone, Debug)]
struct SideDisplay {
    path: String,
    kind: Option<EntryKind>,
    warning: bool,
    structural_issue: bool,
    unsupported: bool,
}

impl SideDisplay {
    fn from_entries(entries: &[Entry]) -> Option<Self> {
        let first = entries.first()?;
        let path = entries
            .iter()
            .map(|entry| entry.path.as_path().to_string_lossy())
            .collect::<Vec<_>>()
            .join(" | ");
        Some(Self {
            path,
            kind: Some(first.kind),
            warning: false,
            structural_issue: false,
            unsupported: false,
        })
    }

    fn from_issue(issue: &ComparisonIssue) -> Self {
        Self {
            path: issue.path().as_path().to_string_lossy().into_owned(),
            kind: None,
            warning: false,
            structural_issue: false,
            unsupported: false,
        }
    }

    fn apply_issue(&mut self, issue: &ComparisonIssue) {
        self.warning |= issue.issue.severity == IssueSeverity::Warning;
        self.structural_issue |= issue.is_structural();
        self.unsupported |= issue.issue.kind == ScanIssueKind::UnsupportedSpecialFile;
    }

    fn has_issue(&self) -> bool {
        self.warning || self.structural_issue || self.unsupported
    }
}

#[derive(Clone, Debug)]
pub struct ComparisonRow {
    sort_path: RelativePath,
    left: Option<SideDisplay>,
    right: Option<SideDisplay>,
    difference: RowDifference,
    plan_item: Option<PlanItemId>,
    action: Option<Action>,
    origin: Option<ActionOrigin>,
    nonempty_directory: bool,
}

impl ComparisonRow {
    fn from_difference(index: usize, difference: &Diff, prepared: &PreparedComparison) -> Self {
        let item = prepared.plan().and_then(|plan| plan.items().get(index));
        Self {
            sort_path: difference.path().clone(),
            left: SideDisplay::from_entries(difference.left_entries()),
            right: SideDisplay::from_entries(difference.right_entries()),
            difference: RowDifference::from_difference(difference),
            plan_item: item.map(|item| item.id()),
            action: item.map(|item| item.action()),
            origin: item.map(|item| item.origin()),
            nonempty_directory: false,
        }
    }

    fn issue(path: &RelativePath) -> Self {
        Self {
            sort_path: path.clone(),
            left: None,
            right: None,
            difference: RowDifference::Issue,
            plan_item: None,
            action: None,
            origin: None,
            nonempty_directory: false,
        }
    }

    pub const fn difference(&self) -> RowDifference {
        self.difference
    }

    pub const fn is_nonempty_directory(&self) -> bool {
        self.nonempty_directory
    }

    fn has_issue(&self) -> bool {
        self.left.as_ref().is_some_and(SideDisplay::has_issue)
            || self.right.as_ref().is_some_and(SideDisplay::has_issue)
    }

    fn is_structural_conflict(&self) -> bool {
        self.difference == RowDifference::StructuralConflict
    }

    fn include(&self, show_all: bool, lowercase_filter: &str) -> bool {
        let included_by_view =
            show_all || self.difference != RowDifference::Equal || self.has_issue();
        if !included_by_view {
            return false;
        }
        if lowercase_filter.is_empty() {
            return true;
        }
        [&self.left, &self.right]
            .into_iter()
            .flatten()
            .any(|side| side.path.to_lowercase().contains(lowercase_filter))
    }

    fn side_text(&self, side: Option<&SideDisplay>) -> String {
        let Some(side) = side else {
            return String::new();
        };
        let kind = match (side.kind, self.nonempty_directory) {
            (Some(EntryKind::Directory), true) => "[D+]",
            (Some(EntryKind::Directory), false) => "[D]",
            (Some(EntryKind::File), _) => "[F]",
            (Some(EntryKind::Symlink), _) => "[S]",
            (None, _) => "[?]",
        };
        let mut marker = String::new();
        if self.is_structural_conflict() {
            marker.push_str("!!");
        }
        if side.structural_issue {
            marker.push('!');
        }
        if side.unsupported {
            marker.push('?');
        } else if side.warning {
            marker.push('!');
        }
        format!("{marker}{kind} {}", side.path)
    }

    fn action_text(&self) -> String {
        if self.is_structural_conflict() {
            return String::from("!skip");
        }
        let Some(action) = self.action else {
            return String::from("n/a");
        };
        let action = match action {
            Action::CopyToRight => "->",
            Action::CopyToLeft => "<-",
            Action::DeleteLeft => "del-L",
            Action::DeleteRight => "del-R",
            Action::Skip => "skip",
        };
        if self.nonempty_directory || self.origin == Some(ActionOrigin::Derived) {
            format!("({action})")
        } else if self.origin == Some(ActionOrigin::UserOverride) {
            format!("*{action}")
        } else {
            action.to_string()
        }
    }

    fn style(&self) -> Style {
        if self.is_structural_conflict()
            || self.left.as_ref().is_some_and(|side| side.structural_issue)
            || self
                .right
                .as_ref()
                .is_some_and(|side| side.structural_issue)
        {
            Style::default().fg(Color::Red)
        } else if self.difference == RowDifference::Conflict || self.has_issue() {
            Style::default().fg(Color::Yellow)
        } else if self.nonempty_directory {
            Style::default().fg(Color::Cyan)
        } else if self.difference == RowDifference::Equal {
            Style::default().fg(Color::DarkGray)
        } else {
            Style::default()
        }
    }

    #[cfg(test)]
    fn synthetic(index: usize) -> Self {
        let sort_path = RelativePath::new(format!("directory/file-{index:06}.txt")).unwrap();
        let path = sort_path.as_path().to_string_lossy().into_owned();
        Self {
            sort_path,
            left: Some(SideDisplay {
                path,
                kind: Some(EntryKind::File),
                warning: false,
                structural_issue: false,
                unsupported: false,
            }),
            right: None,
            difference: RowDifference::LeftOnly,
            plan_item: None,
            action: Some(Action::CopyToRight),
            origin: Some(ActionOrigin::Proposed),
            nonempty_directory: false,
        }
    }
}

/// A sorted backing list and a cached display index.
///
/// Filtering and view changes rebuild `visible`, while drawing and navigation
/// only index into the requested viewport and the selected row.
pub struct ComparisonList {
    rows: Vec<ComparisonRow>,
    visible: Vec<usize>,
    selected: Option<usize>,
    offset: usize,
    pub(super) viewport_height: usize,
    show_all: bool,
    filter: String,
    #[cfg(test)]
    row_accesses: Cell<u64>,
}

impl ComparisonList {
    pub fn empty() -> Self {
        Self::from_rows(Vec::new(), false, String::new())
    }

    pub fn from_prepared(prepared: &PreparedComparison, show_all: bool, filter: String) -> Self {
        let comparison = prepared.comparison();
        let mut rows = comparison
            .differences
            .iter()
            .enumerate()
            .map(|(index, difference)| ComparisonRow::from_difference(index, difference, prepared))
            .collect::<Vec<_>>();
        let mut row_by_path = HashMap::<PathBuf, usize>::new();

        for (index, difference) in comparison.differences.iter().enumerate() {
            for entry in difference
                .left_entries()
                .iter()
                .chain(difference.right_entries())
            {
                row_by_path
                    .entry(entry.path.as_path().to_path_buf())
                    .or_insert(index);
            }
        }

        let mut directories = HashMap::<PathBuf, usize>::new();
        for (index, difference) in comparison.differences.iter().enumerate() {
            for entry in difference
                .left_entries()
                .iter()
                .chain(difference.right_entries())
            {
                if entry.kind == EntryKind::Directory {
                    directories.insert(entry.path.as_path().to_path_buf(), index);
                }
            }
        }
        for difference in &comparison.differences {
            for entry in difference
                .left_entries()
                .iter()
                .chain(difference.right_entries())
            {
                for ancestor in entry.path.as_path().ancestors().skip(1) {
                    if ancestor.as_os_str().is_empty() {
                        break;
                    }
                    if let Some(index) = directories.get(ancestor) {
                        rows[*index].nonempty_directory = true;
                    }
                }
            }
        }

        for issue in &comparison.issues {
            for ancestor in issue.path().as_path().ancestors().skip(1) {
                if ancestor.as_os_str().is_empty() {
                    break;
                }
                if let Some(index) = directories.get(ancestor) {
                    rows[*index].nonempty_directory = true;
                }
            }
            let index = if let Some(index) = row_by_path.get(issue.path().as_path()) {
                *index
            } else {
                let index = rows.len();
                rows.push(ComparisonRow::issue(issue.path()));
                row_by_path.insert(issue.path().as_path().to_path_buf(), index);
                index
            };
            let side = match issue.side {
                ScanSide::Left => &mut rows[index].left,
                ScanSide::Right => &mut rows[index].right,
            };
            side.get_or_insert_with(|| SideDisplay::from_issue(issue))
                .apply_issue(issue);
        }

        rows.sort_by(|left, right| left.sort_path.cmp(&right.sort_path));
        Self::from_rows(rows, show_all, filter)
    }

    fn from_rows(rows: Vec<ComparisonRow>, show_all: bool, filter: String) -> Self {
        let mut list = Self {
            rows,
            visible: Vec::new(),
            selected: None,
            offset: 0,
            viewport_height: 1,
            show_all,
            filter,
            #[cfg(test)]
            row_accesses: Cell::new(0),
        };
        list.rebuild_visible();
        list
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn visible_len(&self) -> usize {
        self.visible.len()
    }

    pub fn show_all(&self) -> bool {
        self.show_all
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn selected_position(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_row(&self) -> Option<&ComparisonRow> {
        let row = self.visible_row(self.selected?)?;
        Some(row)
    }

    pub fn selected_plan_item(&self) -> Option<PlanItemId> {
        self.selected_row()?.plan_item
    }

    /// Refreshes cached action markers after core-validated edits or replanning.
    /// Selection, filtering and the display index remain unchanged.
    pub fn refresh_actions(&mut self, plan: &Plan) {
        for row in &mut self.rows {
            let Some(id) = row.plan_item else {
                continue;
            };
            let item = plan
                .item(id)
                .expect("comparison rows retain valid plan IDs");
            row.action = Some(item.action());
            row.origin = Some(item.origin());
        }
    }

    pub fn toggle_show_all(&mut self) {
        self.show_all = !self.show_all;
        self.rebuild_visible();
    }

    pub fn set_filter(&mut self, filter: String) {
        if self.filter != filter {
            self.filter = filter;
            self.rebuild_visible();
        }
    }

    pub fn clear_filter(&mut self) {
        self.set_filter(String::new());
    }

    pub fn navigate(&mut self, navigation: Navigation) {
        let Some(selected) = self.selected else {
            return;
        };
        let last = self.visible.len().saturating_sub(1);
        let page = self.viewport_height.max(1);
        let next = match navigation {
            Navigation::Up => selected.saturating_sub(1),
            Navigation::Down => (selected + 1).min(last),
            Navigation::PageUp => selected.saturating_sub(page),
            Navigation::PageDown => (selected + page).min(last),
            Navigation::Home => 0,
            Navigation::End => last,
        };
        self.selected = Some(next);
        self.ensure_selection_visible();
    }

    fn visible_row(&self, visible_index: usize) -> Option<&ComparisonRow> {
        let index = *self.visible.get(visible_index)?;
        #[cfg(test)]
        self.row_accesses.set(self.row_accesses.get() + 1);
        self.rows.get(index)
    }

    fn rebuild_visible(&mut self) {
        let old_selected = self
            .selected
            .and_then(|selected| self.visible.get(selected).copied());
        let old_position = self.selected.unwrap_or(0);
        let lowercase_filter = self.filter.to_lowercase();
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.include(self.show_all, &lowercase_filter))
            .map(|(index, _)| index)
            .collect();

        self.selected = if self.visible.is_empty() {
            None
        } else if let Some(selected) =
            old_selected.and_then(|selected| self.visible.binary_search(&selected).ok())
        {
            Some(selected)
        } else {
            Some(old_position.min(self.visible.len() - 1))
        };
        self.ensure_selection_visible();
    }

    fn ensure_selection_visible(&mut self) {
        let height = self.viewport_height.max(1);
        self.offset = self.offset.min(self.visible.len().saturating_sub(height));
        if let Some(selected) = self.selected {
            if selected < self.offset {
                self.offset = selected;
            } else if selected >= self.offset + height {
                self.offset = selected + 1 - height;
            }
        } else {
            self.offset = 0;
        }
    }

    fn visible_range(&self) -> Range<usize> {
        let end = (self.offset + self.viewport_height.max(1)).min(self.visible.len());
        self.offset.min(end)..end
    }

    /// Selects a row from a terminal y-coordinate without scanning the backing list.
    /// The returned index is relative to the cached visible rows.
    #[allow(dead_code)]
    pub fn hit_test(&mut self, area: Rect, y: u16) -> Option<usize> {
        let inner = Block::default().borders(Borders::ALL).inner(area);
        if inner.width == 0 || inner.height <= 1 {
            return None;
        }
        self.viewport_height = usize::from(inner.height - 1);
        self.ensure_selection_visible();
        let first_row = inner.y.checked_add(1)?;
        if y < first_row {
            return None;
        }
        let visible_index = self.offset.checked_add(usize::from(y - first_row))?;
        if !self.visible_range().contains(&visible_index) {
            return None;
        }
        self.visible.get(visible_index)?;
        self.selected = Some(visible_index);
        self.ensure_selection_visible();
        Some(visible_index)
    }

    pub fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let view = if self.show_all { "all" } else { "non-equal" };
        let title = if self.filter.is_empty() {
            format!(
                "Comparison: {} of {} rows ({view})",
                self.visible.len(),
                self.rows.len()
            )
        } else {
            format!(
                "Comparison: {} of {} rows ({view}, filter: {})",
                self.visible.len(),
                self.rows.len(),
                self.filter
            )
        };
        let block = Block::default().title(title).borders(Borders::ALL);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height <= 1 {
            return;
        }

        self.viewport_height = usize::from(inner.height - 1);
        self.ensure_selection_visible();
        let rows = self.visible_range().map(|visible_index| {
            let row = self
                .visible_row(visible_index)
                .expect("the cached visible index must reference a backing row");
            let selected = self.selected == Some(visible_index);
            let selection = if selected { "> " } else { "  " };
            let style = if selected {
                row.style().bg(Color::DarkGray).add_modifier(Modifier::BOLD)
            } else {
                row.style()
            };
            TableRow::new(vec![
                TableCell::from(format!("{selection}{}", row.side_text(row.left.as_ref()))),
                TableCell::from(row.action_text()),
                TableCell::from(row.side_text(row.right.as_ref())),
            ])
            .style(style)
        });
        let header = TableRow::new(vec!["  Left path", "Action", "Right path"])
            .style(Style::default().add_modifier(Modifier::BOLD));
        let table = Table::new(
            rows,
            [
                Constraint::Percentage(45),
                Constraint::Length(8),
                Constraint::Percentage(45),
            ],
        )
        .header(header)
        .column_spacing(1);
        frame.render_widget(table, inner);
    }
}

#[cfg(test)]
mod tests {
    use litefilesync_core::{
        CompareOptions, Comparison, IssueSeverity, Mode, Plan, SafetyPolicy, ScanIssue,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn entry(path: &str, kind: EntryKind) -> Entry {
        Entry {
            path: RelativePath::new(path).unwrap(),
            kind,
            size: 0,
            mtime: None,
            symlink_target: None,
            content_hash: None,
            permissions: Default::default(),
        }
    }

    fn prepared(differences: Vec<Diff>, issues: Vec<ComparisonIssue>) -> PreparedComparison {
        let comparison = Comparison {
            left_root: PathBuf::from("left"),
            right_root: PathBuf::from("right"),
            options: CompareOptions::default(),
            differences,
            issues,
        };
        if comparison.has_structural_issues() {
            PreparedComparison::Blocked(Box::new(comparison))
        } else {
            PreparedComparison::Ready(Box::new(
                Plan::automatic(comparison, Mode::Mirror, SafetyPolicy::default()).unwrap(),
            ))
        }
    }

    #[test]
    fn rows_are_stably_sorted_and_retain_case_specific_spellings() {
        let prepared = prepared(
            vec![
                Diff::RightOnly {
                    right: entry("z-last", EntryKind::File),
                },
                Diff::NewerLeft {
                    left: entry("Docs/File.txt", EntryKind::File),
                    right: entry("docs/file.txt", EntryKind::File),
                },
                Diff::LeftOnly {
                    left: entry("alpha", EntryKind::File),
                },
            ],
            Vec::new(),
        );

        let list = ComparisonList::from_prepared(&prepared, true, String::new());
        let paths = list
            .rows
            .iter()
            .map(|row| &row.sort_path)
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            [
                &RelativePath::new("Docs/File.txt").unwrap(),
                &RelativePath::new("alpha").unwrap(),
                &RelativePath::new("z-last").unwrap(),
            ]
        );
        assert_eq!(
            list.rows[0].left.as_ref().unwrap().path,
            RelativePath::new("Docs/File.txt")
                .unwrap()
                .as_path()
                .to_string_lossy()
        );
        assert_eq!(
            list.rows[0].right.as_ref().unwrap().path,
            RelativePath::new("docs/file.txt")
                .unwrap()
                .as_path()
                .to_string_lossy()
        );
    }

    #[test]
    fn directories_and_issue_only_entries_have_visible_read_only_indicators() {
        let prepared = prepared(
            vec![
                Diff::LeftOnly {
                    left: entry("dir", EntryKind::Directory),
                },
                Diff::LeftOnly {
                    left: entry("dir/file", EntryKind::File),
                },
                Diff::LeftOnly {
                    left: entry("issue-dir", EntryKind::Directory),
                },
            ],
            vec![ComparisonIssue {
                side: ScanSide::Right,
                issue: ScanIssue::unsupported_special_file(
                    RelativePath::new("issue-dir/named-pipe").unwrap(),
                ),
            }],
        );

        let list = ComparisonList::from_prepared(&prepared, true, String::new());
        let directory = list
            .rows
            .iter()
            .find(|row| row.sort_path.as_path() == std::path::Path::new("dir"))
            .unwrap();
        assert!(directory.nonempty_directory);
        assert_eq!(directory.action_text(), "(->)");
        assert!(directory
            .side_text(directory.left.as_ref())
            .contains("[D+]"));

        let issue_directory = list
            .rows
            .iter()
            .find(|row| row.sort_path.as_path() == std::path::Path::new("issue-dir"))
            .unwrap();
        assert!(issue_directory.nonempty_directory);
        assert_eq!(issue_directory.action_text(), "(->)");

        let special = list
            .rows
            .iter()
            .find(|row| row.sort_path.as_path() == std::path::Path::new("issue-dir/named-pipe"))
            .unwrap();
        assert!(special.side_text(special.right.as_ref()).contains("?[?]"));
    }

    #[test]
    fn refreshed_override_markers_preserve_derived_directory_markers() {
        let mut prepared = prepared(
            vec![Diff::LeftOnly {
                left: entry("file", EntryKind::File),
            }],
            Vec::new(),
        );
        let PreparedComparison::Ready(plan) = &mut prepared else {
            unreachable!();
        };
        plan.set_action(PlanItemId::from_index(0), Action::DeleteLeft)
            .unwrap();
        let list = ComparisonList::from_prepared(&prepared, true, String::new());
        assert_eq!(list.rows[0].action_text(), "*del-L");
    }

    #[test]
    fn rendering_and_selection_touch_only_viewport_rows() {
        let rows = (0..500_000).map(ComparisonRow::synthetic).collect();
        let mut list = ComparisonList::from_rows(rows, false, String::new());
        let backend = TestBackend::new(100, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        list.row_accesses.set(0);

        terminal
            .draw(|frame| list.render(frame, frame.area()))
            .unwrap();

        assert_eq!(list.viewport_height, 7);
        assert_eq!(list.row_accesses.get(), 7);
        assert_eq!(list.visible_range(), 0..7);

        assert_eq!(list.hit_test(Rect::new(0, 0, 100, 10), 4), Some(2));
        assert_eq!(list.selected_position(), Some(2));
        assert_eq!(list.hit_test(Rect::new(0, 0, 100, 10), 9), None);
        assert_eq!(list.row_accesses.get(), 7);

        list.navigate(Navigation::End);
        assert_eq!(list.row_accesses.get(), 7);
        assert_eq!(list.visible_range(), 499_993..500_000);
        assert_eq!(
            list.selected_row().unwrap().difference(),
            RowDifference::LeftOnly
        );
        assert_eq!(list.row_accesses.get(), 8);
    }

    #[test]
    fn buffer_contains_two_panels_and_central_actions() {
        let mut rows = vec![ComparisonRow::synthetic(0)];
        rows[0].right = Some(SideDisplay {
            path: String::from("directory/old.txt"),
            kind: Some(EntryKind::File),
            warning: false,
            structural_issue: false,
            unsupported: false,
        });
        rows[0].difference = RowDifference::NewerLeft;
        let mut list = ComparisonList::from_rows(rows, true, String::new());
        let backend = TestBackend::new(120, 8);
        let mut terminal = Terminal::new(backend).unwrap();

        terminal
            .draw(|frame| list.render(frame, frame.area()))
            .unwrap();

        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("Left path"));
        assert!(text.contains("Action"));
        assert!(text.contains("Right path"));
        assert!(text.contains(
            RelativePath::new("directory/file-000000.txt")
                .unwrap()
                .as_path()
                .to_string_lossy()
                .as_ref()
        ));
        assert!(text.contains("directory/old.txt"));
        assert!(text.contains("->"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_display_is_lossy_without_changing_the_core_path() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let native = PathBuf::from(OsString::from_vec(b"dir/non-utf8-\xff".to_vec()));
        let path = RelativePath::new(native.clone()).unwrap();
        let row = ComparisonRow::issue(&path);
        let display = row.sort_path.as_path().to_string_lossy();

        assert!(display.contains('\u{fffd}'));
        assert_eq!(row.sort_path.as_path(), native);
    }

    #[test]
    fn structural_errors_are_included_even_on_equal_rows() {
        let prepared = prepared(
            vec![Diff::Equal {
                left: entry("same", EntryKind::File),
                right: entry("same", EntryKind::File),
            }],
            vec![ComparisonIssue {
                side: ScanSide::Left,
                issue: ScanIssue::new(
                    RelativePath::new("same").unwrap(),
                    IssueSeverity::Error,
                    ScanIssueKind::Read,
                    "read failed",
                ),
            }],
        );

        let list = ComparisonList::from_prepared(&prepared, false, String::new());
        assert_eq!(list.visible_len(), 1);
    }
}
