use litefilesync_core::{ActionStatus, ExecuteReport, Plan};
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

    pub fn render(&mut self, frame: &mut Frame, area: Rect, plan: &Plan, report: &ExecuteReport) {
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
            let result = &report.results()[result_index];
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
    use super::*;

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
}
