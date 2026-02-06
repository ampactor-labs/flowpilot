//! Command definitions for the flowpilot API.
//!
//! Commands are the input to the CommandBus. Each command variant represents
//! a distinct operation that can be performed through CLI, Telegram, or Web interfaces.
//!
//! ## Command Categories
//!
//! - **Status**: General system status queries
//! - **LP**: Liquidity provider position management
//! - **Grid**: Grid trading strategy control
//! - **Arb**: Arbitrage strategy control
//! - **Risk**: Risk management queries

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Commands that can be executed via the CommandBus.
///
/// Each command variant maps to a specific operation. Commands are designed to be
/// serializable for transport over various interfaces (HTTP, Telegram, WebSocket).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    // ─────────────────────────────────────────────────────────────────────────
    // Status Commands
    // ─────────────────────────────────────────────────────────────────────────
    /// Get overall system status including all strategies.
    GetStatus,

    /// Get portfolio summary with balances and P&L.
    GetPortfolioSummary,

    // ─────────────────────────────────────────────────────────────────────────
    // LP Commands
    // ─────────────────────────────────────────────────────────────────────────
    /// Get LP portfolio status overview.
    LpStatus,

    /// Get detailed information about a specific LP position.
    LpPosition {
        /// Position ID (on-chain address or NFT mint).
        position_id: String,
    },

    /// List all tracked LP positions.
    LpPositions,

    /// List all tracked LP pools.
    LpPools,

    /// Open a new LP position.
    LpOpen {
        /// Pool address to open position in.
        pool_address: String,
        /// Amount of token A to deposit.
        amount_a: Decimal,
        /// Amount of token B to deposit.
        amount_b: Decimal,
        /// Lower price bound for the position.
        price_lower: Decimal,
        /// Upper price bound for the position.
        price_upper: Decimal,
        /// Maximum slippage in basis points.
        #[serde(default = "default_slippage_bps")]
        slippage_bps: u32,
    },

    /// Close an existing LP position.
    LpClose {
        /// Position ID to close.
        position_id: String,
        /// Maximum slippage in basis points.
        #[serde(default = "default_slippage_bps")]
        slippage_bps: u32,
    },

    /// Collect fees from an LP position.
    LpCollectFees {
        /// Position ID to collect fees from.
        position_id: String,
    },

    /// Collect fees from all LP positions.
    LpCollectAllFees,

    /// Rebalance an LP position to a new price range.
    LpRebalance {
        /// Position ID to rebalance.
        position_id: String,
        /// New lower price bound.
        new_price_lower: Decimal,
        /// New upper price bound.
        new_price_upper: Decimal,
        /// Maximum slippage in basis points.
        #[serde(default = "default_slippage_bps")]
        slippage_bps: u32,
    },

    /// Toggle auto-rebalance for a position.
    LpAutoRebalance {
        /// Position ID.
        position_id: String,
        /// Enable or disable auto-rebalance.
        enabled: bool,
    },

    /// Toggle auto-exit on IL threshold for a position.
    LpAutoExit {
        /// Position ID.
        position_id: String,
        /// Enable or disable auto-exit.
        enabled: bool,
        /// IL threshold percentage to trigger exit (e.g., 5.0 for 5%).
        threshold_pct: Option<Decimal>,
    },

    // ─────────────────────────────────────────────────────────────────────────
    // Grid Commands
    // ─────────────────────────────────────────────────────────────────────────
    /// Get grid strategy status.
    GridStatus,

    /// Start the grid strategy.
    GridStart,

    /// Stop the grid strategy.
    GridStop,

    /// Get detailed grid level information.
    GridLevels,

    /// Update grid parameters (requires strategy restart).
    GridUpdate {
        /// New lower price bound.
        lower_price: Option<Decimal>,
        /// New upper price bound.
        upper_price: Option<Decimal>,
        /// New grid count.
        grid_count: Option<u32>,
        /// New total investment amount.
        investment: Option<Decimal>,
    },

    // ─────────────────────────────────────────────────────────────────────────
    // Arb Commands
    // ─────────────────────────────────────────────────────────────────────────
    /// Get arbitrage strategy status.
    ArbStatus,

    /// Start the arbitrage strategy.
    ArbStart,

    /// Stop the arbitrage strategy.
    ArbStop,

    /// Get current arbitrage opportunities.
    ArbGetOpportunities,

    /// Get arbitrage execution history.
    ArbHistory {
        /// Maximum number of entries to return.
        #[serde(default = "default_history_limit")]
        limit: u32,
    },

    // ─────────────────────────────────────────────────────────────────────────
    // Strategy Commands (generic)
    // ─────────────────────────────────────────────────────────────────────────
    /// Start a specific strategy by name.
    StartStrategy {
        /// Strategy name: "grid", "arb", "lp", or "all".
        strategy: String,
    },

    /// Stop a specific strategy by name.
    StopStrategy {
        /// Strategy name: "grid", "arb", "lp", or "all".
        strategy: String,
    },

    // ─────────────────────────────────────────────────────────────────────────
    // Risk Commands
    // ─────────────────────────────────────────────────────────────────────────
    /// Get current risk status.
    GetRiskStatus,

    /// Reset daily risk counters (manual override).
    ResetRiskCounters,

    /// Trigger circuit breaker manually.
    TriggerCircuitBreaker {
        /// Reason for manual trigger.
        reason: String,
    },

    /// Reset circuit breaker (requires confirmation).
    ResetCircuitBreaker,
}

