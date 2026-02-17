//! Core types, traits, and error definitions for the flowpilot trading platform.
//!
//! This crate is the foundation of the flowpilot workspace. All other crates depend on it
//! for shared abstractions. It contains no business logic, only definitions.
//!
//! # Main Components
//!
//! - [`traits`]: Core trait definitions ([`Exchange`](traits::Exchange), [`Strategy`](traits::Strategy),
//!   [`RiskGate`](traits::RiskGate), [`Notifier`](traits::Notifier))
//! - [`types`]: Shared data types ([`Order`], [`Trade`], [`TradePair`], [`Portfolio`], etc.)
//! - [`error`]: The [`FlowpilotError`] enum used throughout the codebase
//! - [`config`]: Configuration structs parsed from TOML files
//! - [`decimal`]: Decimal math utilities (always use `rust_decimal::Decimal` for money)
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_core::{TradePair, OrderSide, NewOrder};
//! use rust_decimal_macros::dec;
//!
//! let pair = TradePair::new("BTC", "USDT");
//! let order = NewOrder {
//!     pair,
//!     side: OrderSide::Buy,
//!     order_type: flowpilot_core::OrderType::Limit,
//!     price: Some(dec!(50000)),
//!     quantity: dec!(0.001),
//!     client_order_id: "my-order-1".into(),
//! };
//! ```

pub mod config;
/// Decimal math utilities and conversions.
pub mod decimal;
pub mod error;
pub mod modifiers;
pub mod traits;
pub mod types;

pub use error::FlowpilotError;
pub use modifiers::{
    AutoRebalanceModifier, ComposedStrategy, TimePauseModifier, TrailingStopModifier,
};
pub use traits::{ModifierAction, ModifierState, StrategyModifier};
pub use types::*;
