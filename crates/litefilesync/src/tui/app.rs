use std::path::PathBuf;

use litefilesync_core::{CompareOptions, Mode};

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

pub struct App {
    pub left: PathBuf,
    pub right: PathBuf,
    pub options: CompareOptions,
    pub mode: Mode,
    pub view: View,
    pub worker_status: WorkerStatus,
    pub progress: Option<WorkerProgress>,
    pub prepared: Option<PreparedComparison>,
    pub error: Option<String>,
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
            prepared: None,
            error: None,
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
                self.prepared = Some(prepared);
                self.view = View::Comparison;
            }
            WorkerMessage::Cancelled { generation } if generation == self.generation => {
                self.worker_status = WorkerStatus::Cancelled;
                self.view = View::Progress;
            }
            WorkerMessage::Failed { generation, error } if generation == self.generation => {
                self.worker_status = WorkerStatus::Failed;
                self.error = Some(error);
                self.view = View::Error;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use litefilesync_core::{ScanProgress, ScanSide};

    use super::*;
    use crate::tui::worker::WorkerPhase;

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
}
