//! Edge trading strategy for Solana micro-capital.
//!
//! A fundamentally different architecture from alpha: on-chain limit orders for
//! exits (Jupiter Trigger API), multi-source signal scoring, safety gate,
//! graduated take-profit tiers, and optional copy trading.
//!
//! # Architecture
//!
//! ```text
//! Scanner + CopyTrader ──→ Intel ──→ Scorer ──→ Safety Gate ──→ Executor ──→ Trigger Orders (on-chain)
//!   discover tokens        enrich    rank       Shield+Audit    buy token    TP1/TP2/TP3 + stop-loss
//! ```

pub mod analytics;
pub mod config;
pub mod copy_trader;
pub mod curve_tracker;
pub mod dev_intel;
pub mod entry_manager;
pub mod executor;
pub mod exit_manager;
pub mod helius_stream;
pub mod holder_intel;
pub mod intel;
pub mod jito;
pub mod paper;
pub mod positions;
pub mod pumpfun_stream;
pub mod pumpfun_trader;
pub mod safety;
pub mod scanner;
pub mod scoring;
pub mod solana_tracker;
pub mod strategy;
pub mod telegram;
#[cfg(test)]
pub(crate) mod test_helpers;
pub mod trigger;
pub mod types;
pub(crate) mod utils;
pub mod wallet_discovery;
pub mod wallet_perf;
pub mod wave;

pub use config::EdgeConfig;
pub use copy_trader::CopyTrader;
pub use executor::EdgeExecutor;
pub use intel::IntelReport;
pub use paper::{PaperExecutor, PaperTriggerManager};
pub use positions::EdgePositionManager;
pub use safety::EdgeSafetyGate;
pub use scanner::EdgeScanner;
pub use scoring::{score_candidate, score_candidate_with_overrides, score_pumpfun_candidate};
pub use solana_tracker::SolanaTrackerClient;
pub use strategy::{EdgeDeps, EdgeStrategy};
pub use trigger::EdgeTriggerManager;
pub use types::*;
