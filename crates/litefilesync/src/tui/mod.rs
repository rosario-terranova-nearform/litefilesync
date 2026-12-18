mod app;
mod errors;
mod list;
mod terminal;
mod worker;

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use litefilesync_core::{
    ApprovedPlan, CompareOptions, DeletionPolicy, ExecutionEvent, ExecutionPhase,
    ExecutionProgress, ExecutionWorker, Mode, SafetyPolicy, ScanCancellation, ScanSide,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use crate::cancel;
use app::{App, AppCommand, Dialog, ExecutionStatus, InputMode, View, WorkerStatus};
use terminal::TerminalGuard;
use worker::{ScanWorker, WorkerPhase};

const EXIT_SUCCESS: u8 = 0;
const EXIT_BEFORE_EXECUTION_FAILURE: u8 = 3;
const EXIT_PARTIAL_EXECUTION: u8 = 4;
const EXIT_INTERRUPTED: u8 = 130;

pub fn run(
    left: PathBuf,
    right: PathBuf,
    mode: Mode,
    options: CompareOptions,
    filters: Vec<String>,
    safety: SafetyPolicy,
) -> anyhow::Result<u8> {
    let mut terminal_guard = TerminalGuard::enter().context("failed to initialize the terminal")?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("failed to create the terminal backend")?;
    let generation = 1;
    let mut app = App::with_safety(
        left.clone(),
        right.clone(),
        options.clone(),
        mode,
        safety.clone(),
        generation,
    )
    .with_filters(filters.clone());
    let mut worker = ScanWorker::spawn(
        left,
        right,
        options,
        filters,
        mode,
        safety,
        generation,
        ScanCancellation::new(),
    );

    let result = run_event_loop(&mut terminal, &mut app, &mut worker);
    let restoration = terminal_guard.restore();
    match (result, restoration) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error).context("failed to restore the terminal"),
        (Ok(code), Ok(())) => Ok(code),
    }
}

/// Owns an execution worker and joins it on every exit path.
///
/// In particular, dropping this guard during a terminal error cancels and waits
/// for the executor before the terminal guard restores the screen. The core
/// executor finishes any active protection/rename sequence before terminating.
struct ManagedExecutionWorker {
    generation: u64,
    worker: Option<ExecutionWorker>,
}

impl ManagedExecutionWorker {
    fn spawn(generation: u64, plan: ApprovedPlan) -> Self {
        Self {
            generation,
            worker: Some(ExecutionWorker::spawn(plan)),
        }
    }

    fn receiver(&self) -> &Receiver<ExecutionEvent> {
        self.worker
            .as_ref()
            .expect("execution worker exists until joined")
            .receiver()
    }

    fn cancel(&self) {
        if let Some(worker) = &self.worker {
            worker.cancellation().cancel();
        }
    }

    fn join(&mut self) -> thread::Result<()> {
        self.worker.take().map_or(Ok(()), ExecutionWorker::join)
    }
}

impl Drop for ManagedExecutionWorker {
    fn drop(&mut self) {
        self.cancel();
        let _ = self.join();
    }
}

fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    worker: &mut ScanWorker,
) -> anyhow::Result<u8> {
    let mut quitting = false;
    let mut execution: Option<ManagedExecutionWorker> = None;
    loop {
        if cancel::is_interrupted() && !quitting {
            quitting = true;
            app.cancel_pending_rescan();
            app.request_execution_cancellation();
            worker.cancel();
            if let Some(execution) = &execution {
                execution.cancel();
            }
        }

        let mut disconnected = false;
        loop {
            match worker.receiver().try_recv() {
                Ok(message) => app.apply(message),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }

        if disconnected && app.worker_status == WorkerStatus::Running {
            worker
                .join()
                .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
            return Err(anyhow!(
                "scan/comparison worker disconnected without a final result"
            ));
        }

        let mut execution_finished = false;
        let mut execution_disconnected = false;
        if let Some(managed) = &execution {
            loop {
                match managed.receiver().try_recv() {
                    Ok(ExecutionEvent::Progress(progress)) => {
                        app.apply_execution_progress(managed.generation, progress);
                    }
                    Ok(ExecutionEvent::Finished(result)) => {
                        app.apply_execution_finished(
                            managed.generation,
                            result.map_err(|error| error.to_string()),
                        );
                        execution_finished = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        execution_disconnected = true;
                        break;
                    }
                }
            }
        }
        if execution_disconnected && app.execution_status() == ExecutionStatus::Running {
            execution
                .take()
                .expect("disconnected execution worker exists")
                .join()
                .map_err(|_| anyhow!("execution worker panicked"))?;
            return Err(anyhow!(
                "execution worker disconnected without a final result"
            ));
        }
        if execution_finished {
            execution
                .take()
                .expect("finished execution worker exists")
                .join()
                .map_err(|_| anyhow!("execution worker panicked"))?;
        }

        if !quitting && app.rescan_pending() && app.worker_status.is_terminal() {
            restart_worker(app, worker)?;
        }
        if quitting
            && (app.worker_status.is_terminal() || worker.is_finished())
            && execution.is_none()
        {
            worker
                .join()
                .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
            if app.worker_status == WorkerStatus::Failed && !cancel::is_interrupted() {
                return Err(anyhow!(
                    "scan/comparison failed: {}",
                    app.error.as_deref().unwrap_or("unknown worker error")
                ));
            }
            return Ok(app_exit_code(app, cancel::is_interrupted()));
        }

        terminal
            .draw(|frame| draw(frame, app))
            .context("failed to draw the terminal interface")?;

        if event::poll(Duration::from_millis(50)).context("failed to poll input")? {
            let event = event::read().context("failed to read terminal input")?;
            if !quitting {
                match event {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        let control_c = key.modifiers.contains(KeyModifiers::CONTROL)
                            && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'));
                        if control_c {
                            cancel::request_interrupt();
                            quitting = true;
                            app.cancel_pending_rescan();
                            app.request_execution_cancellation();
                            worker.cancel();
                            if let Some(execution) = &execution {
                                execution.cancel();
                            }
                        } else {
                            match app.handle_key(key) {
                                AppCommand::None => {}
                                AppCommand::Quit => {
                                    quitting = true;
                                    app.cancel_pending_rescan();
                                    app.request_execution_cancellation();
                                    worker.cancel();
                                    if let Some(execution) = &execution {
                                        execution.cancel();
                                    }
                                }
                                AppCommand::RequestRescan => {
                                    if app.worker_status == WorkerStatus::Running {
                                        worker.cancel();
                                    } else {
                                        restart_worker(app, worker)?;
                                    }
                                }
                                AppCommand::StartExecution { generation, plan } => {
                                    if execution.is_some() {
                                        return Err(anyhow!(
                                            "cannot start execution while another worker is active"
                                        ));
                                    }
                                    execution =
                                        Some(ManagedExecutionWorker::spawn(generation, *plan));
                                }
                            }
                        }
                    }
                    Event::Resize(_, _) => {}
                    _ => {}
                }
            }
        }
    }
}

fn app_exit_code(app: &App, interrupted: bool) -> u8 {
    if interrupted {
        return EXIT_INTERRUPTED;
    }
    if app.execution_error().is_some() {
        return EXIT_BEFORE_EXECUTION_FAILURE;
    }
    let Some(report) = app.execution_report() else {
        return EXIT_SUCCESS;
    };
    let Some(plan) = app.plan() else {
        return EXIT_PARTIAL_EXECUTION;
    };
    if report.is_cancelled() || crate::sync::has_partial_execution(plan, report) {
        EXIT_PARTIAL_EXECUTION
    } else {
        EXIT_SUCCESS
    }
}

fn restart_worker(app: &mut App, worker: &mut ScanWorker) -> anyhow::Result<()> {
    worker
        .join()
        .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
    let generation = app.begin_rescan();
    *worker = ScanWorker::spawn(
        app.left.clone(),
        app.right.clone(),
        app.options.clone(),
        app.filters.clone(),
        app.mode,
        app.safety.clone(),
        generation,
        ScanCancellation::new(),
    );
    Ok(())
}

