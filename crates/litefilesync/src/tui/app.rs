use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent};
use litefilesync_core::{
    Action, ApprovedPlan, CompareOptions, Comparison, DeletionPolicy, ExecuteReport,
    ExecutionProgress, Mode, PermanentDeletionApproval, Plan, PlanError, SafetyPolicy,
};
use ratatui::layout::Rect;
use ratatui::Frame;

use super::errors::ExecutionErrorList;
use super::list::{ComparisonList, Navigation, RowDifference};
use super::worker::{PreparedComparison, WorkerMessage, WorkerProgress};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum View {
    Progress,
    Comparison,
    Error,
    ExecutionErrors,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerStatus {
    Running,
    Ready,
    Blocked,
    Cancelled,
    Failed,
}

impl WorkerStatus {
    pub fn is_terminal(self) -> bool {
        self != Self::Running
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionStatus {
    Idle,
    Running,
    Finished,
    Failed,
}

impl ExecutionStatus {
    pub fn has_outcome(self) -> bool {
        matches!(self, Self::Finished | Self::Failed)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputMode {
    Normal,
    Filter,
    Help,
}

#[derive(Debug, Eq, PartialEq)]
pub enum AppCommand {
    None,
    Quit,
    RequestRescan,
    StartExecution {
        generation: u64,
        plan: Box<ApprovedPlan>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmAction {
    ChangeMode(Mode),
    Recompare,
    Quit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfirmDialog {
    pub action: ConfirmAction,
    pub message: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyncDialog {
    pub permanent_confirmation: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Dialog {
    Confirm(ConfirmDialog),
    Synchronize(SyncDialog),
}

#[derive(Clone, Debug)]
pub struct IssueDisplay {
    pub line: String,
    pub structural: bool,
}

pub struct App {
    pub(super) left: PathBuf,
    pub(super) right: PathBuf,
    pub(super) options: CompareOptions,
    pub(super) mode: Mode,
    pub(super) safety: SafetyPolicy,
    /// Persistent scan filters; changing them requires a fresh comparison.
    pub(super) filters: Vec<String>,
    pub(super) view: View,
    pub(super) worker_status: WorkerStatus,
    pub(super) progress: Option<WorkerProgress>,
    pub(super) error: Option<String>,
    pub(super) list: ComparisonList,
    prepared: Option<PreparedComparison>,
    issues: Vec<IssueDisplay>,
    structural_issues: usize,
    input_mode: InputMode,
    rescan_pending: bool,
    generation: u64,
    dialog: Option<Dialog>,
    notice: Option<String>,
    execution_status: ExecutionStatus,
    execution_progress: Option<ExecutionProgress>,
    execution_report: Option<ExecuteReport>,
    execution_error: Option<String>,
    execution_generation: u64,
    execution_cancellation_requested: bool,
    error_list: ExecutionErrorList,
}

impl App {
    #[cfg(test)]
    pub fn new(
        left: PathBuf,
        right: PathBuf,
        options: CompareOptions,
        mode: Mode,
        generation: u64,
    ) -> Self {
        Self::with_safety(
            left,
            right,
            options,
            mode,
            SafetyPolicy::default(),
            generation,
        )
    }

    pub fn with_safety(
        left: PathBuf,
        right: PathBuf,
        options: CompareOptions,
        mode: Mode,
        safety: SafetyPolicy,
        generation: u64,
    ) -> Self {
        Self {
            left,
            right,
            options,
            mode,
            safety,
            filters: Vec::new(),
            view: View::Progress,
            worker_status: WorkerStatus::Running,
            progress: None,
            error: None,
            list: ComparisonList::empty(),
            prepared: None,
            issues: Vec::new(),
            structural_issues: 0,
            input_mode: InputMode::Normal,
            rescan_pending: false,
            generation,
            dialog: None,
            notice: None,
            execution_status: ExecutionStatus::Idle,
            execution_progress: None,
            execution_report: None,
            execution_error: None,
            execution_generation: 0,
            execution_cancellation_requested: false,
            error_list: ExecutionErrorList::empty(),
        }
    }

    pub fn with_filters(mut self, filters: Vec<String>) -> Self {
        self.filters = filters;
        self
    }

    pub fn apply(&mut self, message: WorkerMessage) {
        match message {
            WorkerMessage::Progress {
                generation,
                progress,
            } if generation == self.generation && self.worker_status == WorkerStatus::Running => {
                self.progress = Some(progress);
            }
            WorkerMessage::Finished {
                generation,
                prepared,
            } if generation == self.generation => {
                self.worker_status = match prepared {
                    PreparedComparison::Ready(_) => WorkerStatus::Ready,
                    PreparedComparison::Blocked(_) => WorkerStatus::Blocked,
                };
                if let Some(plan) = prepared.plan() {
                    self.mode = plan.mode();
                }
                self.issues = issue_displays(&prepared);
                self.structural_issues =
                    self.issues.iter().filter(|issue| issue.structural).count();
                self.list = ComparisonList::from_prepared(
                    &prepared,
                    self.list.show_all(),
                    self.list.filter().to_owned(),
                );
                self.prepared = Some(prepared);
                self.error = None;
                self.notice = None;
                self.view = View::Comparison;
            }
            WorkerMessage::Cancelled { generation } if generation == self.generation => {
                self.worker_status = WorkerStatus::Cancelled;
                self.view = if self.prepared.is_some() {
                    View::Comparison
                } else {
                    View::Progress
                };
            }
            WorkerMessage::Failed { generation, error } if generation == self.generation => {
                self.worker_status = WorkerStatus::Failed;
                self.error = Some(error);
                self.view = View::Error;
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AppCommand {
        if self.dialog.is_some() {
            return self.handle_dialog_key(key);
        }

        match self.input_mode {
            InputMode::Filter => return self.handle_filter_key(key),
            InputMode::Help => {
                return match key.code {
                    KeyCode::Char('q') | KeyCode::Char('Q') => {
                        self.input_mode = InputMode::Normal;
                        self.request_quit()
                    }
                    KeyCode::Esc | KeyCode::Char('?') => {
                        self.input_mode = InputMode::Normal;
                        AppCommand::None
                    }
                    _ => AppCommand::None,
                };
            }
            InputMode::Normal => {}
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.navigate(Navigation::Up),
            KeyCode::Down | KeyCode::Char('j') => self.navigate(Navigation::Down),
            KeyCode::PageUp => self.navigate(Navigation::PageUp),
            KeyCode::PageDown => self.navigate(Navigation::PageDown),
            KeyCode::Home => self.navigate(Navigation::Home),
            KeyCode::End => self.navigate(Navigation::End),
            KeyCode::Char('a') | KeyCode::Char('A') if self.view != View::ExecutionErrors => {
                self.list.toggle_show_all();
            }
            KeyCode::Char('/') if self.view != View::ExecutionErrors => {
                self.input_mode = InputMode::Filter;
            }
            KeyCode::Esc if self.view == View::ExecutionErrors => {
                self.view = View::Comparison;
            }
            KeyCode::Esc => self.list.clear_filter(),
            KeyCode::Char('?') => self.input_mode = InputMode::Help,
            KeyCode::Char('h') | KeyCode::Char('H') => self.edit_action(Action::CopyToLeft),
            KeyCode::Char('l') | KeyCode::Char('L') => self.edit_action(Action::CopyToRight),
            KeyCode::Char('d') | KeyCode::Char('D') => self.edit_orphan_deletion(),
            KeyCode::Char(' ') => self.edit_action(Action::Skip),
            KeyCode::Char('r') | KeyCode::Char('R') => self.restore_proposed_action(),
            KeyCode::Char('m') | KeyCode::Char('M') => self.request_mode_change(),
            KeyCode::Char('s') | KeyCode::Char('S') => self.open_sync_confirmation(),
            KeyCode::Char('e') | KeyCode::Char('E') => self.toggle_execution_errors(),
            KeyCode::Char('c') | KeyCode::Char('C') => return self.request_recomparison(),
            KeyCode::Char('q') | KeyCode::Char('Q') => return self.request_quit(),
            _ => {}
        }
        AppCommand::None
    }

    fn navigate(&mut self, navigation: Navigation) {
        if self.view == View::ExecutionErrors {
            self.error_list.navigate(navigation);
        } else {
            self.list.navigate(navigation);
        }
    }

    fn handle_filter_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Enter => self.input_mode = InputMode::Normal,
            KeyCode::Esc => {
                self.list.clear_filter();
                self.input_mode = InputMode::Normal;
            }
            KeyCode::Backspace => {
                let mut filter = self.list.filter().to_owned();
                filter.pop();
                self.list.set_filter(filter);
            }
            KeyCode::Char(character) => {
                let mut filter = self.list.filter().to_owned();
                filter.push(character);
                self.list.set_filter(filter);
            }
            _ => {}
        }
        AppCommand::None
    }

    fn handle_dialog_key(&mut self, key: KeyEvent) -> AppCommand {
        if matches!(self.dialog, Some(Dialog::Synchronize(_))) {
            return self.handle_sync_key(key);
        }

        let Some(Dialog::Confirm(dialog)) = &self.dialog else {
            return AppCommand::None;
        };
        let action = dialog.action;
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.dialog = None;
                match action {
                    ConfirmAction::ChangeMode(mode) => self.apply_mode_change(mode),
                    ConfirmAction::Recompare => return self.queue_recomparison(),
                    ConfirmAction::Quit => return AppCommand::Quit,
                }
            }
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.dialog = None;
                self.notice = Some(String::from(
                    "Cancelled; the plan and results are unchanged.",
                ));
            }
            _ => {}
        }
        AppCommand::None
    }

    fn handle_sync_key(&mut self, key: KeyEvent) -> AppCommand {
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.dialog = None;
                self.notice = Some(String::from(
                    "Synchronization cancelled; the plan is unchanged and editable.",
                ));
                AppCommand::None
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => self.confirm_execution(),
            KeyCode::Backspace if self.safety.deletion_policy() == DeletionPolicy::Permanent => {
                if let Some(Dialog::Synchronize(dialog)) = &mut self.dialog {
                    dialog.permanent_confirmation.pop();
                    dialog.error = None;
                }
                AppCommand::None
            }
            KeyCode::Char(character)
                if self.safety.deletion_policy() == DeletionPolicy::Permanent =>
            {
                if let Some(Dialog::Synchronize(dialog)) = &mut self.dialog {
                    if dialog.permanent_confirmation.len() < 32 {
                        dialog.permanent_confirmation.push(character);
                    }
                    dialog.error = None;
                }
                AppCommand::None
            }
            _ => AppCommand::None,
        }
    }

    fn plan_change_unavailable(&self) -> Option<&'static str> {
        if self.execution_status == ExecutionStatus::Running {
            Some("Editing and mode changes are disabled during execution.")
        } else if self.execution_status.has_outcome() {
            Some("The completed plan is retained for inspection; press c to compare again.")
        } else if self.worker_status == WorkerStatus::Running {
            Some("Wait for the active comparison before changing the plan.")
        } else if self.view != View::Comparison {
            Some("Return to the comparison view before changing the plan.")
        } else if self.plan().is_none() {
            Some("No editable plan is available.")
        } else {
            None
        }
    }

    fn edit_orphan_deletion(&mut self) {
        let action = match self.list.selected_row().map(|row| row.difference()) {
            Some(RowDifference::LeftOnly) => Action::DeleteLeft,
            Some(RowDifference::RightOnly) => Action::DeleteRight,
            _ => {
                self.notice = Some(String::from(
                    "Deletion is available only for a left-only or right-only row.",
                ));
                return;
            }
        };
        self.edit_action(action);
    }

    fn restore_proposed_action(&mut self) {
        let Some(id) = self.list.selected_plan_item() else {
            self.notice = Some(String::from("Select an editable comparison row first."));
            return;
        };
        let Some(action) = self
            .plan()
            .and_then(|plan| plan.item(id))
            .map(|item| item.proposed_action())
        else {
            self.notice = Some(String::from(
                "No proposed action is available for this row.",
            ));
            return;
        };
        self.edit_action(action);
    }

    fn edit_action(&mut self, action: Action) {
        if let Some(message) = self.plan_change_unavailable() {
            self.notice = Some(String::from(message));
            return;
        }
        let Some(id) = self.list.selected_plan_item() else {
            self.notice = Some(String::from("Select an editable comparison row first."));
            return;
        };
        let result = match &mut self.prepared {
            Some(PreparedComparison::Ready(plan)) => plan.set_action(id, action),
            _ => unreachable!("plan availability was checked"),
        };
        match result {
            Ok(()) => {
                let prepared = &self.prepared;
                let list = &mut self.list;
                let plan = prepared
                    .as_ref()
                    .and_then(PreparedComparison::plan)
                    .expect("edited plan remains available");
                list.refresh_actions(plan);
                self.notice = Some(String::from("Action updated; plan totals refreshed."));
            }
            Err(error) => {
                self.notice = Some(String::from(action_error_message(&error)));
            }
        }
    }

    fn request_mode_change(&mut self) {
        if let Some(message) = self.plan_change_unavailable() {
            self.notice = Some(String::from(message));
            return;
        }
        let mode = match self.mode {
            Mode::Mirror => Mode::Update,
            Mode::Update => Mode::Mirror,
        };
        if self.has_overrides() {
            self.dialog = Some(Dialog::Confirm(ConfirmDialog {
                action: ConfirmAction::ChangeMode(mode),
                message: format!(
                    "Switch to {mode:?} mode and discard all user overrides? Proposed actions will be recomputed without rescanning."
                ),
            }));
        } else {
            self.apply_mode_change(mode);
        }
    }

    fn apply_mode_change(&mut self, mode: Mode) {
        let replacement = self.plan().map(|plan| {
            Plan::automatic(
                plan.comparison().clone(),
                mode,
                plan.safety_policy().clone(),
            )
        });
        match replacement {
            Some(Ok(plan)) => {
                self.mode = mode;
                self.prepared = Some(PreparedComparison::Ready(Box::new(plan)));
                let prepared = &self.prepared;
                let list = &mut self.list;
                let plan = prepared
                    .as_ref()
                    .and_then(PreparedComparison::plan)
                    .expect("replacement plan remains available");
                list.refresh_actions(plan);
                self.notice = Some(format!(
                    "Mode changed to {mode:?}; proposed actions recomputed without rescanning."
                ));
            }
            Some(Err(error)) => {
                self.notice = Some(format!(
                    "Mode change failed without changing the plan: {error}"
                ));
            }
            None => {
                self.notice = Some(String::from("No plan is available for a mode change."));
            }
        }
    }

    fn request_recomparison(&mut self) -> AppCommand {
        if self.execution_status == ExecutionStatus::Running {
            self.notice = Some(String::from(
                "Recomparison is disabled during execution; cancel and wait for completion first.",
            ));
            return AppCommand::None;
        }
        if self.has_overrides() || self.execution_status.has_outcome() {
            self.dialog = Some(Dialog::Confirm(ConfirmDialog {
                action: ConfirmAction::Recompare,
                message: String::from(
                    "Start a fresh comparison and discard retained overrides and execution results? The current data remains unchanged until confirmation.",
                ),
            }));
            AppCommand::None
        } else {
            self.queue_recomparison()
        }
    }

    fn queue_recomparison(&mut self) -> AppCommand {
        self.rescan_pending = true;
        AppCommand::RequestRescan
    }

    fn request_quit(&mut self) -> AppCommand {
        let active = self.worker_status == WorkerStatus::Running
            || self.execution_status == ExecutionStatus::Running;
        if active || self.has_overrides() {
            let message = match (active, self.has_overrides()) {
                (true, true) => String::from(
                    "An operation is active and user overrides are present. Cancel active work and quit?",
                ),
                (true, false) => String::from(
                    "An operation is active. Request controlled cancellation, wait for cleanup and quit?",
                ),
                (false, true) => String::from("Quit and discard the pending user overrides?"),
                (false, false) => unreachable!(),
            };
            self.dialog = Some(Dialog::Confirm(ConfirmDialog {
                action: ConfirmAction::Quit,
                message,
            }));
            AppCommand::None
        } else {
            AppCommand::Quit
        }
    }

    fn open_sync_confirmation(&mut self) {
        if self.execution_status == ExecutionStatus::Running {
            self.notice = Some(String::from("Execution is already active."));
            return;
        }
        if self.execution_status.has_outcome() {
            self.notice = Some(String::from(
                "The completed plan is retained; compare again before another execution.",
            ));
            return;
        }
        if self.worker_status == WorkerStatus::Running {
            self.notice = Some(String::from("Wait for comparison before synchronizing."));
            return;
        }
        if self.structural_issues > 0 || self.plan().is_none() {
            self.notice = Some(String::from(
                "Structural scan or hash issues make synchronization unavailable.",
            ));
            return;
        }
        if self.view != View::Comparison {
            self.notice = Some(String::from(
                "Return to the comparison view before synchronizing.",
            ));
            return;
        }
        self.dialog = Some(Dialog::Synchronize(SyncDialog::default()));
    }

    fn confirm_execution(&mut self) -> AppCommand {
        let Some(plan) = self.plan().cloned() else {
            self.dialog = None;
            self.notice = Some(String::from("No plan is available for execution."));
            return AppCommand::None;
        };
        let approved = if self.safety.deletion_policy() == DeletionPolicy::Permanent {
            let confirmation = match &self.dialog {
                Some(Dialog::Synchronize(dialog)) => dialog.permanent_confirmation.clone(),
                _ => String::new(),
            };
            match PermanentDeletionApproval::new(&confirmation) {
                Ok(approval) => plan.approve_permanent(approval),
                Err(_) => {
                    if let Some(Dialog::Synchronize(dialog)) = &mut self.dialog {
                        dialog.error = Some(String::from(
                            "Type the exact uppercase token DELETE before pressing y.",
                        ));
                    }
                    return AppCommand::None;
                }
            }
        } else {
            plan.approve()
        };

        match approved {
            Ok(plan) => {
                self.dialog = None;
                self.execution_generation = self
                    .execution_generation
                    .checked_add(1)
                    .expect("execution generation exhausted");
                self.execution_status = ExecutionStatus::Running;
                self.execution_progress = None;
                self.execution_report = None;
                self.execution_error = None;
                self.execution_cancellation_requested = false;
                self.error_list = ExecutionErrorList::empty();
                self.notice = Some(String::from("Plan approved; execution started."));
                AppCommand::StartExecution {
                    generation: self.execution_generation,
                    plan: Box::new(plan),
                }
            }
            Err(error) => {
                if let Some(Dialog::Synchronize(dialog)) = &mut self.dialog {
                    dialog.error = Some(format!("Approval failed without execution: {error}"));
                }
                AppCommand::None
            }
        }
    }

    pub fn apply_execution_progress(&mut self, generation: u64, progress: ExecutionProgress) {
        if generation == self.execution_generation
            && self.execution_status == ExecutionStatus::Running
        {
            self.execution_progress = Some(progress);
        }
    }

    pub fn apply_execution_finished(
        &mut self,
        generation: u64,
        result: Result<ExecuteReport, String>,
    ) {
        if generation != self.execution_generation
            || self.execution_status != ExecutionStatus::Running
        {
            return;
        }
        self.execution_cancellation_requested = false;
        self.view = View::Comparison;
        match result {
            Ok(report) => {
                self.error_list = ExecutionErrorList::from_report(&report);
                self.notice = Some(if report.is_cancelled() {
                    String::from("Execution cancelled; partial results are retained for review.")
                } else {
                    String::from("Execution finished; the completed plan and results are retained.")
                });
                self.execution_report = Some(report);
                self.execution_status = ExecutionStatus::Finished;
            }
            Err(error) => {
                self.execution_error = Some(error);
                self.execution_status = ExecutionStatus::Failed;
                self.notice = Some(String::from(
                    "Execution validation failed; the plan is retained and no rescan was started.",
                ));
            }
        }
    }

    fn toggle_execution_errors(&mut self) {
        if self.view == View::ExecutionErrors {
            self.view = View::Comparison;
        } else if self.execution_report.is_some() && !self.error_list.is_empty() {
            self.view = View::ExecutionErrors;
        } else {
            self.notice = Some(String::from(
                "No execution action errors are available to review.",
            ));
        }
    }

    pub fn request_execution_cancellation(&mut self) {
        if self.execution_status == ExecutionStatus::Running {
            self.execution_cancellation_requested = true;
        }
    }

    pub fn comparison(&self) -> Option<&Comparison> {
        self.prepared.as_ref().map(PreparedComparison::comparison)
    }

    pub fn plan(&self) -> Option<&Plan> {
        self.prepared.as_ref().and_then(PreparedComparison::plan)
    }

    pub fn issues(&self) -> &[IssueDisplay] {
        &self.issues
    }

    pub fn structural_issue_count(&self) -> usize {
        self.structural_issues
    }

    pub fn input_mode(&self) -> InputMode {
        self.input_mode
    }

    pub fn dialog(&self) -> Option<&Dialog> {
        self.dialog.as_ref()
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn execution_status(&self) -> ExecutionStatus {
        self.execution_status
    }

    pub fn execution_progress(&self) -> Option<&ExecutionProgress> {
        self.execution_progress.as_ref()
    }

    pub fn execution_report(&self) -> Option<&ExecuteReport> {
        self.execution_report.as_ref()
    }

    pub fn execution_error(&self) -> Option<&str> {
        self.execution_error.as_deref()
    }

    pub fn execution_cancellation_requested(&self) -> bool {
        self.execution_cancellation_requested
    }

    pub fn execution_issue_count(&self) -> usize {
        self.error_list.len()
    }

    fn has_overrides(&self) -> bool {
        self.plan().is_some_and(|plan| plan.summary().overrides > 0)
    }

    pub fn render_execution_errors(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let prepared = &self.prepared;
        let report = &self.execution_report;
        let error_list = &mut self.error_list;
        if let (Some(plan), Some(report)) = (
            prepared.as_ref().and_then(PreparedComparison::plan),
            report.as_ref(),
        ) {
            error_list.render(frame, area, plan, report);
        }
    }

    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn rescan_pending(&self) -> bool {
        self.rescan_pending
    }

    pub fn cancel_pending_rescan(&mut self) {
        self.rescan_pending = false;
    }

    /// Starts a new logical generation after the previous worker has terminated.
    /// Previous comparison rows remain visible until the new result arrives.
    pub fn begin_rescan(&mut self) -> u64 {
        debug_assert!(self.worker_status.is_terminal());
        debug_assert!(self.execution_status != ExecutionStatus::Running);
        self.generation = self
            .generation
            .checked_add(1)
            .expect("comparison generation exhausted");
        self.worker_status = WorkerStatus::Running;
        self.progress = None;
        self.error = None;
        self.rescan_pending = false;
        self.execution_status = ExecutionStatus::Idle;
        self.execution_progress = None;
        self.execution_report = None;
        self.execution_error = None;
        self.execution_cancellation_requested = false;
        self.error_list = ExecutionErrorList::empty();
        self.view = if self.prepared.is_some() {
            View::Comparison
        } else {
            View::Progress
        };
        self.generation
    }
}

fn action_error_message(error: &PlanError) -> &'static str {
    match error {
        PlanError::NonemptyDirectory { .. } => {
            "Nonempty directory actions are derived from their descendants."
        }
        PlanError::StructuralAncestor { .. } | PlanError::StructuralIssues => {
            "Structural conflicts protect this row from overrides."
        }
        PlanError::InvalidAction { .. } => {
            "That action is not legal for this row; the row was not changed."
        }
        _ => "Action unavailable; the selected row was not changed.",
    }
}

fn issue_displays(prepared: &PreparedComparison) -> Vec<IssueDisplay> {
    let comparison = prepared.comparison();
    let mut issues = comparison
        .issues
        .iter()
        .map(|issue| {
            let side = match issue.side {
                litefilesync_core::ScanSide::Left => "L",
                litefilesync_core::ScanSide::Right => "R",
            };
            let severity = if issue.is_structural() {
                "ERROR"
            } else {
                "WARN"
            };
            IssueDisplay {
                line: format!(
                    "[{side} {severity} {:?}] {}: {}",
                    issue.issue.kind,
                    issue.path().as_path().to_string_lossy(),
                    issue.issue.message
                ),
                structural: issue.is_structural(),
            }
        })
        .collect::<Vec<_>>();
    issues.sort_by_key(|issue| !issue.structural);
    issues
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;
    use litefilesync_core::{
        Action, CompareOptions, Comparison, ConflictReason, Diff, Entry, EntryKind, RelativePath,
        SafetyPolicy, ScanProgress, ScanSide,
    };

    use super::*;
    use crate::tui::worker::WorkerPhase;

    fn entry(path: &str) -> Entry {
        Entry {
            path: RelativePath::new(path).unwrap(),
            kind: EntryKind::File,
            size: 1,
            mtime: None,
            symlink_target: None,
            content_hash: None,
            permissions: Default::default(),
        }
    }

    fn ready_message(generation: u64, paths: &[&str]) -> WorkerMessage {
        let differences = paths
            .iter()
            .map(|path| Diff::LeftOnly { left: entry(path) })
            .collect();
        ready_message_with_differences(generation, differences, Mode::Update)
    }

    fn ready_message_with_differences(
        generation: u64,
        differences: Vec<Diff>,
        mode: Mode,
    ) -> WorkerMessage {
        let comparison = Comparison {
            left_root: PathBuf::from("left"),
            right_root: PathBuf::from("right"),
            options: CompareOptions::default(),
            differences,
            issues: Vec::new(),
        };
        let plan = Plan::automatic(comparison, mode, SafetyPolicy::default()).unwrap();
        WorkerMessage::Finished {
            generation,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        }
    }

    fn app() -> App {
        App::new(
            PathBuf::from("left"),
            PathBuf::from("right"),
            CompareOptions::default(),
            Mode::Update,
            1,
        )
    }

    fn ready_app(paths: &[&str]) -> App {
        let mut app = app();
        app.apply(ready_message(1, paths));
        app
    }

    fn ready_app_with_differences(differences: Vec<Diff>, mode: Mode) -> App {
        let mut app = app();
        app.apply(ready_message_with_differences(1, differences, mode));
        app
    }

    fn key(app: &mut App, code: KeyCode) -> AppCommand {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn selected_action(app: &App) -> Action {
        let id = app.list.selected_plan_item().unwrap();
        app.plan().unwrap().item(id).unwrap().action()
    }

    #[test]
    fn stale_progress_cannot_replace_the_current_worker_state() {
        let mut app = App::new(
            PathBuf::from("left"),
            PathBuf::from("right"),
            CompareOptions::default(),
            Mode::Update,
            2,
        );
        app.apply(WorkerMessage::Progress {
            generation: 1,
            progress: WorkerProgress {
                phase: WorkerPhase::Scanning(ScanSide::Left),
                scan: Some(ScanProgress::default()),
            },
        });
        assert!(app.progress.is_none());
        assert_eq!(app.worker_status, WorkerStatus::Running);
    }

    #[test]
    fn navigation_supports_pages_and_list_boundaries() {
        let mut app = ready_app(&["a", "b", "c", "d", "e"]);
        app.list.viewport_height = 2;

        assert_eq!(app.list.selected_position(), Some(0));
        key(&mut app, KeyCode::PageDown);
        assert_eq!(app.list.selected_position(), Some(2));
        key(&mut app, KeyCode::End);
        assert_eq!(app.list.selected_position(), Some(4));
        key(&mut app, KeyCode::Char('j'));
        assert_eq!(app.list.selected_position(), Some(4));
        key(&mut app, KeyCode::PageUp);
        assert_eq!(app.list.selected_position(), Some(2));
        key(&mut app, KeyCode::Home);
        key(&mut app, KeyCode::Char('k'));
        assert_eq!(app.list.selected_position(), Some(0));
    }

    #[test]
    fn filtering_is_case_insensitive_and_never_changes_plan_actions() {
        let mut app = ready_app(&["Alpha.txt", "beta.TXT", "gamma"]);
        let before = app
            .plan()
            .unwrap()
            .items()
            .iter()
            .map(|item| (item.id(), item.action()))
            .collect::<Vec<_>>();
        let summary = *app.plan().unwrap().summary();

        key(&mut app, KeyCode::Char('/'));
        for character in "ALPHA".chars() {
            key(&mut app, KeyCode::Char(character));
        }

        assert_eq!(app.list.visible_len(), 1);
        assert_eq!(
            app.list.selected_row().unwrap().difference().label(),
            "left only"
        );
        let after = app
            .plan()
            .unwrap()
            .items()
            .iter()
            .map(|item| (item.id(), item.action()))
            .collect::<Vec<_>>();
        assert_eq!(after, before);
        assert_eq!(*app.plan().unwrap().summary(), summary);

        key(&mut app, KeyCode::Esc);
        assert_eq!(app.input_mode(), InputMode::Normal);
        assert_eq!(app.list.visible_len(), 3);
        assert!(app.list.selected_position().is_some());
    }

    #[test]
    fn view_toggles_preserve_a_valid_selection() {
        let mut app = app();
        let mut prepared = match ready_message(1, &["visible"]) {
            WorkerMessage::Finished { prepared, .. } => prepared,
            _ => unreachable!(),
        };
        let PreparedComparison::Ready(plan) = &mut prepared else {
            unreachable!();
        };
        let mut comparison = plan.comparison().clone();
        comparison.differences.push(Diff::Equal {
            left: entry("equal"),
            right: entry("equal"),
        });
        let replacement = PreparedComparison::Ready(Box::new(
            Plan::automatic(comparison, Mode::Update, SafetyPolicy::default()).unwrap(),
        ));
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: replacement,
        });

        assert_eq!(app.list.visible_len(), 1);
        key(&mut app, KeyCode::Char('a'));
        assert_eq!(app.list.visible_len(), 2);
        key(&mut app, KeyCode::End);
        assert_eq!(app.list.selected_position(), Some(1));
        key(&mut app, KeyCode::Char('a'));
        assert_eq!(app.list.visible_len(), 1);
        assert_eq!(app.list.selected_position(), Some(0));
    }

    #[test]
    fn stale_terminal_messages_cannot_replace_a_newer_comparison() {
        let mut app = ready_app(&["current"]);
        app.rescan_pending = true;
        app.worker_status = WorkerStatus::Cancelled;
        assert_eq!(app.begin_rescan(), 2);

        app.apply(ready_message(1, &["stale"]));
        assert_eq!(app.worker_status, WorkerStatus::Running);
        assert_eq!(
            app.comparison().unwrap().differences[0].path().as_os_str(),
            "current"
        );

        app.apply(ready_message(2, &["new"]));
        assert_eq!(app.worker_status, WorkerStatus::Ready);
        assert_eq!(
            app.comparison().unwrap().differences[0].path().as_os_str(),
            "new"
        );
    }

    #[test]
    fn repeated_rescan_requests_only_queue_one_new_generation() {
        let mut app = app();
        assert_eq!(key(&mut app, KeyCode::Char('c')), AppCommand::RequestRescan);
        assert_eq!(key(&mut app, KeyCode::Char('c')), AppCommand::RequestRescan);
        assert!(app.rescan_pending());
        assert_eq!(app.generation(), 1);

        app.apply(WorkerMessage::Cancelled { generation: 1 });
        assert_eq!(app.begin_rescan(), 2);
        assert!(!app.rescan_pending());
        assert_eq!(app.generation(), 2);
    }

    #[test]
    fn previous_rows_remain_navigable_while_a_rescan_runs() {
        let mut app = ready_app(&["a", "b", "c"]);
        app.rescan_pending = true;
        app.worker_status = WorkerStatus::Cancelled;
        app.begin_rescan();

        key(&mut app, KeyCode::End);
        assert_eq!(app.worker_status, WorkerStatus::Running);
        assert_eq!(app.view, View::Comparison);
        assert_eq!(app.list.selected_position(), Some(2));
    }

    #[test]
    fn row_editing_uses_core_validation_and_updates_summary_immediately() {
        let mut app = ready_app(&["a"]);
        let initial = *app.plan().unwrap().summary();

        key(&mut app, KeyCode::Char('h'));
        assert_eq!(selected_action(&app), Action::CopyToRight);
        assert_eq!(*app.plan().unwrap().summary(), initial);
        assert!(app.notice().unwrap().contains("not legal"));

        key(&mut app, KeyCode::Char('d'));
        assert_eq!(selected_action(&app), Action::DeleteLeft);
        assert_eq!(app.plan().unwrap().summary().delete_left.count, 1);
        assert_eq!(app.plan().unwrap().summary().copy_to_right.count, 0);
        assert_eq!(app.plan().unwrap().summary().overrides, 1);

        key(&mut app, KeyCode::Char(' '));
        assert_eq!(selected_action(&app), Action::Skip);
        key(&mut app, KeyCode::Char('r'));
        assert_eq!(selected_action(&app), Action::CopyToRight);
        assert_eq!(*app.plan().unwrap().summary(), initial);
    }

    #[test]
    fn conflicts_and_equal_rows_can_be_forced_in_either_direction() {
        for difference in [
            Diff::Conflict {
                left: entry("same"),
                right: entry("same"),
                reason: ConflictReason::ContentWithinTolerance,
            },
            Diff::Equal {
                left: entry("same"),
                right: entry("same"),
            },
        ] {
            let mut app = ready_app_with_differences(vec![difference], Mode::Update);
            app.list.toggle_show_all();
            key(&mut app, KeyCode::Char('h'));
            assert_eq!(selected_action(&app), Action::CopyToLeft);
            key(&mut app, KeyCode::Char('l'));
            assert_eq!(selected_action(&app), Action::CopyToRight);
            key(&mut app, KeyCode::Char('d'));
            assert_eq!(selected_action(&app), Action::CopyToRight);
        }
    }

    #[test]
    fn structural_conflicts_and_nonempty_directories_remain_unchanged() {
        let structural = Diff::StructuralConflict {
            left: vec![entry("Case")],
            right: vec![entry("case")],
            reason: litefilesync_core::StructuralConflictReason::CaseCollision,
        };
        let mut app = ready_app_with_differences(vec![structural], Mode::Update);
        for code in [KeyCode::Char('h'), KeyCode::Char('l'), KeyCode::Char('d')] {
            key(&mut app, code);
            assert_eq!(selected_action(&app), Action::Skip);
        }

        let directory = Entry {
            kind: EntryKind::Directory,
            ..entry("dir")
        };
        let mut app = ready_app_with_differences(
            vec![
                Diff::LeftOnly { left: directory },
                Diff::LeftOnly {
                    left: entry("dir/file"),
                },
            ],
            Mode::Update,
        );
        assert_eq!(selected_action(&app), Action::CopyToRight);
        key(&mut app, KeyCode::Char('d'));
        assert_eq!(selected_action(&app), Action::CopyToRight);
        assert!(app.notice().unwrap().contains("derived"));
    }

    #[test]
    fn cancelled_mode_change_preserves_actions_and_summaries() {
        let mut app = ready_app(&["a"]);
        key(&mut app, KeyCode::Char('d'));
        let before = app.plan().unwrap().clone();
        key(&mut app, KeyCode::Char('m'));
        assert!(matches!(app.dialog(), Some(Dialog::Confirm(_))));

        key(&mut app, KeyCode::Char('n'));
        assert_eq!(app.plan(), Some(&before));
        assert_eq!(app.mode, Mode::Update);
        assert!(!app.rescan_pending());

        key(&mut app, KeyCode::Char('m'));
        key(&mut app, KeyCode::Char('y'));
        assert_eq!(app.mode, Mode::Mirror);
        assert_eq!(app.plan().unwrap().summary().overrides, 0);
        assert_eq!(selected_action(&app), Action::CopyToRight);
        assert!(!app.rescan_pending());
    }

    #[test]
    fn recomparison_and_quit_require_confirmation_for_overrides() {
        let mut app = ready_app(&["a"]);
        key(&mut app, KeyCode::Char('d'));

        assert_eq!(key(&mut app, KeyCode::Char('c')), AppCommand::None);
        key(&mut app, KeyCode::Esc);
        assert!(!app.rescan_pending());
        assert_eq!(selected_action(&app), Action::DeleteLeft);

        assert_eq!(key(&mut app, KeyCode::Char('c')), AppCommand::None);
        assert_eq!(key(&mut app, KeyCode::Char('y')), AppCommand::RequestRescan);
        assert!(app.rescan_pending());

        let mut app = ready_app(&["a"]);
        key(&mut app, KeyCode::Char('d'));
        assert_eq!(key(&mut app, KeyCode::Char('q')), AppCommand::None);
        assert_eq!(key(&mut app, KeyCode::Char('n')), AppCommand::None);
        assert_eq!(key(&mut app, KeyCode::Char('q')), AppCommand::None);
        assert_eq!(key(&mut app, KeyCode::Char('y')), AppCommand::Quit);
    }

    #[test]
    fn sync_confirmation_defaults_to_no_and_only_y_returns_an_approved_plan() {
        let mut app = ready_app(&["a"]);
        let before = app.plan().unwrap().clone();
        key(&mut app, KeyCode::Char('s'));
        assert!(matches!(app.dialog(), Some(Dialog::Synchronize(_))));

        assert_eq!(key(&mut app, KeyCode::Enter), AppCommand::None);
        assert_eq!(app.plan(), Some(&before));
        key(&mut app, KeyCode::Char('s'));
        assert_eq!(key(&mut app, KeyCode::Char('x')), AppCommand::None);
        assert!(matches!(app.dialog(), Some(Dialog::Synchronize(_))));

        let command = key(&mut app, KeyCode::Char('y'));
        let AppCommand::StartExecution { generation, plan } = command else {
            panic!("completed confirmation must return an approved plan");
        };
        assert_eq!(generation, 1);
        assert_eq!(plan.mode(), Mode::Update);
        assert_eq!(app.execution_status(), ExecutionStatus::Running);
    }

    #[test]
    fn permanent_execution_requires_the_exact_typed_token() {
        let mut app = App::with_safety(
            PathBuf::from("left"),
            PathBuf::from("right"),
            CompareOptions::default(),
            Mode::Mirror,
            SafetyPolicy::new(DeletionPolicy::Permanent, Default::default()),
            1,
        );
        app.apply(ready_message(1, &["a"]));
        let permanent_plan = Plan::automatic(
            app.comparison().unwrap().clone(),
            Mode::Mirror,
            app.safety.clone(),
        )
        .unwrap();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(permanent_plan)),
        });
        key(&mut app, KeyCode::Char('s'));
        assert_eq!(key(&mut app, KeyCode::Char('y')), AppCommand::None);
        assert_eq!(app.execution_status(), ExecutionStatus::Idle);

        for character in "DELETE".chars() {
            key(&mut app, KeyCode::Char(character));
        }
        let command = key(&mut app, KeyCode::Char('y'));
        assert!(matches!(command, AppCommand::StartExecution { .. }));
    }

    #[test]
    fn active_execution_disables_editing_mode_changes_and_rescanning() {
        let mut app = ready_app(&["a"]);
        key(&mut app, KeyCode::Char('s'));
        let AppCommand::StartExecution { generation, .. } = key(&mut app, KeyCode::Char('y'))
        else {
            panic!("confirmation should start execution");
        };
        let before = app.plan().unwrap().clone();

        for code in [
            KeyCode::Char('h'),
            KeyCode::Char('l'),
            KeyCode::Char('d'),
            KeyCode::Char(' '),
            KeyCode::Char('r'),
            KeyCode::Char('m'),
            KeyCode::Char('c'),
            KeyCode::Char('s'),
        ] {
            assert_eq!(key(&mut app, code), AppCommand::None);
        }
        assert_eq!(app.plan(), Some(&before));
        assert!(!app.rescan_pending());
        app.apply_execution_finished(generation + 1, Ok(empty_report()));
        assert_eq!(app.execution_status(), ExecutionStatus::Running);
    }

    fn empty_report() -> ExecuteReport {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let comparison = Comparison {
            left_root: std::fs::canonicalize(left).unwrap(),
            right_root: std::fs::canonicalize(right).unwrap(),
            options: CompareOptions::default(),
            differences: Vec::new(),
            issues: Vec::new(),
        };
        let plan = Plan::automatic(comparison, Mode::Update, SafetyPolicy::default())
            .unwrap()
            .approve()
            .unwrap();
        litefilesync_core::execute(&plan).unwrap()
    }

    #[test]
    fn mode_toggles_recompute_the_automatic_matrix_without_rescanning() {
        let mut app = ready_app_with_differences(
            vec![Diff::RightOnly {
                right: entry("right-only"),
            }],
            Mode::Update,
        );
        assert_eq!(selected_action(&app), Action::Skip);
        let generation = app.generation();

        key(&mut app, KeyCode::Char('m'));
        assert_eq!(app.mode, Mode::Mirror);
        assert_eq!(selected_action(&app), Action::DeleteRight);
        key(&mut app, KeyCode::Char('m'));
        assert_eq!(app.mode, Mode::Update);
        assert_eq!(selected_action(&app), Action::Skip);
        assert_eq!(app.generation(), generation);
        assert!(!app.rescan_pending());
    }

    #[test]
    fn completed_results_and_error_review_are_retained_until_confirmed_recomparison() {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let comparison = Comparison {
            left_root: std::fs::canonicalize(&left).unwrap(),
            right_root: std::fs::canonicalize(&right).unwrap(),
            options: CompareOptions::default(),
            differences: vec![Diff::LeftOnly {
                left: entry("missing-source"),
            }],
            issues: Vec::new(),
        };
        let plan = Plan::automatic(comparison, Mode::Update, SafetyPolicy::default()).unwrap();
        let mut app = app();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        });
        key(&mut app, KeyCode::Char('s'));
        let AppCommand::StartExecution { generation, plan } = key(&mut app, KeyCode::Char('y'))
        else {
            panic!("confirmation should approve execution");
        };
        let report = litefilesync_core::execute(&plan).unwrap();
        assert_eq!(report.skipped, 1);
        assert!(report.results()[0].error.is_some());

        app.apply_execution_finished(generation, Ok(report));
        assert_eq!(app.execution_status(), ExecutionStatus::Finished);
        assert_eq!(app.execution_report().unwrap().skipped, 1);
        assert_eq!(app.execution_issue_count(), 1);
        assert!(!app.rescan_pending());
        assert_eq!(app.generation(), 1);
        assert_eq!(app.worker_status, WorkerStatus::Ready);

        key(&mut app, KeyCode::Char('e'));
        assert_eq!(app.view, View::ExecutionErrors);
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.view, View::Comparison);
        assert_eq!(key(&mut app, KeyCode::Char('c')), AppCommand::None);
        key(&mut app, KeyCode::Char('n'));
        assert_eq!(app.execution_report().unwrap().skipped, 1);
        assert!(!app.rescan_pending());

        assert_eq!(key(&mut app, KeyCode::Char('c')), AppCommand::None);
        assert_eq!(key(&mut app, KeyCode::Char('y')), AppCommand::RequestRescan);
        app.begin_rescan();
        assert!(app.execution_report().is_none());
        assert_eq!(app.execution_status(), ExecutionStatus::Idle);
    }

    #[test]
    fn active_worker_quit_requires_confirmation() {
        let mut app = app();
        assert_eq!(key(&mut app, KeyCode::Char('q')), AppCommand::None);
        assert!(matches!(app.dialog(), Some(Dialog::Confirm(_))));
        assert_eq!(key(&mut app, KeyCode::Esc), AppCommand::None);
        assert_eq!(app.execution_status(), ExecutionStatus::Idle);
        assert_eq!(key(&mut app, KeyCode::Char('q')), AppCommand::None);
        assert_eq!(key(&mut app, KeyCode::Char('y')), AppCommand::Quit);
    }

    #[test]
    fn help_and_filter_have_explicit_input_scope() {
        let mut app = ready_app(&["a"]);
        key(&mut app, KeyCode::Char('?'));
        assert_eq!(app.input_mode(), InputMode::Help);
        key(&mut app, KeyCode::Char('c'));
        assert!(!app.rescan_pending());
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.input_mode(), InputMode::Normal);

        key(&mut app, KeyCode::Char('/'));
        assert_eq!(key(&mut app, KeyCode::Char('q')), AppCommand::None);
        assert_eq!(app.list.filter(), "q");
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.input_mode(), InputMode::Normal);
        assert_eq!(key(&mut app, KeyCode::Char('q')), AppCommand::Quit);
    }

    fn all_row_types() -> Vec<(Diff, [Option<Action>; 4])> {
        // Expected action after pressing h, l, d and Space from a fresh plan in
        // update mode; `None` means the key is illegal and leaves the action alone.
        let pair = |path| (entry(path), entry(path));
        let (left, right) = pair("p");
        vec![
            (
                Diff::LeftOnly { left: entry("p") },
                [
                    None,
                    Some(Action::CopyToRight),
                    Some(Action::DeleteLeft),
                    Some(Action::Skip),
                ],
            ),
            (
                Diff::RightOnly { right: entry("p") },
                [
                    Some(Action::CopyToLeft),
                    None,
                    Some(Action::DeleteRight),
                    Some(Action::Skip),
                ],
            ),
            (
                Diff::NewerLeft {
                    left: left.clone(),
                    right: right.clone(),
                },
                [
                    Some(Action::CopyToLeft),
                    Some(Action::CopyToRight),
                    None,
                    Some(Action::Skip),
                ],
            ),
            (
                Diff::NewerRight { left, right },
                [
                    Some(Action::CopyToLeft),
                    Some(Action::CopyToRight),
                    None,
                    Some(Action::Skip),
                ],
            ),
        ]
    }

    #[test]
    fn every_row_type_accepts_only_its_legal_actions() {
        for (difference, expected) in all_row_types() {
            for (code, expected) in [
                KeyCode::Char('h'),
                KeyCode::Char('l'),
                KeyCode::Char('d'),
                KeyCode::Char(' '),
            ]
            .into_iter()
            .zip(expected)
            {
                let mut app = ready_app_with_differences(vec![difference.clone()], Mode::Update);
                let initial = selected_action(&app);
                key(&mut app, code);
                assert_eq!(
                    selected_action(&app),
                    expected.unwrap_or(initial),
                    "{difference:?} with {code:?}"
                );
            }
        }
    }

    #[test]
    fn unconfirmed_synchronization_input_never_reaches_the_executor() {
        let mut app = ready_app(&["a"]);
        for opening in [
            KeyCode::Esc,
            KeyCode::Enter,
            KeyCode::Char('n'),
            KeyCode::Char('x'),
        ] {
            key(&mut app, KeyCode::Char('s'));
            assert_eq!(key(&mut app, opening), AppCommand::None);
            assert_eq!(app.execution_status(), ExecutionStatus::Idle);
        }
        for code in [KeyCode::Char('q'), KeyCode::Char('c'), KeyCode::Tab] {
            key(&mut app, KeyCode::Char('s'));
            let command = key(&mut app, code);
            assert!(!matches!(command, AppCommand::StartExecution { .. }));
        }
        assert_eq!(app.execution_status(), ExecutionStatus::Idle);
    }

    #[test]
    fn permanent_dialog_rejects_wrong_tokens_and_cancels_without_execution() {
        let safety = SafetyPolicy::new(DeletionPolicy::Permanent, Default::default());
        for token in ["", "delete", "DELET", "DELETED", " DELETE"] {
            let mut app = App::with_safety(
                PathBuf::from("left"),
                PathBuf::from("right"),
                CompareOptions::default(),
                Mode::Mirror,
                safety.clone(),
                1,
            );
            let comparison = Comparison {
                left_root: PathBuf::from("left"),
                right_root: PathBuf::from("right"),
                options: CompareOptions::default(),
                differences: vec![Diff::RightOnly { right: entry("a") }],
                issues: Vec::new(),
            };
            let plan = Plan::automatic(comparison, Mode::Mirror, safety.clone()).unwrap();
            app.apply(WorkerMessage::Finished {
                generation: 1,
                prepared: PreparedComparison::Ready(Box::new(plan)),
            });
            key(&mut app, KeyCode::Char('s'));
            for character in token.chars() {
                key(&mut app, KeyCode::Char(character));
            }
            assert_eq!(
                key(&mut app, KeyCode::Char('y')),
                AppCommand::None,
                "{token:?}"
            );
            assert_eq!(app.execution_status(), ExecutionStatus::Idle);
            assert!(
                matches!(app.dialog(), Some(Dialog::Synchronize(dialog)) if dialog.error.is_some())
            );
            assert_eq!(key(&mut app, KeyCode::Esc), AppCommand::None);
            assert!(app.dialog().is_none());
        }
    }

    #[test]
    fn fake_execution_worker_messages_respect_generation_and_terminal_state() {
        let mut app = ready_app(&["a"]);
        key(&mut app, KeyCode::Char('s'));
        let AppCommand::StartExecution { generation, .. } = key(&mut app, KeyCode::Char('y'))
        else {
            panic!("confirmation should start execution");
        };
        let progress = |processed| ExecutionProgress {
            phase: litefilesync_core::ExecutionPhase::Copying,
            current_path: None,
            total_actions: 5,
            processed_actions: processed,
            completed_actions: processed,
            copied_bytes: 0,
        };

        app.apply_execution_progress(generation, progress(2));
        app.apply_execution_progress(generation + 1, progress(4));
        assert_eq!(app.execution_progress().unwrap().processed_actions, 2);

        // Cancellation is cooperative: the flag is set, the run stays active.
        app.request_execution_cancellation();
        assert!(app.execution_cancellation_requested());
        assert_eq!(app.execution_status(), ExecutionStatus::Running);

        app.apply_execution_finished(generation + 1, Ok(empty_report()));
        assert_eq!(app.execution_status(), ExecutionStatus::Running);
        app.apply_execution_finished(generation, Ok(empty_report()));
        assert_eq!(app.execution_status(), ExecutionStatus::Finished);
        assert!(!app.execution_cancellation_requested());

        // Late messages cannot rewrite a finished run.
        app.apply_execution_progress(generation, progress(5));
        assert_eq!(app.execution_progress().unwrap().processed_actions, 2);
        app.apply_execution_finished(generation, Err(String::from("late")));
        assert_eq!(app.execution_status(), ExecutionStatus::Finished);
        assert!(app.execution_error().is_none());
    }

    #[test]
    fn failed_execution_validation_is_retained_and_quit_during_execution_confirms() {
        let mut app = ready_app(&["a"]);
        key(&mut app, KeyCode::Char('s'));
        let AppCommand::StartExecution { generation, .. } = key(&mut app, KeyCode::Char('y'))
        else {
            panic!("confirmation should start execution");
        };
        assert_eq!(key(&mut app, KeyCode::Char('q')), AppCommand::None);
        assert!(matches!(app.dialog(), Some(Dialog::Confirm(_))));
        assert_eq!(key(&mut app, KeyCode::Char('n')), AppCommand::None);
        assert!(!app.execution_cancellation_requested());

        app.apply_execution_finished(generation, Err(String::from("validation failed")));
        assert_eq!(app.execution_status(), ExecutionStatus::Failed);
        assert_eq!(app.execution_error(), Some("validation failed"));
        assert!(app.plan().is_some());
        assert!(!app.rescan_pending());
    }
}
