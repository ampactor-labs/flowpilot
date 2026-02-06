//! Solana DEX arbitrage strategy for flowpilot.
//!
//! This crate scans multiple Solana DEXs (Jupiter, Raydium, Orca) for price discrepancies
//! and executes atomic arbitrage swaps. Trades are submitted via Jito bundles for
//! MEV protection and atomicity.
//!
//! # Main Types
//!
//! - [`ArbStrategy`]: Implements [`Strategy`](flowpilot_core::traits::Strategy) for arbitrage
//! - [`ArbOpportunity`]: A detected arbitrage opportunity with expected profit
//! - [`scanner`]: Continuous DEX price scanning
//! - [`executor`]: Transaction building and Jito submission
//! - [`jupiter`], [`raydium`], [`orca`]: DEX-specific quote fetching
//! - [`path`]: Multi-hop path finding for complex arb routes
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_arb::{ArbStrategy, ArbOpportunity};
//!
//! let strategy = ArbStrategy::new(&arb_config, solana_client, jito_client)?;
//! strategy.run(shutdown_rx).await?;
//! ```

pub mod executor;
pub mod jupiter;
pub mod opportunity;
pub mod orca;
pub mod path;
pub mod raydium;
pub mod scanner;

pub use opportunity::ArbOpportunity;
pub use scanner::ArbStrategy;
