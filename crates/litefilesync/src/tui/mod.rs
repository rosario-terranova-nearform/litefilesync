mod app;
mod terminal;
mod worker;

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use anyhow::{anyhow, Context};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use litefilesync_core::{CompareOptions, Mode};
use ratatui::backend::CrosstermBackend;
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::{Frame, Terminal};

use crate::cancel;
use app::{App, View, WorkerStatus};
use terminal::TerminalGuard;
use worker::ScanWorker;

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
        cancel::scan_cancellation(),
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
        if cancel::is_interrupted() {
            quitting = true;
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

        if app.worker_status == WorkerStatus::Failed {
            worker
                .join()
                .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
            return Err(anyhow!(
                "scan/comparison failed: {}",
                app.error.as_deref().unwrap_or("unknown worker error")
            ));
        }
        if disconnected && app.worker_status == WorkerStatus::Running {
            worker
                .join()
                .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
            return Err(anyhow!(
                "scan/comparison worker disconnected without a final result"
            ));
        }
        if quitting && (app.worker_status.is_terminal() || worker.is_finished()) {
            worker
                .join()
                .map_err(|_| anyhow!("scan/comparison worker panicked"))?;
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
                            worker.cancel();
                        } else if matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q')) {
                            quitting = true;
                            worker.cancel();
                        }
                    }
                    Event::Resize(_, _) => {}
                    _ => {}
                }
            }
        }
    }
}

fn draw(frame: &mut Frame, app: &App) {
    let mut lines = vec![
        format!("Left:  {}", app.left.display()),
        format!("Right: {}", app.right.display()),
        format!("Mode: {:?}", app.mode),
        format!(
            "Comparison: hash={} case={:?} mtime_tolerance={}ms",
            app.options.hash,
            app.options.case_sensitivity,
            app.options.mtime_tolerance.as_millis()
        ),
        String::new(),
    ];
    match app.view {
        View::Progress => {
            lines.push(String::from("Scanning and comparing in the background..."));
            if let Some(progress) = &app.progress {
                lines.push(format!("Phase: {:?}", progress.phase));
                if let Some(scan) = &progress.scan {
                    lines.push(format!(
                        "Entries: {}  Issues: {}",
                        scan.entries, scan.issues
                    ));
                    if let Some(path) = &scan.current_path {
                        lines.push(format!("Current: {}", path.as_path().display()));
                    }
                }
            }
            if app.worker_status == WorkerStatus::Cancelled {
                lines.push(String::from("Worker cancelled."));
            }
        }
        View::Comparison => {
            if let Some(prepared) = &app.prepared {
                let comparison = prepared.comparison();
                lines.push(format!("Comparison rows: {}", comparison.differences.len()));
                lines.push(format!("Scan/hash issues: {}", comparison.issues.len()));
                if prepared.plan().is_some() {
                    lines.push(String::from(
                        "Unapproved plan ready. Detailed comparison rows arrive in the next task.",
                    ));
                } else {
                    lines.push(String::from(
                        "Structural scan or hash issues prevent synchronization planning.",
                    ));
                }
            }
        }
        View::Error => {
            lines.push(format!(
                "Error: {}",
                app.error.as_deref().unwrap_or("unknown worker error")
            ));
        }
    }
    lines.push(String::new());
    lines.push(String::from("q: quit (cancels an active worker)"));
    let widget = Paragraph::new(
        lines
            .into_iter()
            .map(ratatui::text::Line::from)
            .collect::<Vec<_>>(),
    )
    .block(Block::default().title("litefilesync").borders(Borders::ALL));
    frame.render_widget(widget, frame.area());
}
