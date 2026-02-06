//! Notification services for flowpilot.
//!
//! This crate implements the [`Notifier`](flowpilot_core::traits::Notifier) trait for
//! sending alerts, trade notifications, and daily P&L reports via Telegram. It handles
//! message formatting, rate limiting, and retry logic.
//!
//! # Main Modules
//!
//! - [`telegram`]: Telegram bot API client and message sender
//! - [`alert`]: Alert formatting and severity levels
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_notify::telegram::TelegramNotifier;
//! use flowpilot_core::{traits::Notifier, types::Alert};
//!
//! let notifier = TelegramNotifier::new(&telegram_config)?;
//! notifier.send_alert(Alert::info("Grid", "Order filled")).await?;
//! ```

pub mod alert;
pub mod telegram;
