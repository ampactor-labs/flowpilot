//! Delta-neutral funding-rate arbitrage strategy for flowpilot.
//!
//! This crate captures perpetual-futures funding-rate payments while remaining
//! delta-neutral by pairing a spot leg against an opposite-side perp leg of
//! equal notional. The strategy is explicitly designed for small seed capital
//! ($50–$200) where directional strategies are dominated by fees and slippage.
//!
//! See `docs/STRATEGY_REVIEW.md` §4 for the design rationale and expected
//! economics.
//!
//! # Components
//!
//! - [`FundingArbConfig`]: TOML-deserialised configuration with `validate()`.
//! - [`FundingArbState`]: Persistent state (legs, cumulative funding, intervals).
//! - [`FundingArbStrategy`]: Implements [`flowpilot_core::traits::Strategy`].
//! - [`FundingRateSource`]: Trait object injected so the strategy does not
//!   depend on any particular perp venue. A real implementation (Drift,
//!   Hyperliquid, …) should live in a separate adapter crate.
//!
//! # Status
//!
//! Paper-mode only until a real `FundingRateSource` and perp execution path
//! are wired in. The strategy logic, state management, and safety gates are
//! exchange-agnostic and can be validated with a mock source.

#![allow(missing_docs)]

pub mod config;
pub mod source;
pub mod state;
pub mod strategy;

pub use config::FundingArbConfig;
pub use source::{FundingRateSource, FundingRateSnapshot, StaticFundingRateSource};
pub use state::{FundingArbState, FundingPayment, LegSnapshot};
pub use strategy::FundingArbStrategy;