fn draw(frame: &mut Frame<'_>, app: &mut App) {
    let scan_active = app.worker_status == WorkerStatus::Running;
    let execution_active = app.execution_status() == ExecutionStatus::Running;
    let show_activity = scan_active || execution_active;
    let activity_height = if show_activity {
        2
    } else if app.notice().is_some() {
        1
    } else {
        0
    };
    let status_height = if app.execution_status().has_outcome() {
        5
    } else {
        4
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(activity_height),
            Constraint::Min(1),
            Constraint::Length(status_height),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let header = Paragraph::new(vec![
        Line::from(format!("Left:  {}", app.left.to_string_lossy())),
        Line::from(format!("Right: {}", app.right.to_string_lossy())),
        Line::from(format!(
            "Mode: {:?} | deletion={:?} | hash={} case={:?} mtime={}ms filters={}",
            app.mode,
            app.safety.deletion_policy(),
            app.options.hash,
            app.options.case_sensitivity,
            app.options.mtime_tolerance.as_millis(),
            app.filters.len()
        )),
    ]);
    frame.render_widget(header, chunks[0]);

    if show_activity {
        let progress = if execution_active {
            execution_progress_paragraph(app)
        } else {
            comparison_progress_paragraph(app)
        };
        frame.render_widget(progress, chunks[1]);
    } else if let Some(notice) = app.notice() {
        frame.render_widget(Paragraph::new(notice), chunks[1]);
    }

    match app.view {
        View::Progress => {
            let message = if app.worker_status == WorkerStatus::Cancelled {
                "Comparison cancelled. Press c to compare again or q to quit."
            } else {
                "Scanning and comparing in the background. Press ? for controls or q to cancel and quit."
            };
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), chunks[2]);
        }
        View::Comparison => draw_comparison(frame, app, chunks[2]),
        View::Error => {
            let message = format!(
                "Comparison failed: {}\nPress c to retry or q to quit.",
                app.error.as_deref().unwrap_or("unknown worker error")
            );
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), chunks[2]);
        }
        View::ExecutionErrors => app.render_execution_errors(frame, chunks[2]),
    }

    frame.render_widget(
        Paragraph::new(status_lines(app)).wrap(Wrap { trim: true }),
        chunks[3],
    );
    let footer = match app.input_mode() {
        InputMode::Filter => format!(
            "Filter: {}_ | Enter: finish | Backspace: edit | Esc: clear",
            app.list.filter()
        ),
        InputMode::Help => String::from("Esc or ?: close help | q: quit"),
        InputMode::Normal if execution_active => String::from(
            "Execution active: editing locked | q or Ctrl-C: controlled cancellation and quit | ?: help",
        ),
        InputMode::Normal if app.view == View::ExecutionErrors => String::from(
            "Up/Down j/k PgUp/PgDn Home/End: navigate | e/Esc: comparison | c: compare | q: quit",
        ),
        InputMode::Normal => String::from(
            "h/l: copy | d: delete | Space: skip | r: restore | m: mode | s: sync | e: errors | c: compare | ?: help | q: quit",
        ),
    };
    frame.render_widget(Paragraph::new(footer), chunks[4]);

    if app.input_mode() == InputMode::Help {
        draw_help(frame);
    }
    if let Some(dialog) = app.dialog() {
        draw_dialog(frame, app, dialog);
    }
}

fn draw_comparison(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let issue_height = if app.issues().is_empty() {
        0
    } else {
        u16::try_from(app.issues().len())
            .unwrap_or(u16::MAX)
            .saturating_add(1)
            .clamp(2, 4)
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(issue_height)])
        .split(area);
    app.list.render(frame, chunks[0]);

    if issue_height > 0 {
        let title = if app.structural_issue_count() > 0 {
            format!(
                "Issues: {} ({} structural). Planning and synchronization disabled.",
                app.issues().len(),
                app.structural_issue_count()
            )
        } else {
            format!("Issues: {}", app.issues().len())
        };
        let lines = app
            .issues()
            .iter()
            .take(usize::from(issue_height.saturating_sub(1)))
            .map(|issue| Line::from(issue.line.clone()))
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(lines).block(Block::default().title(title).borders(Borders::TOP)),
            chunks[1],
        );
    }
}

fn comparison_progress_paragraph(app: &App) -> Paragraph<'static> {
    let Some(progress) = &app.progress else {
        return Paragraph::new("Preparing comparison worker...");
    };
    let phase = match progress.phase {
        WorkerPhase::Validating => String::from("Validating roots"),
        WorkerPhase::Scanning(ScanSide::Left) => String::from("Scanning left"),
        WorkerPhase::Scanning(ScanSide::Right) => String::from("Scanning right"),
        WorkerPhase::Comparing => String::from("Comparing"),
        WorkerPhase::Planning => String::from("Planning"),
    };
    if let Some(scan) = &progress.scan {
        let current = scan
            .current_path
            .as_ref()
            .map(|path| path.as_path().to_string_lossy())
            .unwrap_or_else(|| String::from("<starting>").into());
        Paragraph::new(vec![
            Line::from(format!(
                "{phase}: {} entries, {} issues{}",
                scan.entries,
                scan.issues,
                if app.rescan_pending() {
                    " | fresh comparison queued after cancellation"
                } else {
                    ""
                }
            )),
            Line::from(format!("Current: {current}")),
        ])
    } else {
        Paragraph::new(format!(
            "{phase}{}...",
            if app.rescan_pending() {
                " | fresh comparison queued"
            } else {
                ""
            }
        ))
    }
}

fn execution_progress_paragraph(app: &App) -> Paragraph<'static> {
    let Some(progress) = app.execution_progress() else {
        return Paragraph::new("Preparing approved execution worker...");
    };
    execution_progress_lines(progress, app.execution_cancellation_requested())
}

