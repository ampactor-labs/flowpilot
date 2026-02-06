//! Command handlers for each domain.
//!
//! Each handler trait defines the operations for a specific domain (LP, Grid, Arb, etc.).
//! Implementations connect to the actual crate implementations.

mod arb;
mod grid;
mod lp;
mod risk;
mod status;

// Handler traits
pub use arb::ArbHandler;
pub use grid::GridHandler;
pub use lp::LpHandler;
pub use risk::RiskHandler;
pub use status::StatusHandler;

// Live implementations
pub use arb::{ArbHandlerState, ArbTradeRecord, LiveArbHandler};
pub use grid::{GridHandlerState, LiveGridHandler};
pub use lp::{LiveLpHandler, LpState};
pub use risk::{LiveRiskHandler, RiskHandlerState, SimpleRiskHandler};
pub use status::{LiveStatusHandler, StrategyInfo};

// Mock implementations for testing
#[cfg(test)]
pub use arb::MockArbHandler;
#[cfg(test)]
pub use grid::MockGridHandler;
#[cfg(test)]
pub use lp::MockLpHandler;
#[cfg(test)]
pub use risk::MockRiskHandler;
#[cfg(test)]
pub use status::MockStatusHandler;
