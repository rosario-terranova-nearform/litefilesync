use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use litefilesync_core::{
    compare_with_options_cancellable, filters_ignore_case, scan_with_options, validate_roots,
    CompareOptions, Comparison, Error, FilterSet, Mode, Plan, SafetyPolicy, Scan, ScanCancellation,
    ScanOptions, ScanProgress, ScanSide,
};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerPhase {
    Validating,
    Scanning(ScanSide),
    Comparing,
    Planning,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkerProgress {
    pub phase: WorkerPhase,
    pub scan: Option<ScanProgress>,
}

pub enum PreparedComparison {
    Ready(Box<Plan>),
    Blocked(Box<Comparison>),
}

impl PreparedComparison {
    pub fn comparison(&self) -> &Comparison {
        match self {
            Self::Ready(plan) => plan.comparison(),
            Self::Blocked(comparison) => comparison,
        }
    }

    pub fn plan(&self) -> Option<&Plan> {
        match self {
            Self::Ready(plan) => Some(plan),
            Self::Blocked(_) => None,
        }
    }
}

pub enum WorkerMessage {
    Progress {
        generation: u64,
        progress: WorkerProgress,
    },
    Finished {
        generation: u64,
        prepared: PreparedComparison,
    },
    Cancelled {
        generation: u64,
    },
    Failed {
        generation: u64,
        error: String,
    },
}

struct WorkerConfig {
    left: PathBuf,
    right: PathBuf,
    options: CompareOptions,
    filters: Vec<String>,
    mode: Mode,
    safety: SafetyPolicy,
}

pub struct ScanWorker {
    cancellation: ScanCancellation,
    receiver: Receiver<WorkerMessage>,
    join: Option<JoinHandle<()>>,
}

impl ScanWorker {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        left: PathBuf,
        right: PathBuf,
        options: CompareOptions,
        filters: Vec<String>,
        mode: Mode,
        safety: SafetyPolicy,
        generation: u64,
        cancellation: ScanCancellation,
    ) -> Self {
        let worker_cancellation = cancellation.clone();
        let (sender, receiver) = mpsc::channel();
        let config = WorkerConfig {
            left,
            right,
            options,
            filters,
            mode,
            safety,
        };
        let join = thread::spawn(move || {
            run_worker(config, generation, worker_cancellation, sender);
        });
        Self {
            cancellation,
            receiver,
            join: Some(join),
        }
    }

    pub fn receiver(&self) -> &Receiver<WorkerMessage> {
        &self.receiver
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Joins a worker that has finished or reported a terminal message.
    pub fn join(&mut self) -> thread::Result<()> {
        if let Some(join) = self.join.take() {
            join.join()
        } else {
            Ok(())
        }
    }
}

impl Drop for ScanWorker {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

fn run_worker(
    config: WorkerConfig,
    generation: u64,
    cancellation: ScanCancellation,
    sender: Sender<WorkerMessage>,
) {
    let WorkerConfig {
        left,
        right,
        options,
        filters,
        mode,
        safety,
    } = config;
    let mut progress = ProgressCoalescer::new(sender.clone(), generation);
    let outcome = (|| {
        check_cancelled(&cancellation)?;
        progress.send_at(
            WorkerProgress {
                phase: WorkerPhase::Validating,
                scan: None,
            },
            Instant::now(),
        );
        let roots = validate_roots(&left, &right)?;
        let filter = FilterSet::parse(
            &filters,
            filters_ignore_case(options.case_sensitivity, roots.left(), roots.right()),
        )
        .map_err(|error| Error::Io(std::io::Error::other(error)))?;
        let left = scan_root(
            roots.left(),
            ScanSide::Left,
            &cancellation,
            &filter,
            &mut progress,
        )?;
        check_cancelled(&cancellation)?;
        let right = scan_root(
            roots.right(),
            ScanSide::Right,
            &cancellation,
            &filter,
            &mut progress,
        )?;
        check_cancelled(&cancellation)?;
        progress.send_at(
            WorkerProgress {
                phase: WorkerPhase::Comparing,
                scan: None,
            },
            Instant::now(),
        );
        let comparison = compare_with_options_cancellable(&left, &right, &options, &cancellation)?;
        check_cancelled(&cancellation)?;
        progress.send_at(
            WorkerProgress {
                phase: WorkerPhase::Planning,
                scan: None,
            },
            Instant::now(),
        );
        if comparison.has_structural_issues() {
            return Ok(PreparedComparison::Blocked(Box::new(comparison)));
        }
        let plan = Plan::automatic(comparison, mode, safety)
            .map_err(|error| Error::Io(std::io::Error::other(error)))?;
        Ok(PreparedComparison::Ready(Box::new(plan)))
    })();

    progress.flush();
    let message = match outcome {
        Ok(prepared) => WorkerMessage::Finished {
            generation,
            prepared,
        },
        Err(Error::ScanCancelled | Error::ComparisonCancelled) => {
            WorkerMessage::Cancelled { generation }
        }
        Err(error) => WorkerMessage::Failed {
            generation,
            error: error.to_string(),
        },
    };
    let _ = sender.send(message);
}

fn scan_root(
    root: &std::path::Path,
    side: ScanSide,
    cancellation: &ScanCancellation,
    filter: &FilterSet,
    progress: &mut ProgressCoalescer,
) -> Result<Scan, Error> {
    let options = ScanOptions {
        cancellation: cancellation.clone(),
        filter: filter.clone(),
    };
    scan_with_options(root, &options, |scan| {
        progress.send_at(
            WorkerProgress {
                phase: WorkerPhase::Scanning(side),
                scan: Some(scan),
            },
            Instant::now(),
        );
    })
}

fn check_cancelled(cancellation: &ScanCancellation) -> Result<(), Error> {
    if cancellation.is_cancelled() {
        Err(Error::ScanCancelled)
    } else {
        Ok(())
    }
}

struct ProgressCoalescer {
    sender: Sender<WorkerMessage>,
    generation: u64,
    latest: Option<WorkerProgress>,
    last_sent: Option<Instant>,
}

impl ProgressCoalescer {
    fn new(sender: Sender<WorkerMessage>, generation: u64) -> Self {
        Self {
            sender,
            generation,
            latest: None,
            last_sent: None,
        }
    }

    fn send_at(&mut self, progress: WorkerProgress, now: Instant) {
        self.latest = Some(progress);
        if self
            .last_sent
            .is_none_or(|last| now.duration_since(last) >= PROGRESS_INTERVAL)
        {
            self.emit_at(now);
        }
    }

    fn flush(&mut self) {
        self.emit_at(Instant::now());
    }

    fn emit_at(&mut self, now: Instant) {
        if let Some(progress) = self.latest.take() {
            let _ = self.sender.send(WorkerMessage::Progress {
                generation: self.generation,
                progress,
            });
            self.last_sent = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(entries: u64) -> WorkerProgress {
        WorkerProgress {
            phase: WorkerPhase::Scanning(ScanSide::Left),
            scan: Some(ScanProgress {
                current_path: None,
                entries,
                issues: 0,
            }),
        }
    }

    fn received_progress(receiver: &Receiver<WorkerMessage>) -> Vec<u64> {
        receiver
            .try_iter()
            .map(|message| match message {
                WorkerMessage::Progress { progress, .. } => progress.scan.unwrap().entries,
                _ => panic!("unexpected terminal message"),
            })
            .collect()
    }

    #[test]
    fn coalescing_keeps_the_latest_pending_progress_and_flushes_it() {
        let (sender, receiver) = mpsc::channel();
        let mut coalescer = ProgressCoalescer::new(sender, 7);
        let start = Instant::now();
        coalescer.send_at(progress(1), start);
        coalescer.send_at(progress(2), start + Duration::from_millis(10));
        coalescer.send_at(progress(3), start + Duration::from_millis(20));
        assert_eq!(received_progress(&receiver), [1]);

        coalescer.send_at(progress(4), start + Duration::from_millis(50));
        assert_eq!(received_progress(&receiver), [4]);
        coalescer.send_at(progress(5), start + Duration::from_millis(60));
        coalescer.flush();
        assert_eq!(received_progress(&receiver), [5]);
    }

    #[test]
    fn valid_worker_returns_an_unapproved_plan_without_modifying_files() {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        std::fs::write(left.join("copy"), b"left").unwrap();
        let mut worker = ScanWorker::spawn(
            left,
            right.clone(),
            CompareOptions::default(),
            Vec::new(),
            Mode::Update,
            SafetyPolicy::default(),
            1,
            ScanCancellation::new(),
        );

        let prepared = loop {
            match worker.receiver().recv().unwrap() {
                WorkerMessage::Progress { .. } => {}
                WorkerMessage::Finished { prepared, .. } => break prepared,
                _ => panic!("worker did not finish successfully"),
            }
        };
        worker.join().unwrap();
        let PreparedComparison::Ready(plan) = prepared else {
            panic!("valid comparison must produce a plan")
        };
        assert_eq!(plan.summary().copy_to_right.count, 1);
        assert!(!right.join("copy").exists());
        assert_eq!(std::fs::read_dir(temporary.path()).unwrap().count(), 2);
    }

    #[test]
    fn pre_cancelled_worker_reports_cancellation_without_a_plan() {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let cancellation = ScanCancellation::new();
        cancellation.cancel();
        let mut worker = ScanWorker::spawn(
            left,
            right,
            CompareOptions::default(),
            Vec::new(),
            Mode::Update,
            SafetyPolicy::default(),
            1,
            cancellation,
        );

        let message = worker.receiver().recv().unwrap();
        assert!(matches!(
            message,
            WorkerMessage::Cancelled { generation: 1 }
        ));
        worker.join().unwrap();
    }
}