fn default_slippage_bps() -> u32 {
    50 // 0.5%
}

fn default_history_limit() -> u32 {
    50
}

impl Command {
    /// Returns the command category for logging/metrics.
    pub fn category(&self) -> &'static str {
        match self {
            Command::GetStatus | Command::GetPortfolioSummary => "status",
            Command::LpStatus
            | Command::LpPosition { .. }
            | Command::LpPositions
            | Command::LpPools
            | Command::LpOpen { .. }
            | Command::LpClose { .. }
            | Command::LpCollectFees { .. }
            | Command::LpCollectAllFees
            | Command::LpRebalance { .. }
            | Command::LpAutoRebalance { .. }
            | Command::LpAutoExit { .. } => "lp",
            Command::GridStatus
            | Command::GridStart
            | Command::GridStop
            | Command::GridLevels
            | Command::GridUpdate { .. } => "grid",
            Command::ArbStatus
            | Command::ArbStart
            | Command::ArbStop
            | Command::ArbGetOpportunities
            | Command::ArbHistory { .. } => "arb",
            Command::StartStrategy { .. } | Command::StopStrategy { .. } => "strategy",
            Command::GetRiskStatus
            | Command::ResetRiskCounters
            | Command::TriggerCircuitBreaker { .. }
            | Command::ResetCircuitBreaker => "risk",
        }
    }

    /// Returns true if this command modifies state (vs read-only query).
    pub fn is_mutating(&self) -> bool {
        match self {
            Command::GetStatus
            | Command::GetPortfolioSummary
            | Command::LpStatus
            | Command::LpPosition { .. }
            | Command::LpPositions
            | Command::LpPools
            | Command::GridStatus
            | Command::GridLevels
            | Command::ArbStatus
            | Command::ArbGetOpportunities
            | Command::ArbHistory { .. }
            | Command::GetRiskStatus => false,

            Command::LpOpen { .. }
            | Command::LpClose { .. }
            | Command::LpCollectFees { .. }
            | Command::LpCollectAllFees
            | Command::LpRebalance { .. }
            | Command::LpAutoRebalance { .. }
            | Command::LpAutoExit { .. }
            | Command::GridStart
            | Command::GridStop
            | Command::GridUpdate { .. }
            | Command::ArbStart
            | Command::ArbStop
            | Command::StartStrategy { .. }
            | Command::StopStrategy { .. }
            | Command::ResetRiskCounters
            | Command::TriggerCircuitBreaker { .. }
            | Command::ResetCircuitBreaker => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_command_category() {
        assert_eq!(Command::GetStatus.category(), "status");
        assert_eq!(Command::LpStatus.category(), "lp");
        assert_eq!(Command::GridStart.category(), "grid");
        assert_eq!(Command::ArbStatus.category(), "arb");
        assert_eq!(Command::GetRiskStatus.category(), "risk");
    }

    #[test]
    fn test_command_is_mutating() {
        assert!(!Command::GetStatus.is_mutating());
        assert!(!Command::LpStatus.is_mutating());
        assert!(Command::GridStart.is_mutating());
        assert!(
            Command::LpClose {
                position_id: "x".into(),
                slippage_bps: 50
            }
            .is_mutating()
        );
    }

    #[test]
    fn test_command_serialization() {
        let cmd = Command::LpOpen {
            pool_address: "pool123".into(),
            amount_a: dec!(10),
            amount_b: dec!(1500),
            price_lower: dec!(100),
            price_upper: dec!(200),
            slippage_bps: 50,
        };

        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("lp_open"));
        assert!(json.contains("pool123"));

        let parsed: Command = serde_json::from_str(&json).unwrap();
        match parsed {
            Command::LpOpen { pool_address, .. } => assert_eq!(pool_address, "pool123"),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn test_command_deserialization_with_defaults() {
        let json = r#"{"type":"lp_open","pool_address":"pool123","amount_a":"10","amount_b":"1500","price_lower":"100","price_upper":"200"}"#;
        let cmd: Command = serde_json::from_str(json).unwrap();
        match cmd {
            Command::LpOpen { slippage_bps, .. } => assert_eq!(slippage_bps, 50),
            _ => panic!("wrong variant"),
        }
    }
}
