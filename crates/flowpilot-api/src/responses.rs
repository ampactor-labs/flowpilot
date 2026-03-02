//! Response types for the flowpilot API.
//!
//! Each command returns a [`ResponseData`] variant containing the relevant data.
//! Responses are designed to be serializable for transport over HTTP, WebSocket, and Telegram.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use flowpilot_core::types::StrategyState;

/// Response from executing a command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResponse {
    /// Whether the command succeeded.
    pub success: bool,
    /// Human-readable message.
    pub message: String,
    /// Response data (if successful).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<ResponseData>,
    /// Error details (if failed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CommandResponse {
    pub fn success(message: impl Into<String>, data: ResponseData) -> Self {
        Self {
            success: true,
            message: message.into(),
            data: Some(data),
            error: None,
        }
    }

    pub fn success_message(message: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
            data: None,
            error: None,
        }
    }

    pub fn error(message: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
            data: None,
            error: Some(error.into()),
        }
    }
}

/// Response data variants for different command types.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseData {
    // ─────────────────────────────────────────────────────────────────────────
    // Status Responses
    // ─────────────────────────────────────────────────────────────────────────
    /// Overall system status.
    SystemStatus(SystemStatusData),

    /// Portfolio summary.
    PortfolioSummary(PortfolioSummaryData),

    // ─────────────────────────────────────────────────────────────────────────
    // LP Responses
    // ─────────────────────────────────────────────────────────────────────────
    /// LP portfolio status.
    LpStatus(LpStatusData),

    /// Single LP position details.
    LpPosition(LpPositionData),

    /// List of LP positions.
    LpPositions(LpPositionsData),

    /// List of LP pools.
    LpPools(LpPoolsData),

    /// LP position opened.
    LpOpened(LpOpenedData),

    /// LP position closed.
    LpClosed(LpClosedData),

    /// Fees collected from position.
    LpFeesCollected(LpFeesCollectedData),

    /// LP position rebalanced.
    LpRebalanced(LpRebalancedData),

    /// Auto setting toggled.
    LpAutoToggled(LpAutoToggledData),

    // ─────────────────────────────────────────────────────────────────────────
    // Grid Responses
    // ─────────────────────────────────────────────────────────────────────────
    /// Grid strategy status.
    GridStatus(GridStatusData),

    /// Grid levels detail.
    GridLevels(GridLevelsData),

    /// Grid started/stopped.
    GridStateChanged(GridStateChangedData),

    /// Grid parameters updated.
    GridUpdated(GridUpdatedData),

    // ─────────────────────────────────────────────────────────────────────────
    // Arb Responses
    // ─────────────────────────────────────────────────────────────────────────
    /// Arbitrage strategy status.
    ArbStatus(ArbStatusData),

    /// Current arbitrage opportunities.
    ArbOpportunities(ArbOpportunitiesData),

    /// Arbitrage execution history.
    ArbHistory(ArbHistoryData),

    /// Arb started/stopped.
    ArbStateChanged(ArbStateChangedData),

    // ─────────────────────────────────────────────────────────────────────────
    // Risk Responses
    // ─────────────────────────────────────────────────────────────────────────
    /// Risk status overview.
    RiskStatus(RiskStatusData),

    /// Risk counters reset.
    RiskCountersReset,

    /// Circuit breaker triggered.
    CircuitBreakerTriggered(CircuitBreakerData),

    /// Circuit breaker reset.
    CircuitBreakerReset,

    // ─────────────────────────────────────────────────────────────────────────
    // Strategy Responses
    // ─────────────────────────────────────────────────────────────────────────
    /// Strategy started.
    StrategyStarted(StrategyChangedData),

    /// Strategy stopped.
    StrategyStopped(StrategyChangedData),
}

