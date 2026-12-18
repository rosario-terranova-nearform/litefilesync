#[cfg(test)]
use std::cell::Cell as StdCell;

use litefilesync_core::{ActionResult, ActionStatus, ExecuteReport, Plan};
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Cell, Row, Table};
use ratatui::Frame;

use super::list::Navigation;

/// A virtualized index of unsuccessful non-skip execution actions.
///
/// The backing report and plan remain owned by the application. Rendering only
/// resolves rows in the current viewport, even for very large result sets.
pub struct ExecutionErrorList {
    result_indices: Vec<usize>,
    selected: Option<usize>,
    offset: usize,
    viewport_height: usize,
    #[cfg(test)]
    result_accesses: StdCell<u64>,
}

impl ExecutionErrorList {
    pub fn empty() -> Self {
        Self::from_indices(Vec::new())
    }

    pub fn from_report(report: &ExecuteReport) -> Self {
        let indices = report
            .results()
            .iter()
            .enumerate()
            .filter(|(_, result)| {
                result.action != litefilesync_core::Action::Skip
                    && result.status != ActionStatus::Completed
            })
            .map(|(index, _)| index)
            .collect();
        Self::from_indices(indices)
    }

    fn from_indices(result_indices: Vec<usize>) -> Self {
        let selected = (!result_indices.is_empty()).then_some(0);
        Self {
            result_indices,
            selected,
            offset: 0,
            viewport_height: 1,
            #[cfg(test)]
            result_accesses: StdCell::new(0),
        }
    }

    pub fn len(&self) -> usize {
        self.result_indices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.result_indices.is_empty()
    }