fn execution_progress_lines(
    progress: &ExecutionProgress,
    cancellation_requested: bool,
) -> Paragraph<'static> {
    let phase = match progress.phase {
        ExecutionPhase::Validating => "Validating execution roots",
        ExecutionPhase::CreatingDirectories => "Creating directories",
        ExecutionPhase::Copying => "Copying",
        ExecutionPhase::DeletingFiles => "Deleting files and symlinks",
        ExecutionPhase::DeletingDirectories => "Deleting directories",
        ExecutionPhase::Finished => "Finishing",
    };
    let current = progress
        .current_path
        .as_ref()
        .map(|path| path.as_path().to_string_lossy())
        .unwrap_or_else(|| String::from("<preparing>").into());
    Paragraph::new(vec![
        Line::from(format!(
            "{phase}: {}/{} actions processed, {} completed, {} B copied{}",
            progress.processed_actions,
            progress.total_actions,
            progress.completed_actions,
            progress.copied_bytes,
            if cancellation_requested {
                " | cancellation requested; waiting for active-action cleanup"
            } else {
                ""
            }
        )),
        Line::from(format!("Current: {current}")),
    ])
}

fn status_lines(app: &App) -> Vec<Line<'static>> {
    let row_status = format!(
        "Rows: {} visible / {} total | Selected: {}",
        app.list.visible_len(),
        app.list.len(),
        app.list.selected_position().map_or_else(
            || String::from("none"),
            |selected| (selected + 1).to_string()
        )
    );
    let selected = app.list.selected_row().map(|row| {
        format!(
            "{}{}",
            row.difference().label(),
            if row.is_nonempty_directory() {
                ", derived directory"
            } else {
                ""
            }
        )
    });
    let first = match selected {
        Some(selected) => format!("{row_status} | {selected}"),
        None => row_status,
    };

    let mut lines = if let Some(plan) = app.plan() {
        let summary = plan.summary();
        let skips = summary.skips.left_only + summary.skips.right_only + summary.skips.paired;
        vec![
            Line::from(first),
            Line::from(format!(
                "Copy -> {} ({} B), <- {} ({} B) | Delete L {} ({} B), R {} ({} B)",
                summary.copy_to_right.count,
                summary.copy_to_right.bytes,
                summary.copy_to_left.count,
                summary.copy_to_left.bytes,
                summary.delete_left.count,
                summary.delete_left.bytes,
                summary.delete_right.count,
                summary.delete_right.bytes
            )),
            Line::from(format!(
                "Replace -> {} (new {} B, old {} B), <- {} (new {} B, old {} B)",
                summary.replace_on_right.count,
                summary.replace_on_right.source_bytes,
                summary.replace_on_right.destination_bytes,
                summary.replace_on_left.count,
                summary.replace_on_left.source_bytes,
                summary.replace_on_left.destination_bytes
            )),
            Line::from(format!(
                "Conflicts: {} ordinary, {} structural | Skips: {} (L {}, R {}, paired {}) | Overrides: {}",
                summary.conflicts,
                summary.structural_conflicts,
                skips,
                summary.skips.left_only,
                summary.skips.right_only,
                summary.skips.paired,
                summary.overrides
            )),
        ]
    } else if app.comparison().is_some() {
        vec![
            Line::from(first),
            Line::from(format!(
                "Planning disabled: {} structural scan/hash issue(s).",
                app.structural_issue_count()
            )),
            Line::from("No approved plan or synchronization operation was created."),
            Line::from(""),
        ]
    } else {
        vec![
            Line::from(first),
            Line::from("No comparison result is available yet."),
            Line::from(""),
            Line::from(""),
        ]
    };

    if let Some(report) = app.execution_report() {
        lines.push(Line::from(format!(
            "Execution: completed {} | skipped {} | cancelled {} | failed {} | copied {} B{}",
            report.completed,
            report.skipped,
            report.cancelled,
            report.failed,
            report.copied_bytes,
            if app.execution_issue_count() > 0 {
                format!(" | e: review {} issue(s)", app.execution_issue_count())
            } else {
                String::new()
            }
        )));
    } else if let Some(error) = app.execution_error() {
        lines.push(Line::from(format!(
            "Execution validation failed: {error} | The plan was not rescanned or discarded."
        )));
    }
    lines
}

fn draw_dialog(frame: &mut Frame<'_>, app: &App, dialog: &Dialog) {
    let area = centered_rect(90, 90, frame.area());
    let lines = match dialog {
        Dialog::Confirm(dialog) => vec![
            Line::from(dialog.message.clone()),
            Line::from(""),
            Line::from("No is the default. y: confirm | n, Esc or Enter: cancel"),
        ],
        Dialog::Synchronize(dialog) => sync_dialog_lines(app, dialog),
    };
    let title = match dialog {
        Dialog::Confirm(_) => "Confirm discard",
        Dialog::Synchronize(_) => "Confirm synchronization",
    };
    let paragraph = Paragraph::new(lines)
        .block(Block::default().title(title).borders(Borders::ALL))
        .alignment(Alignment::Left)
        .wrap(Wrap { trim: false });
    frame.render_widget(Clear, area);
    frame.render_widget(paragraph, area);
}