// ═══════════════════════════════════════════════════════════════════════════════
// Status Data Types
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStatusData {
    pub uptime_secs: u64,
    pub strategies: Vec<StrategyStatusData>,
    pub circuit_breaker_active: bool,
    pub last_trade_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyStatusData {
    pub name: String,
    pub state: StrategyState,
    pub realized_pnl: Decimal,
    pub trade_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortfolioSummaryData {
    pub total_value_usd: Decimal,
    pub realized_pnl: Decimal,
    pub unrealized_pnl: Decimal,
    pub current_drawdown_pct: Decimal,
    pub max_drawdown_pct: Decimal,
    pub balances: Vec<BalanceData>,
    pub open_orders_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceData {
    pub asset: String,
    pub free: Decimal,
    pub locked: Decimal,
}

// ═══════════════════════════════════════════════════════════════════════════════
// LP Data Types
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpStatusData {
    pub total_value_usd: Decimal,
    pub total_fees_earned: Decimal,
    pub total_il: Decimal,
    pub total_il_pct: Decimal,
    pub position_count: u32,
    pub in_range_count: u32,
    pub out_of_range_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpPositionData {
    pub position_id: String,
    pub pool_address: String,
    pub protocol: String,
    pub token_a: String,
    pub token_b: String,
    pub amount_a: Decimal,
    pub amount_b: Decimal,
    pub price_lower: Decimal,
    pub price_upper: Decimal,
    pub current_price: Decimal,
    pub in_range: bool,
    pub value_usd: Decimal,
    pub fees_earned: Decimal,
    pub il: Decimal,
    pub il_pct: Decimal,
    pub auto_rebalance: bool,
    pub auto_exit: bool,
    pub auto_exit_threshold_pct: Option<Decimal>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpPositionsData {
    pub positions: Vec<LpPositionSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpPositionSummary {
    pub position_id: String,
    pub pool: String,
    pub protocol: String,
    pub value_usd: Decimal,
    pub il_pct: Decimal,
    pub in_range: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpPoolsData {
    pub pools: Vec<LpPoolData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpPoolData {
    pub address: String,
    pub protocol: String,
    pub token_a: String,
    pub token_b: String,
    pub fee_tier: Decimal,
    pub tvl_usd: Decimal,
    pub volume_24h_usd: Decimal,
    pub current_price: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpOpenedData {
    pub position_id: String,
    pub pool_address: String,
    pub amount_a: Decimal,
    pub amount_b: Decimal,
    pub price_lower: Decimal,
    pub price_upper: Decimal,
    pub tx_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpClosedData {
    pub position_id: String,
    pub amount_a_received: Decimal,
    pub amount_b_received: Decimal,
    pub fees_collected: Decimal,
    pub final_il: Decimal,
    pub tx_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpFeesCollectedData {
    pub position_id: String,
    pub fee_a: Decimal,
    pub fee_b: Decimal,
    pub total_usd: Decimal,
    pub tx_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpRebalancedData {
    pub position_id: String,
    pub old_price_lower: Decimal,
    pub old_price_upper: Decimal,
    pub new_price_lower: Decimal,
    pub new_price_upper: Decimal,
    pub tx_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpAutoToggledData {
    pub position_id: String,
    pub setting: String,
    pub enabled: bool,
    pub threshold_pct: Option<Decimal>,
}

// ═══════════════════════════════════════════════════════════════════════════════
// Grid Data Types
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridStatusData {
    pub state: StrategyState,
    pub pair: String,
    pub lower_price: Decimal,
    pub upper_price: Decimal,
    pub grid_count: u32,
    pub active_orders: u32,
    pub realized_pnl: Decimal,
    pub total_trades: u32,
    pub current_price: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridLevelsData {
    pub levels: Vec<GridLevelData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridLevelData {
    pub index: u32,
    pub price: Decimal,
    pub side: String,
    pub status: String,
    pub order_id: Option<String>,
    pub filled_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridStateChangedData {
    pub new_state: StrategyState,
    pub active_orders: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridUpdatedData {
    pub lower_price: Decimal,
    pub upper_price: Decimal,
    pub grid_count: u32,
    pub requires_restart: bool,
}

// ═══════════════════════════════════════════════════════════════════════════════
// Arb Data Types
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbStatusData {
    pub state: StrategyState,
    pub opportunities_scanned: u64,
    pub trades_executed: u64,
    pub realized_pnl: Decimal,
    pub last_opportunity_at: Option<DateTime<Utc>>,
    pub last_trade_at: Option<DateTime<Utc>>,
    pub scanning_pairs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbOpportunitiesData {
    pub opportunities: Vec<ArbOpportunityData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbOpportunityData {
    pub id: String,
    pub token_in: String,
    pub token_out: String,
    pub path: Vec<String>,
    pub input_amount: Decimal,
    pub expected_output: Decimal,
    pub profit_bps: Decimal,
    pub dexs: Vec<String>,
    pub detected_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbHistoryData {
    pub trades: Vec<ArbTradeData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbTradeData {
    pub id: String,
    pub token_in: String,
    pub token_out: String,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub profit: Decimal,
    pub profit_bps: Decimal,
    pub tx_signature: String,
    pub executed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbStateChangedData {
    pub new_state: StrategyState,
}

// ═══════════════════════════════════════════════════════════════════════════════
// Risk Data Types
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskStatusData {
    pub circuit_breaker_active: bool,
    pub circuit_breaker_reason: Option<String>,
    pub daily_loss: Decimal,
    pub daily_loss_limit_usd: Decimal,
    pub daily_loss_pct: Decimal,
    pub current_drawdown_pct: Decimal,
    pub max_drawdown_pct: Decimal,
    pub open_orders: u32,
    pub max_open_orders: u32,
    pub positions: Vec<RiskPositionData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskPositionData {
    pub asset: String,
    pub quantity: Decimal,
    pub value_usd: Decimal,
    pub pct_of_portfolio: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircuitBreakerData {
    pub reason: String,
    pub triggered_at: DateTime<Utc>,
    pub cooldown_remaining_secs: u64,
}

// ═══════════════════════════════════════════════════════════════════════════════
// Strategy Data Types
// ═══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyChangedData {
    pub strategy: String,
    pub new_state: StrategyState,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_command_response_success() {
        let resp = CommandResponse::success(
            "Status retrieved",
            ResponseData::LpStatus(LpStatusData {
                total_value_usd: dec!(1000),
                total_fees_earned: dec!(50),
                total_il: dec!(-20),
                total_il_pct: dec!(-2.0),
                position_count: 5,
                in_range_count: 3,
                out_of_range_count: 2,
            }),
        );
        assert!(resp.success);
        assert!(resp.error.is_none());
        assert!(resp.data.is_some());
    }

    #[test]
    fn test_command_response_error() {
        let resp = CommandResponse::error("Command failed", "Position not found");
        assert!(!resp.success);
        assert!(resp.data.is_none());
        assert_eq!(resp.error, Some("Position not found".into()));
    }

    #[test]
    fn test_response_serialization() {
        let data = ResponseData::GridStatus(GridStatusData {
            state: StrategyState::Running,
            pair: "BTC/USDT".into(),
            lower_price: dec!(45000),
            upper_price: dec!(55000),
            grid_count: 20,
            active_orders: 18,
            realized_pnl: dec!(150),
            total_trades: 42,
            current_price: dec!(50000),
        });

        let json = serde_json::to_string(&data).unwrap();
        assert!(json.contains("grid_status"));
        assert!(json.contains("BTC/USDT"));

        let parsed: ResponseData = serde_json::from_str(&json).unwrap();
        match parsed {
            ResponseData::GridStatus(gs) => {
                assert_eq!(gs.grid_count, 20);
            }
            _ => panic!("wrong variant"),
        }
    }
}
