//! TUI application state — scroll positions, selection, event buffer.

use std::collections::VecDeque;

use flowpilot_edge::types::TuiEvent;

/// Maximum number of events retained in the event buffer.
const MAX_EVENTS: usize = 200;

/// Application state for the TUI (not strategy state — that comes via `TuiState`).
pub struct TuiApp {
    /// Scrollable event log buffer (newest at back).
    pub events: VecDeque<TuiEvent>,
    /// Event log scroll offset (0 = bottom/newest).
    pub event_scroll: u16,
    /// Currently selected position index in the positions table.
    pub selected_position: Option<usize>,
    /// Which panel has focus (for scroll/selection routing).
    pub focus: PanelFocus,
    /// Whether the quit confirmation dialog is showing.
    #[allow(dead_code)] // used when quit-confirm UI is wired
    pub quit_confirm: bool,
}

/// Which panel currently has keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelFocus {
    /// Positions table.
    Positions,
    /// Event log.
    Events,
    /// Rejections feed.
    Rejections,
}

impl TuiApp {
    /// Create a new TUI app with default state.
    pub fn new() -> Self {
        Self {
            events: VecDeque::with_capacity(MAX_EVENTS),
            event_scroll: 0,
            selected_position: None,
            focus: PanelFocus::Events,
            quit_confirm: false,
        }
    }

    /// Push an event into the buffer, evicting oldest if at capacity.
    pub fn push_event(&mut self, event: TuiEvent) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// Scroll the event log up (toward older events).
    pub fn scroll_up(&mut self) {
        if (self.event_scroll as usize) < self.events.len().saturating_sub(1) {
            self.event_scroll += 1;
        }
    }

    /// Scroll the event log down (toward newer events).
    pub fn scroll_down(&mut self) {
        self.event_scroll = self.event_scroll.saturating_sub(1);
    }

    /// Cycle focus to the next panel.
    pub fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            PanelFocus::Positions => PanelFocus::Events,
            PanelFocus::Events => PanelFocus::Rejections,
            PanelFocus::Rejections => PanelFocus::Positions,
        };
    }

    /// Select next position in table.
    pub fn select_next(&mut self, max: usize) {
        if max == 0 {
            self.selected_position = None;
            return;
        }
        self.selected_position = Some(match self.selected_position {
            Some(i) => (i + 1).min(max - 1),
            None => 0,
        });
    }

    /// Select previous position in table.
    pub fn select_prev(&mut self) {
        self.selected_position = self.selected_position.map(|i| i.saturating_sub(1));
    }
}
