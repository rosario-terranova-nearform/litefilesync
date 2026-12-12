mod app;
mod list;
mod terminal;
mod worker;

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use anyhow::{anyhow, Context};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use litefilesync_core::{CompareOptions, Mode, ScanCancellation, ScanSide};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use crate::cancel;
use app::{App, AppCommand, InputMode, View, WorkerStatus};
use terminal::TerminalGuard;
use worker::{ScanWorker, WorkerPhase};

pub fn run(left: PathBuf, right: PathBuf, mode: Mode) -> anyhow::Result<u8> {
    let mut terminal_guard = TerminalGuard::enter().context("failed to initialize the terminal")?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("failed to create the terminal backend")?;
    let options = CompareOptions::default();
    let generation = 1;
    let mut app = App::new(
        left.clone(),
        right.clone(),
        options.clone(),
        mode,
        generation,
    );
    let mut worker = ScanWorker::spawn(
        left,
        right,
        options,
        mode,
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

fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    worker: &mut ScanWorker,
) -> anyhow::Result<u8> {
    let mut quitting = false;
    loop {
        if cancel::is_interrupted() && !quitting {
            quitting = true;
            app.cancel_pending_rescan();
            worker.cancel();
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
        if !quitting && app.rescan_pending() && app.worker_status.is_terminal() {
            restart_worker(app, worker)?;
        }
        if quitting && (app.worker_status.is_terminal() || worker.is_finished()) {
            worker
                .join()
                .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
            if app.worker_status == WorkerStatus::Failed && !cancel::is_interrupted() {
                return Err(anyhow!(
                    "scan/comparison failed: {}",
                    app.error.as_deref().unwrap_or("unknown worker error")
                ));
            }
            return Ok(if cancel::is_interrupted() { 130 } else { 0 });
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
                            worker.cancel();
                        } else {
                            match app.handle_key(key) {
                                AppCommand::None => {}
                                AppCommand::Quit => {
                                    quitting = true;
                                    app.cancel_pending_rescan();
                                    worker.cancel();
                                }
                                AppCommand::RequestRescan => {
                                    if app.worker_status == WorkerStatus::Running {
                                        worker.cancel();
                                    } else {
                                        restart_worker(app, worker)?;
                                    }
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

fn restart_worker(app: &mut App, worker: &mut ScanWorker) -> anyhow::Result<()> {
    worker
        .join()
        .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
    let generation = app.begin_rescan();
    *worker = ScanWorker::spawn(
        app.left.clone(),
        app.right.clone(),
        app.options.clone(),
        app.mode,
        generation,
        ScanCancellation::new(),
    );
    Ok(())
}

fn draw(frame: &mut Frame, app: &mut App) {
    let show_progress = app.worker_status == WorkerStatus::Running;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(if show_progress { 2 } else { 0 }),
            Constraint::Min(1),
            Constraint::Length(4),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let header = Paragraph::new(vec![
        Line::from(format!("Left:  {}", app.left.to_string_lossy())),
        Line::from(format!("Right: {}", app.right.to_string_lossy())),
        Line::from(format!(
            "Mode: {:?} | hash={} case={:?} mtime={}ms | Read-only: editing and sync not implemented",
            app.mode,
            app.options.hash,
            app.options.case_sensitivity,
            app.options.mtime_tolerance.as_millis()
        )),
    ]);
    frame.render_widget(header, chunks[0]);

    if show_progress {
        frame.render_widget(progress_paragraph(app), chunks[1]);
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
        InputMode::Normal => String::from(
            "Up/Down j/k: move | PgUp/PgDn Home/End | /: filter | a: all | c: compare | ?: help | q: quit",
        ),
    };
    frame.render_widget(Paragraph::new(footer), chunks[4]);

    if app.input_mode() == InputMode::Help {
        draw_help(frame);
    }
}

fn draw_comparison(frame: &mut Frame, app: &mut App, area: Rect) {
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

fn progress_paragraph(app: &App) -> Paragraph<'static> {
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

    if let Some(plan) = app.plan() {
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
    }
}

fn draw_help(frame: &mut Frame) {
    let area = centered_rect(80, 80, frame.area());
    let help = Paragraph::new(vec![
        Line::from("Up/Down or j/k  Move selection"),
        Line::from("PageUp/PageDown  Move by one viewport"),
        Line::from("Home/End         Select first/last row"),
        Line::from("a                Toggle non-equal/all rows"),
        Line::from("/                Edit a case-insensitive display filter"),
        Line::from("Esc              Clear filter or close this help"),
        Line::from("c                Compare again; an active scan is cancelled first"),
        Line::from("?                Open/close this help"),
        Line::from("q                Quit, cancelling an active worker"),
        Line::from(""),
        Line::from("The filter changes only displayed rows, never plan actions."),
        Line::from("Read-only: action editing and synchronization are not implemented."),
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