    pub fn navigate(&mut self, navigation: Navigation) {
        let Some(selected) = self.selected else {
            return;
        };
        let last = self.result_indices.len().saturating_sub(1);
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

    fn ensure_selection_visible(&mut self) {
        let height = self.viewport_height.max(1);
        self.offset = self
            .offset
            .min(self.result_indices.len().saturating_sub(height));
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

    fn visible_range(&self) -> std::ops::Range<usize> {
        let end = (self.offset + self.viewport_height.max(1)).min(self.result_indices.len());
        self.offset.min(end)..end
    }

    pub fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        plan: &Plan,
        report: &ExecuteReport,
    ) {
        self.render_results(frame, area, plan, report.results());
    }

    fn render_results(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        plan: &Plan,
        results: &[ActionResult],
    ) {
        let block = Block::default()
            .title(format!(
                "Execution issues: {} | e/Esc: return to comparison",
                self.result_indices.len()
            ))
            .borders(Borders::ALL);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height <= 1 {
            return;
        }

        self.viewport_height = usize::from(inner.height - 1);
        self.ensure_selection_visible();
        let rows = self.visible_range().map(|visible_index| {
            let result_index = self.result_indices[visible_index];
            #[cfg(test)]
            self.result_accesses.set(self.result_accesses.get() + 1);
            let result = &results[result_index];
            let item = plan.item(result.item).expect("execution result plan item");
            let difference = plan
                .difference(item.diff_id())
                .expect("execution result difference");
            let path = difference.path().as_path().to_string_lossy();
            let severe = result.error.as_ref().is_some_and(|error| error.severe);
            let status = match (result.status, severe) {
                (ActionStatus::Completed, _) => "COMPLETED",
                (ActionStatus::Skipped, false) => "SKIPPED",
                (ActionStatus::Cancelled, false) => "CANCELLED",
                (ActionStatus::Failed, false) => "FAILED",
                (_, true) => "SEVERE",
            };
            let context = result.error.as_ref().map_or_else(
                || {
                    if result.status == ActionStatus::Cancelled {
                        String::from("not started after cancellation was requested")
                    } else {
                        String::from("action did not complete")
                    }
                },
                |error| format!("{:?}: {}", error.kind, error),
            );
            let selected = self.selected == Some(visible_index);
            let marker = if selected { "> " } else { "  " };
            let mut style = if severe || result.status == ActionStatus::Failed {
                Style::default().fg(Color::Red)
            } else {
                Style::default().fg(Color::Yellow)
            };
            if selected {
                style = style.bg(Color::DarkGray).add_modifier(Modifier::BOLD);
            }
            if severe {
                style = style.add_modifier(Modifier::BOLD);
            }
            Row::new(vec![
                Cell::from(format!("{marker}{status}")),
                Cell::from(format!("{:?}", result.action)),
                Cell::from(path.into_owned()),
                Cell::from(context),
            ])
            .style(style)
        });
        let header = Row::new(vec!["  Status", "Action", "Relative path", "Error context"])
            .style(Style::default().add_modifier(Modifier::BOLD));
        let table = Table::new(
            rows,
            [
                Constraint::Length(12),
                Constraint::Length(14),
                Constraint::Percentage(35),
                Constraint::Percentage(65),
            ],
        )
        .header(header)
        .column_spacing(1);
        frame.render_widget(table, inner);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use litefilesync_core::{
        Action, ActionError, ActionErrorKind, CompareOptions, Comparison, Diff, Entry, EntryKind,
        Mode, PlanItemId, RelativePath, SafetyPolicy,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn plan() -> Plan {
        let entry = Entry {
            path: RelativePath::new("file").unwrap(),
            kind: EntryKind::File,
            size: 1,
            mtime: None,
            symlink_target: None,
            content_hash: None,
            permissions: Default::default(),
        };
        Plan::automatic(
            Comparison {
                left_root: PathBuf::from("left"),
                right_root: PathBuf::from("right"),
                options: CompareOptions::default(),
                differences: vec![Diff::LeftOnly { left: entry }],
                issues: Vec::new(),
            },
            Mode::Update,
            SafetyPolicy::default(),
        )
        .unwrap()
    }

    fn result(status: ActionStatus) -> ActionResult {
        ActionResult {
            item: PlanItemId::from_index(0),
            action: Action::CopyToRight,
            status,
            error: None,
        }
    }

    #[test]
    fn large_error_indices_navigate_without_scanning_the_backing_results() {
        let mut list = ExecutionErrorList::from_indices((0..500_000).collect());
        list.viewport_height = 20;
        list.navigate(Navigation::End);

        assert_eq!(list.selected, Some(499_999));
        assert_eq!(list.visible_range(), 499_980..500_000);

        list.navigate(Navigation::PageUp);
        assert_eq!(list.selected, Some(499_979));
        assert_eq!(list.visible_range(), 499_979..499_999);
    }

    #[test]
    fn large_error_rendering_resolves_only_viewport_results() {
        let results = vec![result(ActionStatus::Cancelled); 500_000];
        let plan = plan();
        let mut list = ExecutionErrorList::from_indices((0..500_000).collect());
        list.viewport_height = 20;
        list.navigate(Navigation::End);
        let backend = TestBackend::new(120, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        list.result_accesses.set(0);

        terminal
            .draw(|frame| list.render_results(frame, frame.area(), &plan, &results))
            .unwrap();

        assert_eq!(list.viewport_height, 9);
        assert_eq!(list.result_accesses.get(), 9);
        assert_eq!(list.visible_range(), 499_991..500_000);
    }

    #[test]
    fn severe_restoration_errors_are_visible_and_emphasized() {
        let mut severe = result(ActionStatus::Failed);
        severe.error = Some(ActionError {
            kind: ActionErrorKind::Restoration,
            path: PathBuf::from("right/file"),
            message: String::from("old data remains at the backup location"),
            severe: true,
        });
        let plan = plan();
        let mut list = ExecutionErrorList::from_indices(vec![0]);
        let backend = TestBackend::new(160, 8);
        let mut terminal = Terminal::new(backend).unwrap();

        terminal
            .draw(|frame| list.render_results(frame, frame.area(), &plan, &[severe]))
            .unwrap();

        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("SEVERE"));
        assert!(text.contains("Restoration"));
        assert!(text.contains("old data remains at the backup location"));
        let severe_cell = (0..buffer.area.width)
            .map(|x| &buffer[(x, 2)])
            .find(|cell| cell.symbol() == "S")
            .expect("severe status cell");
        assert_eq!(severe_cell.fg, Color::Red);
        assert!(severe_cell.modifier.contains(Modifier::BOLD));
    }
}
