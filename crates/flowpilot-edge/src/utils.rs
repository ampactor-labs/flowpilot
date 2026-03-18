//! Shared utility functions for the edge strategy crate.
//!
//! Consolidates small helpers that were duplicated across multiple modules:
//! `html_escape` (entry_manager, strategy, telegram) and
//! `format_held` (entry_manager, exit_manager, strategy, telegram).

use chrono::Utc;

/// Escape HTML special characters for Telegram HTML parse mode.
pub(crate) fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Format a held-duration from a Unix open timestamp to a human-readable string.
/// e.g. "2h15m" or "37m"
pub(crate) fn format_held(opened_at: i64) -> String {
    let secs = Utc::now().timestamp() - opened_at;
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}m", secs / 60)
    }
}
