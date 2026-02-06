//! IL Alert System - monitors positions and sends alerts when IL thresholds are breached.
//!
//! Integrates with the existing flowpilot-notify Telegram notifier.
//!
//! # Module Structure
//!
//! - `config` - Configuration types for alerts and auto-exit
//! - `types` - Alert types and data structures
//! - `state` - State tracking for cooldowns and pending confirmations
//! - `format` - Formatting functions for human-readable messages
//! - `rebalance` - Rebalance notification types
//! - `monitors` - IL alert monitors with optional auto-exit

mod config;
mod format;
mod monitors;
mod rebalance;
mod state;
mod types;

// Re-export all public types for backwards compatibility
pub use config::{AutoExitConfig, AutoExitError, ILAlertConfig};
pub use format::{
    format_il_alert_message, format_portfolio_summary, format_rebalance_notification,
    format_rebalance_preview, truncate_id,
};
pub use monitors::{ILAlertMonitor, ILAutoExitMonitor};
pub use rebalance::{RebalanceNotification, RebalanceReason, RebalanceStatus};
pub use state::AutoExitState;
pub use types::{
    AlertState, AutoExitDecision, AutoExitReason, AutoExitResult, ILAlert, ILAlertType,
    PendingAutoExit,
};
