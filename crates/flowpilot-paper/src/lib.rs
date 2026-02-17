//! Paper trading simulation for flowpilot.
//!
//! This crate provides simulated exchange implementations that mirror live execution
//! paths exactly but do not place real orders. Use paper trading to test strategy
//! configurations and verify behavior before going live.
//!
//! # Main Types
//!
//! - [`PaperExchange`]: Implements [`Exchange`](flowpilot_core::traits::Exchange) with simulated fills
//! - [`fake_exchange`]: CEX simulation with order matching against real price feeds
//! - [`fake_chain`]: Solana transaction simulation (no real RPC calls)
//! - [`simulator`]: Order fill simulation logic
//!
//! # Usage
//!
//! Run flowpilot with `--paper` flag to use paper trading:
//!
//! ```bash
//! cargo run -p flowpilot -- run --paper
//! ```
//!
//! The paper exchange reads real market prices but simulates all order fills locally,
//! allowing you to test strategies with zero financial risk.

#![allow(missing_docs)]

pub mod fake_chain;
pub mod fake_exchange;
pub mod simulator;

pub use fake_exchange::PaperExchange;
