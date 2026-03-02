//! Grid trading strategy for flowpilot.
//!
//! This crate implements a grid trading strategy that places layered limit orders
//! across a price range on centralized exchanges. When price oscillates within the
//! range, the strategy captures the spread between grid levels as profit.
//!
//! # Main Types
//!
//! - [`GridStrategy`]: Implements [`Strategy`](flowpilot_core::traits::Strategy) for grid trading
//! - [`GridLevel`]: A single price level in the grid
//! - [`GridState`]: Persistent state (filled levels, active orders)
//! - [`calculate_grid_levels`]: Generate arithmetic or geometric grid levels
//! - [`backtest`]: Historical backtesting against price CSV files
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_grid::{GridStrategy, calculate_grid_levels};
//! use rust_decimal_macros::dec;
//!
//! let levels = calculate_grid_levels(
//!     dec!(48000),  // lower price
//!     dec!(52000),  // upper price
//!     20,           // grid count
//!     "arithmetic", // grid type
//! );
//! ```

#![allow(missing_docs)]

/// Backtesting for grid trading strategy.
pub mod backtest;
/// Grid level calculations and state.
pub mod grid;
/// Grid trading state management.
pub mod state;
/// Grid strategy implementation.
pub mod strategy;

pub use grid::{GridLevel, calculate_grid_levels};
pub use state::GridState;
pub use strategy::GridStrategy;
