//! Keyboard event handling — maps crossterm key events to TUI actions.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::TuiApp;

/// Actions the TUI can take in response to keyboard input.
pub enum Action {
    /// Exit the TUI.
    Quit,
    /// Redraw needed (state changed).
    Redraw,
    /// No action needed.
    None,
}

/// Map a key event to a TUI action, mutating app state as needed.
pub fn handle_key(key: KeyEvent, app: &mut TuiApp) -> Action {
    // Ctrl-C always quits
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Action::Quit;
    }

    match key.code {
        KeyCode::Char('q') => Action::Quit,

        KeyCode::Up | KeyCode::Char('k') => {
            match app.focus {
                crate::app::PanelFocus::Events => app.scroll_up(),
                crate::app::PanelFocus::Positions => app.select_prev(),
                _ => {}
            }
            Action::Redraw
        }

        KeyCode::Down | KeyCode::Char('j') => {
            match app.focus {
                crate::app::PanelFocus::Events => app.scroll_down(),
                // Position count unknown here — will be capped during render
                crate::app::PanelFocus::Positions => app.select_next(100),
                _ => {}
            }
            Action::Redraw
        }

        KeyCode::Tab => {
            app.cycle_focus();
            Action::Redraw
        }

        KeyCode::Char('p') => {
            // Phase 3: send Pause/Resume command
            Action::None
        }

        _ => Action::None,
    }
}
