//! Dollar-Cost Averaging (DCA) strategy for flowpilot.
//!
//! This crate implements a DCA strategy that executes regular purchases at
//! fixed time intervals, spreading investment over time to reduce the impact
//! of volatility on the average purchase price.
//!
//! # Main Types
//!
//! - [`DcaStrategy`]: Implements [`Strategy`](flowpilot_core::traits::Strategy) for DCA trading
//! - [`DcaConfig`]: Configuration parameters (interval, budget, price limits)
//! - [`DcaState`]: Persistent state (purchase history, VWAP, remaining budget)
//! - [`DcaPurchase`]: Record of a single DCA purchase
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_dca::{DcaStrategy, DcaConfig};
//! use rust_decimal_macros::dec;
//!
//! let config = DcaConfig {
//!     enabled: true,
//!     pair: "SOL/USDC".into(),
//!     purchase_amount_usd: dec!(10),
//!     interval_secs: 3600,
//!     total_budget_usd: dec!(1000),
//!     max_price_usd: Some(dec!(200)),
//!     min_price_usd: None,
//!     use_jito: false,
//!     jito_tip_lamports: 10_000,
//! };
//! ```

#![allow(missing_docs)]

pub mod config;
pub mod state;
pub mod strategy;

pub use config::DcaConfig;
pub use state::{DcaPurchase, DcaState};
pub use strategy::DcaStrategy;
