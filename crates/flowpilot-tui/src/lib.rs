//! TUI dashboard for the edge trading strategy.
//!
//! Provides a real-time terminal dashboard as an alternative to log tailing.
//! Renders portfolio status, open positions, event log, and rejection feed
//! using ratatui + crossterm.

mod app;
mod input;
mod ui;

use flowpilot_edge::types::{EdgeCommand, TuiEvent, TuiState};
use tokio::sync::{mpsc, watch};

/// Run the TUI dashboard event loop.
///
/// This is an async function that drives the ratatui rendering loop.
/// It reads strategy state from a `watch` channel, drains structured events
/// from an `mpsc` channel, and sends commands back via the `EdgeCommand` sender.
///
/// # Arguments
///
/// * `state_rx` — Latest strategy state snapshot (published every tick)
/// * `event_rx` — Structured event stream (entries, exits, graduations, etc.)
/// * `command_tx` — Command sender shared with Telegram bot
/// * `shutdown_rx` — Shutdown signal from orchestrator
pub async fn run_tui(
    state_rx: watch::Receiver<TuiState>,
    event_rx: mpsc::Receiver<TuiEvent>,
    command_tx: mpsc::UnboundedSender<EdgeCommand>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // Initialize terminal
    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    crossterm::execute!(
        stdout,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture
    )?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;

    let result = run_event_loop(
        &mut terminal,
        state_rx,
        event_rx,
        command_tx,
        &mut shutdown_rx,
    )
    .await;

    // Restore terminal
    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    result
}

/// Inner event loop — separated for clean terminal restore on error.
async fn run_event_loop(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    mut state_rx: watch::Receiver<TuiState>,
    mut event_rx: mpsc::Receiver<TuiEvent>,
    _command_tx: mpsc::UnboundedSender<EdgeCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> anyhow::Result<()> {
    use crossterm::event::Event;

    let mut app = app::TuiApp::new();

    // Initial render
    let state = state_rx.borrow().clone();
    terminal.draw(|f| ui::draw(f, &state, &app))?;

    loop {
        // Use manual polling instead of tokio::select! to work with EventStream
        tokio::select! {
            // Shutdown signal
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }

            // Strategy state updated
            _ = state_rx.changed() => {
                let state = state_rx.borrow().clone();
                terminal.draw(|f| ui::draw(f, &state, &app))?;
            }

            // TUI events from strategy
            event = event_rx.recv() => {
                if let Some(tui_event) = event {
                    app.push_event(tui_event);
                    let state = state_rx.borrow().clone();
                    terminal.draw(|f| ui::draw(f, &state, &app))?;
                }
            }

            // Terminal input events
            _ = tokio::time::sleep(std::time::Duration::from_millis(33)) => {
                // Poll crossterm events non-blocking
                while crossterm::event::poll(std::time::Duration::ZERO)? {
                    if let Event::Key(key) = crossterm::event::read()? {
                        match input::handle_key(key, &mut app) {
                            input::Action::Quit => return Ok(()),
                            input::Action::Redraw => {
                                let state = state_rx.borrow().clone();
                                terminal.draw(|f| ui::draw(f, &state, &app))?;
                            }
                            input::Action::None => {}
                        }
                    }
                }

                // Periodic redraw (~30fps)
                let state = state_rx.borrow().clone();
                terminal.draw(|f| ui::draw(f, &state, &app))?;
            }
        }
    }

    Ok(())
}
