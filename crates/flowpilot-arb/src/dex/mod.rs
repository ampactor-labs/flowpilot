//! Unified DEX abstraction layer for Solana arbitrage.
//!
//! This module provides a unified interface for interacting with multiple Solana DEXs.
//! All DEX-specific implementations implement the [`DexAdapter`] trait, allowing
//! them to be used interchangeably for quoting, swapping, and pool discovery.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────┐
//! │                      DexRegistry                            │
//! │  ┌─────────────┬─────────────┬─────────────┬─────────────┐  │
//! │  │ Jupiter     │ Orca        │ Raydium     │ Meteora     │  │
//! │  │ Adapter     │ Adapter     │ Adapter     │ Adapter     │  │
//! │  └──────┬──────┴──────┬──────┴──────┬──────┴──────┬──────┘  │
//! └─────────┼─────────────┼─────────────┼─────────────┼─────────┘
//!           │             │             │             │
//!           ▼             ▼             ▼             ▼
//!     Jupiter API   Orca Whirlpool   Raydium AMM   Meteora DLMM
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use flowpilot_arb::dex::{DexRegistry, DexProtocol};
//!
//! // Create registry and register adapters
//! let mut registry = DexRegistry::new();
//! registry.register(Box::new(JupiterAdapter::new()));
//! registry.register(Box::new(OrcaAdapter::new(solana_client.clone())));
//!
//! // Get quotes from all registered DEXs
//! let quotes = registry.get_all_quotes(&input, &output, amount, None).await;
//!
//! // Find the best quote
//! if let Some(best) = registry.get_best_quote(&input, &output, amount, None).await? {
//!     println!("Best price from {:?}: {}", best.protocol, best.out_amount);
//! }
//! ```

mod adapter;
mod jupiter_adapter;
mod meteora;
mod orca_adapter;
mod raydium_adapter;
mod registry;

pub use adapter::{DexAdapter, DexProtocol, DexQuote, PoolInfo, PoolState};
pub use jupiter_adapter::JupiterAdapter;
pub use meteora::MeteoraAdapter;
pub use orca_adapter::OrcaAdapter;
pub use raydium_adapter::RaydiumAdapter;
pub use registry::DexRegistry;
