//! Solana DEX arbitrage strategy for flowpilot.
//!
//! This crate scans multiple Solana DEXs (Jupiter, Raydium, Orca, Meteora) for price
//! discrepancies and executes atomic arbitrage swaps. Trades are submitted via Jito
//! bundles for MEV protection and atomicity.
//!
//! # Main Types
//!
//! - [`ArbStrategy`]: Implements [`Strategy`](flowpilot_core::traits::Strategy) for arbitrage
//! - [`ArbOpportunity`]: A detected arbitrage opportunity with expected profit
//! - [`dex`]: Unified DEX abstraction layer with adapters for all supported DEXs
//! - [`scanner`]: Continuous DEX price scanning
//! - [`executor`]: Transaction building and Jito submission
//! - [`path`]: Multi-hop path finding for complex arb routes
//!
//! # DEX Module
//!
//! The [`dex`] module provides a unified interface for all DEX interactions:
//!
//! ```rust,ignore
//! use flowpilot_arb::dex::{DexRegistry, DexProtocol, JupiterAdapter, OrcaAdapter};
//!
//! // Create registry and register adapters
//! let mut registry = DexRegistry::new();
//! registry.register(Arc::new(JupiterAdapter::new()));
//! registry.register(Arc::new(OrcaAdapter::new(solana_client.clone())));
//!
//! // Get best quote across all DEXs
//! let best = registry.get_best_quote(&input, &output, amount, None).await?;
//! ```
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_arb::{ArbStrategy, ArbOpportunity};
//!
//! let strategy = ArbStrategy::new(&arb_config, solana_client, jito_client)?;
//! strategy.run(shutdown_rx).await?;
//! ```

#![allow(missing_docs)]

pub mod dex;
pub mod executor;
pub mod jupiter;
pub mod opportunity;
pub mod orca;
pub mod path;
pub mod raydium;
pub mod scanner;

pub use dex::{DexAdapter, DexProtocol, DexQuote, DexRegistry, PoolInfo, PoolState};
pub use executor::{MultiHopTradeResult, TradeResult};
pub use opportunity::{ArbOpportunity, HopLeg, MultiHopCostParams, MultiHopOpportunity};
pub use path::{ArbPath, PathHop, PoolEdge, TokenGraph};
pub use scanner::ArbStrategy;
