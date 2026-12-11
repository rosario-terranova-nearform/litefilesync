use std::cmp::Reverse;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::{Action, ApprovedPlan, EntryKind, PlanItemId, RelativePath, ScanSide};

use super::{
    ActionError, ActionErrorKind, ActionExecutor, ActionResult, ActionStatus, ExecuteError,
    ExecutionCancellation,
};

const WORKER_PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// The ordered execution phase currently being performed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ExecutionPhase {
    Validating,
    CreatingDirectories,
    Copying,
    DeletingFiles,
    DeletingDirectories,
    Finished,
}

/// A snapshot of sequential execution progress.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionProgress {
    pub phase: ExecutionPhase,
    pub current_path: Option<RelativePath>,
    /// The number of non-skip actions in the approved plan.
    pub total_actions: u64,
    /// The number of non-skip actions with a final outcome.
    pub processed_actions: u64,
    /// The number of actions that completed successfully.
    pub completed_actions: u64,
    /// Bytes streamed into temporary files, including work later skipped or cancelled.
    pub copied_bytes: u64,
}

/// The complete, plan-ordered result of one execution run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecuteReport {
    results: Vec<ActionResult>,
    pub completed: u64,
    pub skipped: u64,
    pub cancelled: u64,
    pub failed: u64,
    pub copied_bytes: u64,
}

impl ExecuteReport {
    fn new(results: Vec<ActionResult>, copied_bytes: u64) -> Self {
        let mut report = Self {
            results,
            completed: 0,
            skipped: 0,
            cancelled: 0,
            failed: 0,
            copied_bytes,
        };
        for result in &report.results {
            let counter = match result.status {
                ActionStatus::Completed => &mut report.completed,
                ActionStatus::Skipped => &mut report.skipped,
                ActionStatus::Cancelled => &mut report.cancelled,
                ActionStatus::Failed => &mut report.failed,
            };
            *counter += 1;
        }
        report
    }

    /// Results use plan-item order, not filesystem execution order.
    pub fn results(&self) -> &[ActionResult] {
        &self.results
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled > 0
    }

    /// Returns whether a requested action did not complete successfully.
    /// Intentional `Skip` rows are not execution failures.
    pub fn has_incomplete_actions(&self) -> bool {
        self.results
            .iter()
            .any(|result| result.action != Action::Skip && result.status != ActionStatus::Completed)
    }

    pub fn has_severe_errors(&self) -> bool {
        self.results
            .iter()
            .filter_map(|result| result.error.as_ref())
            .any(|error| error.severe)
    }
}

/// Events emitted by an [`ExecutionWorker`].
#[derive(Debug)]
pub enum ExecutionEvent {
    Progress(ExecutionProgress),
    Finished(Result<ExecuteReport, ExecuteError>),
}

/// A sequential execution thread with cooperative cancellation and channel progress.
pub struct ExecutionWorker {
    cancellation: ExecutionCancellation,
    receiver: Receiver<ExecutionEvent>,
    join: Option<JoinHandle<()>>,
}

impl ExecutionWorker {
    pub fn spawn(plan: ApprovedPlan) -> Self {
        let cancellation = ExecutionCancellation::new();
        let worker_cancellation = cancellation.clone();
        let (sender, receiver) = mpsc::channel();
        let join = thread::spawn(move || {
            let progress_sender = sender.clone();
            let mut coalesced = CoalescedProgress::new(progress_sender);
            let result = execute_with_progress(&plan, worker_cancellation, |progress| {
                coalesced.send(progress);
            });
            coalesced.finish();
            let _ = sender.send(ExecutionEvent::Finished(result));
        });
        Self {
            cancellation,
            receiver,
            join: Some(join),
        }
    }

    pub fn cancellation(&self) -> ExecutionCancellation {
        self.cancellation.clone()
    }

    pub fn receiver(&self) -> &Receiver<ExecutionEvent> {
        &self.receiver
    }

    /// Waits for the worker after its final event has been sent.
    pub fn join(mut self) -> thread::Result<()> {
        self.join.take().map_or(Ok(()), JoinHandle::join)
    }
}

