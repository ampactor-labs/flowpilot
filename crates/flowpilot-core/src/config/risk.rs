//! Risk management configuration types.
//!
//! Contains [`RiskConfig`] which drives the `RiskGate` pre-order validation
//! and circuit-breaker behaviour in `flowpilot-risk`.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Configuration for risk management and circuit breakers.
///
/// The RiskGate checks these limits before every order placement. If any limit
/// is breached, the order is rejected and a circuit breaker may be triggered.
///
/// ## Parameters
/// - `max_drawdown_pct`: Maximum portfolio drawdown before halting. Range: 0-100. Required.
/// - `max_position_pct`: Maximum single position as % of portfolio. Range: 0-100. Required.
/// - `daily_loss_limit_usd`: Maximum daily loss in USD. Required.
/// - `max_open_orders`: Maximum concurrent open orders. Default: 50.
/// - `circuit_breaker_cooldown_secs`: Cooldown after circuit breaker trips. Default: 300.
///
/// ## Validation
/// - max_drawdown_pct must be between 0 and 100
///
/// ## Example TOML
/// ```toml
/// [risk]
/// max_drawdown_pct = "15.0"
/// max_position_pct = "25.0"
/// daily_loss_limit_usd = "500.0"
/// max_open_orders = 100
/// circuit_breaker_cooldown_secs = 600
/// ```
#[derive(Debug, Deserialize, Serialize)]
pub struct RiskConfig {
    /// Maximum portfolio drawdown percentage before halting all trading.
    /// Range: 0-100. E.g., 15.0 means halt at 15% drawdown from peak.
    pub max_drawdown_pct: Decimal,
    /// Maximum single position size as percentage of total portfolio.
    /// Range: 0-100. Prevents over-concentration in one asset.
    pub max_position_pct: Decimal,
    /// Maximum allowed loss per day in USD.
    /// Trading halts when daily losses exceed this limit.
    pub daily_loss_limit_usd: Decimal,
    /// Maximum number of concurrent open orders across all strategies.
    /// Default: 50. Higher values may increase exchange rate limits.
    #[serde(default = "default_max_open_orders")]
    pub max_open_orders: u32,
    /// Seconds to wait after circuit breaker trips before resuming.
    /// Default: 300 (5 minutes).
    #[serde(default = "default_cooldown")]
    pub circuit_breaker_cooldown_secs: u64,
}

pub(super) fn default_max_open_orders() -> u32 {
    50
}

pub(super) fn default_cooldown() -> u64 {
    300
}
