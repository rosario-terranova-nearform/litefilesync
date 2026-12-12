use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent};
use litefilesync_core::{CompareOptions, Comparison, Mode, Plan};

use super::list::{ComparisonList, Navigation};
use super::worker::{PreparedComparison, WorkerMessage, WorkerProgress};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum View {
    Progress,
    Comparison,
    Error,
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
pub enum InputMode {
    Normal,
    Filter,
    Help,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppCommand {
    None,
    Quit,
    RequestRescan,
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
}

impl App {
    pub fn new(
        left: PathBuf,
        right: PathBuf,
        options: CompareOptions,
        mode: Mode,
        generation: u64,
    ) -> Self {
        Self {
            left,
            right,
            options,
            mode,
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
        }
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
        match self.input_mode {
            InputMode::Filter => return self.handle_filter_key(key),
            InputMode::Help => {
                return match key.code {
                    KeyCode::Char('q') | KeyCode::Char('Q') => AppCommand::Quit,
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
            KeyCode::Up | KeyCode::Char('k') => self.list.navigate(Navigation::Up),
            KeyCode::Down | KeyCode::Char('j') => self.list.navigate(Navigation::Down),
            KeyCode::PageUp => self.list.navigate(Navigation::PageUp),
            KeyCode::PageDown => self.list.navigate(Navigation::PageDown),
            KeyCode::Home => self.list.navigate(Navigation::Home),
            KeyCode::End => self.list.navigate(Navigation::End),
            KeyCode::Char('a') | KeyCode::Char('A') => self.list.toggle_show_all(),
            KeyCode::Char('/') => self.input_mode = InputMode::Filter,
            KeyCode::Esc => self.list.clear_filter(),
            KeyCode::Char('?') => self.input_mode = InputMode::Help,
            KeyCode::Char('c') | KeyCode::Char('C') => {
                self.rescan_pending = true;
                return AppCommand::RequestRescan;
            }
            KeyCode::Char('q') | KeyCode::Char('Q') => return AppCommand::Quit,
            _ => {}
        }
        AppCommand::None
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
    /// Previous results remain visible and navigable until the new result arrives.
    pub fn begin_rescan(&mut self) -> u64 {
        debug_assert!(self.worker_status.is_terminal());
        self.generation = self
            .generation
            .checked_add(1)
            .expect("comparison generation exhausted");
        self.worker_status = WorkerStatus::Running;
        self.progress = None;
        self.error = None;
        self.rescan_pending = false;
        self.view = if self.prepared.is_some() {
            View::Comparison
        } else {
            View::Progress
        };
        self.generation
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
        Action, CompareOptions, Comparison, Diff, Entry, EntryKind, RelativePath, SafetyPolicy,
        ScanProgress, ScanSide,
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
        let comparison = Comparison {
            left_root: PathBuf::from("left"),
            right_root: PathBuf::from("right"),
            options: CompareOptions::default(),
            differences,
            issues: Vec::new(),
        };
        let plan = Plan::automatic(comparison, Mode::Update, SafetyPolicy::default()).unwrap();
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

    fn key(app: &mut App, code: KeyCode) -> AppCommand {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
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
    fn future_editing_and_execution_keys_are_inert() {
        let mut app = ready_app(&["a", "b"]);
        let before = app
            .plan()
            .unwrap()
            .items()
            .iter()
            .map(|item| item.action())
            .collect::<Vec<_>>();
        for code in [
            KeyCode::Char('h'),
            KeyCode::Char('l'),
            KeyCode::Char('d'),
            KeyCode::Char(' '),
            KeyCode::Char('r'),
            KeyCode::Char('m'),
            KeyCode::Char('s'),
            KeyCode::Char('e'),
            KeyCode::Enter,
        ] {
            assert_eq!(key(&mut app, code), AppCommand::None);
        }
        let after = app
            .plan()
            .unwrap()
            .items()
            .iter()
            .map(|item| item.action())
            .collect::<Vec<_>>();
        assert_eq!(after, before);
        assert!(before.iter().all(|action| *action == Action::CopyToRight));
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
}