impl Drop for ExecutionWorker {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

/// Executes an approved plan sequentially without external cancellation.
pub fn execute(plan: &ApprovedPlan) -> Result<ExecuteReport, ExecuteError> {
    execute_with_cancellation(plan, ExecutionCancellation::new())
}

/// Executes an approved plan sequentially with cooperative cancellation.
pub fn execute_with_cancellation(
    plan: &ApprovedPlan,
    cancellation: ExecutionCancellation,
) -> Result<ExecuteReport, ExecuteError> {
    execute_with_progress(plan, cancellation, |_| {})
}

/// Executes an approved plan and observes every progress state change.
///
/// This synchronous API is useful for embedding and deterministic tests.
/// [`ExecutionWorker`] coalesces these observations before sending them over its
/// channel. Construction validates both roots and versioning locations before
/// any synchronized-tree modification or backup artifact is created.
pub fn execute_with_progress<F>(
    plan: &ApprovedPlan,
    cancellation: ExecutionCancellation,
    mut report_progress: F,
) -> Result<ExecuteReport, ExecuteError>
where
    F: FnMut(ExecutionProgress),
{
    let total_actions = plan
        .items()
        .iter()
        .filter(|item| item.action() != Action::Skip)
        .count() as u64;
    let mut progress = ExecutionProgress {
        phase: ExecutionPhase::Validating,
        current_path: None,
        total_actions,
        processed_actions: 0,
        completed_actions: 0,
        copied_bytes: 0,
    };
    report_progress(progress.clone());

    let executor = ActionExecutor::with_cancellation(plan, cancellation.clone())?;
    let mut results = plan
        .items()
        .iter()
        .map(|item| {
            if item.action() == Action::Skip {
                Some(ActionResult::skipped(item.id(), Action::Skip, None))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();

    let (directory_creations, copies, file_deletions, directory_deletions) = action_order(plan);
    {
        let mut driver = Driver {
            executor,
            cancellation,
            results: &mut results,
            blocked_parents: Vec::new(),
            progress: &mut progress,
            report_progress: &mut report_progress,
        };
        for id in directory_creations {
            driver.process(id, ExecutionPhase::CreatingDirectories, true);
        }
        for id in copies {
            driver.process(id, ExecutionPhase::Copying, false);
        }
        for id in file_deletions {
            driver.process(id, ExecutionPhase::DeletingFiles, false);
        }
        for id in directory_deletions {
            driver.process(id, ExecutionPhase::DeletingDirectories, false);
        }
    }

    progress.phase = ExecutionPhase::Finished;
    progress.current_path = None;
    report_progress(progress.clone());
    let results = results
        .into_iter()
        .map(|result| result.expect("every plan item receives an execution result"))
        .collect();
    Ok(ExecuteReport::new(results, progress.copied_bytes))
}

struct Driver<'a, 'b, F>
where
    F: FnMut(ExecutionProgress),
{
    executor: ActionExecutor<'a>,
    cancellation: ExecutionCancellation,
    results: &'b mut [Option<ActionResult>],
    blocked_parents: Vec<BlockedParent>,
    progress: &'b mut ExecutionProgress,
    report_progress: &'b mut F,
}

impl<F> Driver<'_, '_, F>
where
    F: FnMut(ExecutionProgress),
{
    fn process(&mut self, id: PlanItemId, phase: ExecutionPhase, blocks_descendants: bool) {
        let item = self
            .executor
            .plan
            .item(id)
            .expect("approved plan item IDs are valid")
            .clone();
        let difference = self
            .executor
            .plan
            .difference(item.diff_id())
            .expect("approved plan difference IDs are valid");
        self.progress.phase = phase;
        self.progress.current_path = Some(difference.path().clone());
        (self.report_progress)(self.progress.clone());

        let destination = copy_destination(difference, item.action());
        let dependency_failure = if self.cancellation.is_cancelled() {
            None
        } else {
            destination.as_ref().and_then(|(side, path)| {
                self.blocked_parents
                    .iter()
                    .find(|blocked| {
                        blocked.side == *side && path.as_path().starts_with(&blocked.path)
                    })
                    .cloned()
            })
        };

        let result = if self.cancellation.is_cancelled() {
            ActionResult::cancelled(id, item.action())
        } else if let Some(blocked) = dependency_failure {
            let root = match blocked.side {
                ScanSide::Left => &self.executor.plan.comparison().left_root,
                ScanSide::Right => &self.executor.plan.comparison().right_root,
            };
            ActionResult::skipped(
                id,
                item.action(),
                Some(ActionError::new(
                    ActionErrorKind::ParentFailed,
                    root.join(&blocked.path),
                    format!(
                        "required parent '{}' was not created: {}",
                        blocked.path.display(),
                        blocked.reason
                    ),
                )),
            )
        } else {
            let report_progress = &mut self.report_progress;
            let progress = &mut self.progress;
            let mut action_bytes = 0_u64;
            self.executor
                .execute_item_with_observer(id, &mut |file_bytes| {
                    let delta = file_bytes.saturating_sub(action_bytes);
                    action_bytes = file_bytes;
                    progress.copied_bytes = progress.copied_bytes.saturating_add(delta);
                    report_progress(progress.clone());
                })
        };

        self.progress.processed_actions += 1;
        if result.status == ActionStatus::Completed {
            self.progress.completed_actions += 1;
        }
        if blocks_descendants && result.status != ActionStatus::Completed {
            if let Some((side, path)) = destination {
                let reason = result.error.as_ref().map_or_else(
                    || format!("parent action ended with {:?} status", result.status),
                    |error| error.message.clone(),
                );
                self.blocked_parents
                    .push(BlockedParent { side, path, reason });
            }
        }
        self.results[id.index()] = Some(result);
        (self.report_progress)(self.progress.clone());
    }
}

#[derive(Clone)]
struct BlockedParent {
    side: ScanSide,
    path: PathBuf,
    reason: String,
}

fn copy_destination(difference: &crate::Diff, action: Action) -> Option<(ScanSide, PathBuf)> {
    match action {
        Action::CopyToRight => Some((
            ScanSide::Right,
            difference
                .right()
                .unwrap_or_else(|| difference.left().expect("copy source exists"))
                .path
                .as_path()
                .to_path_buf(),
        )),
        Action::CopyToLeft => Some((
            ScanSide::Left,
            difference
                .left()
                .unwrap_or_else(|| difference.right().expect("copy source exists"))
                .path
                .as_path()
                .to_path_buf(),
        )),
        _ => None,
    }
}

fn action_order(
    plan: &ApprovedPlan,
) -> (
    Vec<PlanItemId>,
    Vec<PlanItemId>,
    Vec<PlanItemId>,
    Vec<PlanItemId>,
) {
    let mut directory_creations = Vec::new();
    let mut copies = Vec::new();
    let mut file_deletions = Vec::new();
    let mut directory_deletions = Vec::new();

    for item in plan.items() {
        let difference = plan
            .difference(item.diff_id())
            .expect("approved plan difference IDs are valid");
        match item.action() {
            Action::CopyToRight | Action::CopyToLeft => {
                let source = match item.action() {
                    Action::CopyToRight => difference.left(),
                    Action::CopyToLeft => difference.right(),
                    _ => unreachable!(),
                }
                .expect("approved copy source exists");
                if source.kind == EntryKind::Directory {
                    directory_creations.push(item.id());
                } else {
                    copies.push(item.id());
                }
            }
            Action::DeleteLeft | Action::DeleteRight => {
                let target = match item.action() {
                    Action::DeleteLeft => difference.left(),
                    Action::DeleteRight => difference.right(),
                    _ => unreachable!(),
                }
                .expect("approved deletion target exists");
                if target.kind == EntryKind::Directory {
                    directory_deletions.push(item.id());
                } else {
                    file_deletions.push(item.id());
                }
            }
            Action::Skip => {}
        }
    }

    directory_creations.sort_by_key(|id| {
        let item = plan.item(*id).expect("ordered item exists");
        let difference = plan
            .difference(item.diff_id())
            .expect("ordered diff exists");
        (
            difference.path().as_path().components().count(),
            difference.path().clone(),
        )
    });
    copies.sort_unstable();
    file_deletions.sort_unstable();
    directory_deletions.sort_by_key(|id| {
        let item = plan.item(*id).expect("ordered item exists");
        let difference = plan
            .difference(item.diff_id())
            .expect("ordered diff exists");
        (
            Reverse(difference.path().as_path().components().count()),
            difference.path().clone(),
        )
    });

    (
        directory_creations,
        copies,
        file_deletions,
        directory_deletions,
    )
}

struct CoalescedProgress {
    sender: Sender<ExecutionEvent>,
    latest: Option<ExecutionProgress>,
    last_sent: Option<Instant>,
}

impl CoalescedProgress {
    fn new(sender: Sender<ExecutionEvent>) -> Self {
        Self {
            sender,
            latest: None,
            last_sent: None,
        }
    }

    fn send(&mut self, progress: ExecutionProgress) {
        self.latest = Some(progress);
        let now = Instant::now();
        if self
            .last_sent
            .is_none_or(|last| now.duration_since(last) >= WORKER_PROGRESS_INTERVAL)
        {
            self.emit();
        }
    }

    fn finish(&mut self) {
        self.emit();
    }

    fn emit(&mut self) {
        if let Some(progress) = self.latest.take() {
            let _ = self.sender.send(ExecutionEvent::Progress(progress));
            self.last_sent = Some(Instant::now());
        }
    }
}
