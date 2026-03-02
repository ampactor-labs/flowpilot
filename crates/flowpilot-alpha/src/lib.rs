//! Signal-driven micro-capital trading strategy for Solana.
//!
//! Combines token discovery (Jupiter Token API + DexScreener), safety filtering
//! (Tokensafe), and swap execution (Jupiter Ultra API) into an automated
//! momentum trading strategy designed for small portfolios ($20+).
//!
//! # Architecture
//!
//! ```text
//! Scanner (Jupiter/DexScreener) ──→ Safety Gate (Tokensafe) ──→ Strategy ──→ Executor (Jupiter Ultra)
//!         discover tokens              filter rugs              decide        swap on-chain
//! ```

pub mod config;
pub mod executor;
pub mod positions;
pub mod safety;
pub mod scanner;
pub mod strategy;
pub mod types;

pub use config::AlphaConfig;
pub use executor::JupiterUltraExecutor;
pub use positions::PositionManager;
pub use safety::TokensafeClient;
pub use scanner::AlphaScanner;
pub use strategy::AlphaStrategy;
pub use types::*;
