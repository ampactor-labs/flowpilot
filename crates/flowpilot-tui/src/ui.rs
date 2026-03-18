//! Top-level render dispatch — splits terminal into panels and delegates.

mod events;
mod portfolio;
mod positions;
mod rejections;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};

use crate::app::TuiApp;
use flowpilot_edge::types::TuiState;

/// Draw the full TUI layout.
///
/// Adaptive layout based on terminal size:
/// - Full (>=120 cols, >=40 rows): portfolio bar + split body + rejections
/// - Compact (<120 cols or <40 rows): portfolio bar + stacked positions/events
pub fn draw(f: &mut Frame, state: &TuiState, app: &TuiApp) {
    let size = f.area();
    let full_layout = size.width >= 120 && size.height >= 40;

    if full_layout {
        draw_full(f, state, app);
    } else {
        draw_compact(f, state, app);
    }
}

/// Full layout: portfolio (3 rows) + body (split horizontally) + rejections (5 rows).
fn draw_full(f: &mut Frame, state: &TuiState, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // portfolio bar
            Constraint::Min(10),   // body (positions + events)
            Constraint::Length(5), // rejections
        ])
        .split(f.area());

    portfolio::render(f, chunks[0], state);

    // Body: positions (40%) | events (60%)
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(chunks[1]);

    positions::render(f, body[0], state, app);
    events::render(f, body[1], state, app);
    rejections::render(f, chunks[2], state);
}

/// Compact layout: portfolio (3 rows) + positions (top half) + events (bottom half).
fn draw_compact(f: &mut Frame, state: &TuiState, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),      // portfolio bar
            Constraint::Percentage(45), // positions
            Constraint::Percentage(55), // events
        ])
        .split(f.area());

    portfolio::render(f, chunks[0], state);
    positions::render(f, chunks[1], state, app);
    events::render(f, chunks[2], state, app);
}