fn sync_dialog_lines(app: &App, dialog: &app::SyncDialog) -> Vec<Line<'static>> {
    let Some(plan) = app.plan() else {
        return vec![Line::from("No plan is available.")];
    };
    let comparison = plan.comparison();
    let summary = plan.summary();
    let skips = summary.skips.left_only + summary.skips.right_only + summary.skips.paired;
    let policy = plan.safety_policy().deletion_policy();
    let replacement_old_label = if policy == DeletionPolicy::Permanent {
        "permanently deleted old"
    } else {
        "protected old"
    };
    let mut lines = vec![
        Line::from("Review every risk before approval. No filesystem action has started."),
        Line::from(format!("Left root:  {}", comparison.left_root.display())),
        Line::from(format!("Right root: {}", comparison.right_root.display())),
        Line::from(format!(
            "Mode: {:?} | Deletion policy: {:?}",
            plan.mode(),
            policy
        )),
        Line::from(format!(
            "Compare: hash={} case={:?} mtime={}ms | Persistent filters: {}",
            app.options.hash,
            app.options.case_sensitivity,
            app.options.mtime_tolerance.as_millis(),
            app.filters.len()
        )),
        Line::from(format!(
            "Copies ->: {} ({} B) | <-: {} ({} B)",
            summary.copy_to_right.count,
            summary.copy_to_right.bytes,
            summary.copy_to_left.count,
            summary.copy_to_left.bytes
        )),
        Line::from(format!(
            "Replacements ->: {} (new {} B, {replacement_old_label} {} B)",
            summary.replace_on_right.count,
            summary.replace_on_right.source_bytes,
            summary.replace_on_right.destination_bytes
        )),
        Line::from(format!(
            "Replacements <-: {} (new {} B, {replacement_old_label} {} B)",
            summary.replace_on_left.count,
            summary.replace_on_left.source_bytes,
            summary.replace_on_left.destination_bytes
        )),
        Line::from(format!(
            "Deletions L: {} ({} B) | R: {} ({} B)",
            summary.delete_left.count,
            summary.delete_left.bytes,
            summary.delete_right.count,
            summary.delete_right.bytes
        )),
        Line::from(format!(
            "Conflicts: {} ordinary, {} structural | Skips: {} (L {}, R {}, paired {})",
            summary.conflicts,
            summary.structural_conflicts,
            skips,
            summary.skips.left_only,
            summary.skips.right_only,
            summary.skips.paired
        )),
        Line::from(format!("User overrides: {}", summary.overrides)),
    ];
    if policy == DeletionPolicy::Versioning {
        lines.push(Line::from(format!(
            "Versioning left:  {}",
            versioning_destination(
                plan.safety_policy().versioning().left(),
                &comparison.left_root
            )
        )));
        lines.push(Line::from(format!(
            "Versioning right: {}",
            versioning_destination(
                plan.safety_policy().versioning().right(),
                &comparison.right_root
            )
        )));
    }
    if policy == DeletionPolicy::Permanent {
        lines.push(Line::from(
            "WARNING: permanent deletion cannot protect replaced or deleted data.",
        ));
        lines.push(Line::from(format!(
            "Type DELETE exactly: {}",
            dialog.permanent_confirmation
        )));
    }
    if let Some(error) = &dialog.error {
        lines.push(Line::from(format!("Error: {error}")));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(if policy == DeletionPolicy::Permanent {
        "No is the default. Type DELETE, then y: execute | Backspace: edit | n/Esc/Enter: cancel"
    } else {
        "No is the default. y: approve and execute | n/Esc/Enter: cancel"
    }));
    lines
}

fn versioning_destination(configured: Option<&Path>, root: &Path) -> String {
    if let Some(configured) = configured {
        return configured.display().to_string();
    }
    let Some(name) = root.file_name() else {
        return String::from("<unavailable for this root>");
    };
    let mut backup_name = OsString::from(name);
    backup_name.push(".litefilesync-backup");
    root.parent()
        .map(|parent| parent.join(backup_name).display().to_string())
        .unwrap_or_else(|| String::from("<unavailable for this root>"))
}

