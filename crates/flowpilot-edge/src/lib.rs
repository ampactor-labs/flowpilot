//! Edge trading strategy for Solana micro-capital.
//!
//! A fundamentally different architecture from alpha: on-chain limit orders for
//! exits (Jupiter Trigger API), multi-source signal scoring, triple safety gate,
//! graduated take-profit tiers, and optional copy trading.
//!
//! # Architecture
//!
//! ```text
//! Scanner + CopyTrader ──→ Scorer ──→ Triple Safety Gate ──→ Executor ──→ Trigger Orders (on-chain)
//!   discover tokens        rank        Shield+Audit+Tokensafe  buy token    TP1/TP2/TP3 + stop-loss
//! ```

pub mod config;
pub mod copy_trader;
pub mod executor;
pub mod paper;
pub mod positions;
pub mod safety;
pub mod scanner;
pub mod scoring;
pub mod strategy;
pub mod trigger;
pub mod types;

pub use config::EdgeConfig;
pub use copy_trader::CopyTrader;
pub use executor::EdgeExecutor;
pub use paper::{PaperExecutor, PaperTriggerManager};
pub use positions::EdgePositionManager;
pub use safety::EdgeSafetyGate;
pub use scanner::EdgeScanner;
pub use scoring::score_candidate;
pub use strategy::{EdgeDeps, EdgeStrategy};
pub use trigger::EdgeTriggerManager;
pub use types::*;
