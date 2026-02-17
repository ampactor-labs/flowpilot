//! Profit and loss tracking for flowpilot.
//!
//! This crate tracks realized and unrealized P&L across all strategies, persists trade
//! history to SQLite, and generates daily reports. It maintains running totals for
//! fees, win/loss counts, and portfolio value over time.
//!
//! # Main Modules
//!
//! - [`tracker`]: Real-time P&L accumulator per strategy
//! - [`persistence`]: SQLite storage for trade history and daily snapshots
//! - [`report`]: Daily report generation for Telegram notifications
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_pnl::tracker::PnlTracker;
//!
//! let mut tracker = PnlTracker::new();
//! tracker.record_trade(&trade);
//! let summary = tracker.daily_summary();
//! ```

#![allow(missing_docs)]

pub mod persistence;
pub mod report;
pub mod tracker;