fn draw_help(frame: &mut Frame<'_>) {
    let area = centered_rect(85, 90, frame.area());
    let help = Paragraph::new(vec![
        Line::from("Up/Down or j/k  Move selection"),
        Line::from("PageUp/PageDown  Move by one viewport"),
        Line::from("Home/End         Select first/last row"),
        Line::from("a                Toggle non-equal/all rows"),
        Line::from("/                Edit a case-insensitive display filter"),
        Line::from("h / l            Copy to left / right when legal"),
        Line::from("d                Delete the legal orphan side"),
        Line::from("Space            Skip selected row"),
        Line::from("r                Restore the proposed action"),
        Line::from("m                Toggle update/mirror; overrides require confirmation"),
        Line::from("s                Review risks and confirm synchronization"),
        Line::from("e                Toggle execution error review"),
        Line::from("c                Compare again; discard requires confirmation"),
        Line::from("Esc              Clear filter, close errors/help or cancel a dialog"),
        Line::from("q                Quit; active work/overrides require confirmation"),
        Line::from("Ctrl-C           Request controlled cancellation and exit"),
        Line::from(""),
        Line::from("Filtering changes only displayed rows, never plan actions."),
        Line::from("Execution runs in a separate worker. Completed plans and results"),
        Line::from("remain read-only until a confirmed manual recomparison."),
    ])
    .block(Block::default().title("Help").borders(Borders::ALL))
    .alignment(Alignment::Left)
    .wrap(Wrap { trim: false });
    frame.render_widget(Clear, area);
    frame.render_widget(help, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use litefilesync_core::{
        Comparison, ComparisonIssue, Diff, Entry, EntryKind, IssueSeverity, Plan, RelativePath,
        SafetyPolicy, ScanIssue, ScanIssueKind, ScanProgress,
    };
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::tui::worker::{PreparedComparison, WorkerMessage, WorkerProgress};

    fn entry(path: &str, size: u64) -> Entry {
        Entry {
            path: RelativePath::new(path).unwrap(),
            kind: EntryKind::File,
            size,
            mtime: None,
            symlink_target: None,
            content_hash: None,
            permissions: Default::default(),
        }
    }

    fn app() -> App {
        App::new(
            PathBuf::from("left"),
            PathBuf::from("right"),
            CompareOptions::default(),
            Mode::Mirror,
            1,
        )
    }

    fn comparison(differences: Vec<Diff>, issues: Vec<ComparisonIssue>) -> Comparison {
        Comparison {
            left_root: PathBuf::from("left"),
            right_root: PathBuf::from("right"),
            options: CompareOptions::default(),
            differences,
            issues,
        }
    }

    fn app_with_plan(plan: Plan) -> App {
        let mut app = app();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        });
        app
    }

    fn start_execution(app: &mut App) -> (u64, Box<ApprovedPlan>) {
        app.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::NONE,
        ));
        let AppCommand::StartExecution { generation, plan } = app.handle_key(
            crossterm::event::KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        ) else {
            panic!("confirmation should approve execution");
        };
        (generation, plan)
    }

    #[test]
    fn status_uses_the_cached_plan_summary() {
        let mut app = app();
        let comparison = comparison(
            vec![
                Diff::LeftOnly {
                    left: entry("copy", 4),
                },
                Diff::NewerLeft {
                    left: entry("replace", 5),
                    right: entry("replace", 2),
                },
                Diff::RightOnly {
                    right: entry("delete", 3),
                },
                Diff::Equal {
                    left: entry("same", 8),
                    right: entry("same", 8),
                },
            ],
            Vec::new(),
        );
        let plan = Plan::automatic(comparison, Mode::Mirror, SafetyPolicy::default()).unwrap();
        let summary = *plan.summary();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        });

        let lines = status_lines(&app)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(lines.contains(&format!(
            "Copy -> {} ({} B)",
            summary.copy_to_right.count, summary.copy_to_right.bytes
        )));
        assert!(lines.contains(&format!(
            "Delete L {} ({} B), R {} ({} B)",
            summary.delete_left.count,
            summary.delete_left.bytes,
            summary.delete_right.count,
            summary.delete_right.bytes
        )));
        assert!(lines.contains(&format!(
            "Replace -> {} (new {} B, old {} B)",
            summary.replace_on_right.count,
            summary.replace_on_right.source_bytes,
            summary.replace_on_right.destination_bytes
        )));
        assert!(lines.contains("Skips: 1 (L 0, R 0, paired 1)"));
    }

    #[test]
    fn progress_buffer_shows_counts_and_current_path() {
        let mut app = app();
        app.apply(WorkerMessage::Progress {
            generation: 1,
            progress: WorkerProgress {
                phase: WorkerPhase::Scanning(ScanSide::Left),
                scan: Some(ScanProgress {
                    current_path: Some(RelativePath::new("dir/current").unwrap()),
                    entries: 42,
                    issues: 2,
                }),
            },
        });
        let backend = TestBackend::new(120, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = buffer_text(&terminal);

        assert!(text.contains("Scanning left: 42 entries, 2 issues"));
        assert!(text.contains(&format!(
            "Current: {}",
            RelativePath::new("dir/current")
                .unwrap()
                .as_path()
                .to_string_lossy()
        )));
    }

    #[test]
    fn structural_issue_buffer_disables_planning_and_synchronization() {
        let mut app = app();
        let comparison = comparison(
            Vec::new(),
            vec![ComparisonIssue {
                side: ScanSide::Left,
                issue: ScanIssue::new(
                    RelativePath::new("unreadable").unwrap(),
                    IssueSeverity::Error,
                    ScanIssueKind::Read,
                    "permission denied",
                ),
            }],
        );
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Blocked(Box::new(comparison)),
        });
        let backend = TestBackend::new(120, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = buffer_text(&terminal);

        assert!(text.contains("Planning and synchronization disabled"));
        assert!(text.contains("permission denied"));
        assert!(text.contains("Planning disabled: 1 structural scan/hash issue(s)"));
    }

    #[test]
    fn synchronization_dialog_contains_the_complete_risk_summary() {
        let mut app = app();
        let plan = Plan::automatic(
            comparison(
                vec![
                    Diff::LeftOnly {
                        left: entry("copy", 4),
                    },
                    Diff::NewerLeft {
                        left: entry("replace", 5),
                        right: entry("replace", 2),
                    },
                    Diff::RightOnly {
                        right: entry("delete", 3),
                    },
                ],
                Vec::new(),
            ),
            Mode::Mirror,
            SafetyPolicy::default(),
        )
        .unwrap();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        });

        let text = sync_dialog_lines(&app, &Default::default())
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "Left root:",
            "Right root:",
            "Mode: Mirror | Deletion policy: Versioning",
            "Copies ->: 1 (4 B)",
            "Replacements ->: 1 (new 5 B, protected old 2 B)",
            "Deletions L: 0 (0 B) | R: 1 (3 B)",
            "User overrides: 0",
            "Versioning left:",
            "Versioning right:",
            "No is the default",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text}");
        }
    }

    #[test]
    fn permanent_dialog_does_not_claim_replacements_are_protected() {
        let mut app = app();
        let plan = Plan::automatic(
            comparison(
                vec![Diff::NewerLeft {
                    left: entry("replace", 5),
                    right: entry("replace", 2),
                }],
                Vec::new(),
            ),
            Mode::Mirror,
            SafetyPolicy::new(DeletionPolicy::Permanent, Default::default()),
        )
        .unwrap();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        });

        let text = sync_dialog_lines(&app, &Default::default())
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("permanently deleted old 2 B"));
        assert!(!text.contains("protected old"));
        assert!(text.contains("WARNING: permanent deletion cannot protect"));
    }

    #[test]
    fn completion_summary_uses_the_execute_report_counters() {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let plan = Plan::automatic(
            Comparison {
                left_root: std::fs::canonicalize(left).unwrap(),
                right_root: std::fs::canonicalize(right).unwrap(),
                options: CompareOptions::default(),
                differences: Vec::new(),
                issues: Vec::new(),
            },
            Mode::Update,
            SafetyPolicy::default(),
        )
        .unwrap();
        let mut app = app();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        });
        app.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::NONE,
        ));
        let AppCommand::StartExecution { generation, plan } = app.handle_key(
            crossterm::event::KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        ) else {
            panic!("confirmation should approve execution");
        };
        let report = litefilesync_core::execute(&plan).unwrap();
        app.apply_execution_finished(generation, Ok(report));

        let text = status_lines(&app)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text
            .contains("Execution: completed 0 | skipped 0 | cancelled 0 | failed 0 | copied 0 B"));
        assert_eq!(app_exit_code(&app, false), EXIT_SUCCESS);
        assert!(!app.rescan_pending());
    }

    #[test]
    fn execution_outcomes_map_to_distinct_exit_codes() {
        let empty_plan = Plan::automatic(
            comparison(Vec::new(), Vec::new()),
            Mode::Update,
            SafetyPolicy::default(),
        )
        .unwrap();
        let mut validation_failure = app_with_plan(empty_plan);
        let (generation, _plan) = start_execution(&mut validation_failure);
        validation_failure
            .apply_execution_finished(generation, Err(String::from("injected validation failure")));
        assert_eq!(
            app_exit_code(&validation_failure, false),
            EXIT_BEFORE_EXECUTION_FAILURE
        );

        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        std::fs::write(left.join("file"), b"contents").unwrap();
        let plan = Plan::automatic(
            litefilesync_core::compare(
                &litefilesync_core::scan(&left).unwrap(),
                &litefilesync_core::scan(&right).unwrap(),
            ),
            Mode::Update,
            SafetyPolicy::default(),
        )
        .unwrap();
        let mut cancelled = app_with_plan(plan);
        let (generation, approved) = start_execution(&mut cancelled);
        let cancellation = litefilesync_core::ExecutionCancellation::new();
        cancellation.cancel();
        let report = litefilesync_core::execute_with_cancellation(&approved, cancellation).unwrap();
        cancelled.apply_execution_finished(generation, Ok(report));
        assert_eq!(app_exit_code(&cancelled, false), EXIT_PARTIAL_EXECUTION);
        assert!(!right.join("file").exists());

        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        let conflict_plan = Plan::automatic(
            Comparison {
                left_root: std::fs::canonicalize(left).unwrap(),
                right_root: std::fs::canonicalize(right).unwrap(),
                options: CompareOptions::default(),
                differences: vec![Diff::Conflict {
                    left: entry("conflict", 1),
                    right: entry("conflict", 2),
                    reason: litefilesync_core::ConflictReason::ContentWithinTolerance,
                }],
                issues: Vec::new(),
            },
            Mode::Update,
            SafetyPolicy::default(),
        )
        .unwrap();
        let mut conflict = app_with_plan(conflict_plan);
        let (generation, approved) = start_execution(&mut conflict);
        let report = litefilesync_core::execute(&approved).unwrap();
        conflict.apply_execution_finished(generation, Ok(report));
        assert_eq!(app_exit_code(&conflict, false), EXIT_PARTIAL_EXECUTION);
        assert_eq!(app_exit_code(&conflict, true), EXIT_INTERRUPTED);
    }

    #[test]
    fn managed_background_execution_updates_app_and_preserves_results() {
        let temporary = tempfile::tempdir().unwrap();
        let left = temporary.path().join("left");
        let right = temporary.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        std::fs::write(left.join("file"), b"contents").unwrap();
        let left_scan = litefilesync_core::scan(&left).unwrap();
        let right_scan = litefilesync_core::scan(&right).unwrap();
        let comparison = litefilesync_core::compare(&left_scan, &right_scan);
        let plan = Plan::automatic(comparison, Mode::Update, SafetyPolicy::default()).unwrap();
        let mut app = app();
        app.apply(WorkerMessage::Finished {
            generation: 1,
            prepared: PreparedComparison::Ready(Box::new(plan)),
        });
        app.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::NONE,
        ));
        let AppCommand::StartExecution { generation, plan } = app.handle_key(
            crossterm::event::KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
        ) else {
            panic!("confirmation should approve execution");
        };

        let mut worker = ManagedExecutionWorker::spawn(generation, *plan);
        loop {
            match worker.receiver().recv().unwrap() {
                ExecutionEvent::Progress(progress) => {
                    app.apply_execution_progress(generation, progress);
                }
                ExecutionEvent::Finished(result) => {
                    app.apply_execution_finished(
                        generation,
                        result.map_err(|error| error.to_string()),
                    );
                    break;
                }
            }
        }
        worker.join().unwrap();

        assert_eq!(std::fs::read(right.join("file")).unwrap(), b"contents");
        assert_eq!(app.execution_status(), ExecutionStatus::Finished);
        assert_eq!(app.execution_report().unwrap().completed, 1);
        assert_eq!(app.plan().unwrap().summary().copy_to_right.count, 1);
        assert!(!app.rescan_pending());
    }

    #[test]
    fn execution_progress_contains_path_actions_and_bytes() {
        let progress = ExecutionProgress {
            phase: ExecutionPhase::Copying,
            current_path: Some(RelativePath::new("large/file").unwrap()),
            total_actions: 20,
            processed_actions: 4,
            completed_actions: 3,
            copied_bytes: 1_024,
        };
        let backend = TestBackend::new(140, 3);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(execution_progress_lines(&progress, true), frame.area());
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("4/20 actions processed"));
        assert!(text.contains("3 completed"));
        assert!(text.contains("1024 B copied"));
        assert!(text.contains("cancellation requested"));
        assert!(text.contains(
            RelativePath::new("large/file")
                .unwrap()
                .as_path()
                .to_string_lossy()
                .as_ref()
        ));
    }

    #[test]
    fn override_markers_are_rendered_in_the_comparison_buffer() {
        let mut app = app_with_plan(
            Plan::automatic(
                comparison(
                    vec![Diff::LeftOnly {
                        left: entry("orphan", 1),
                    }],
                    Vec::new(),
                ),
                Mode::Update,
                SafetyPolicy::default(),
            )
            .unwrap(),
        );
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(!buffer_text(&terminal).contains("*del-L"));

        app.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('d'),
            KeyModifiers::NONE,
        ));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(buffer_text(&terminal).contains("*del-L"));
    }

    #[test]
    fn execution_error_view_is_rendered_after_completion() {
        let mut app = app_with_plan(
            Plan::automatic(
                comparison(
                    vec![Diff::LeftOnly {
                        left: entry("missing-source", 1),
                    }],
                    Vec::new(),
                ),
                Mode::Update,
                SafetyPolicy::default(),
            )
            .unwrap(),
        );
        let (generation, plan) = start_execution(&mut app);
        // The comparison roots do not exist, so execution fails validation.
        let result = litefilesync_core::execute(&plan).map_err(|error| error.to_string());
        assert!(result.is_err());
        app.apply_execution_finished(generation, result);
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(buffer_text(&terminal).contains("Execution validation failed"));
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }
}
