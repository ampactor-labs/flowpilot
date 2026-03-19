//! Core trait definitions for the flowpilot trading platform.
//!
//! These traits define the interfaces between components. All implementations
//! are in separate crates to maintain clean dependency boundaries.

use async_trait::async_trait;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::error::FlowpilotError;
use crate::types::*;

/// Abstraction over any exchange (CEX, DEX, or simulated).
///
/// Implementors: `CexClient` (flowpilot-exchange), `PaperExchange` (flowpilot-paper)
#[async_trait]
pub trait Exchange: Send + Sync {
    /// Get available (free) balance for an asset.
    async fn balance(&self, asset: &str) -> Result<Decimal, FlowpilotError>;

    /// Get current ticker price for a trading pair.
    async fn ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError>;

    /// Place a new order. Returns immediately with order result (may or may not be filled).
    async fn place_order(&self, order: &NewOrder) -> Result<OrderResult, FlowpilotError>;

    /// Cancel an existing order by exchange order ID.
    async fn cancel_order(&self, pair: &TradePair, order_id: &str) -> Result<(), FlowpilotError>;

    /// Get all open (active) orders for a trading pair.
    async fn open_orders(&self, pair: &TradePair) -> Result<Vec<Order>, FlowpilotError>;

    /// Subscribe to real-time price updates for a trading pair.
    /// Returns a channel receiver that yields price ticks.
    async fn subscribe_price(&self, pair: &TradePair) -> Result<PriceStream, FlowpilotError>;

    /// Subscribe to user data stream (order fills, balance updates).
    /// Returns a channel receiver that yields user events.
    async fn subscribe_user_data(&self) -> Result<UserDataStream, FlowpilotError>;
}

/// Any trading strategy that can be run by the orchestrator.
///
/// Implementors: `GridStrategy` (flowpilot-grid), `ArbStrategy` (flowpilot-arb), `LpStrategy` (flowpilot-lp)
#[async_trait]
pub trait Strategy: Send + Sync {
    /// Human-readable name of this strategy instance.
    fn name(&self) -> &str;

    /// Whether this strategy is low or high risk.
    fn risk_profile(&self) -> RiskProfile;

    /// One-time initialization: validate config, check balances, set up state.
    async fn initialize(&mut self) -> Result<(), FlowpilotError>;

    /// Main run loop. Should run until `shutdown` receives `true`.
    /// Must handle graceful shutdown: cancel open orders, save state.
    async fn run(
        &mut self,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError>;

    /// Cleanup after shutdown: cancel remaining orders, flush state to disk.
    async fn teardown(&mut self) -> Result<(), FlowpilotError>;

    /// Get current state of the strategy for monitoring.
    fn current_state(&self) -> StrategyState;
}

/// Risk management gate — checked before every order placement.
///
/// Implementor: `RiskManager` (flowpilot-risk)
#[async_trait]
pub trait RiskGate: Send + Sync {
    /// Check whether a proposed order is allowed given current portfolio state.
    async fn check_order(&self, order: &NewOrder, portfolio: &Portfolio) -> RiskDecision;

    /// Check overall portfolio drawdown against limits.
    async fn check_drawdown(&self, portfolio: &Portfolio) -> RiskDecision;

    /// Update internal state after a trade executes.
    fn record_trade(&mut self, trade: &Trade);

    /// Check if the circuit breaker is currently active.
    fn is_circuit_breaker_active(&self) -> bool;

    /// Reset daily counters (called at UTC midnight).
    fn reset_daily(&mut self);

    /// Update the daily loss limit for percentage-based bankroll scaling.
    ///
    /// Default implementation is a no-op — override in concrete implementations
    /// that support dynamic loss limit adjustment (e.g., `RiskManager`).
    fn set_daily_loss_limit(&mut self, _amount: rust_decimal::Decimal) {}
}

/// Notification dispatch for alerts and reports.
///
/// Implementor: `TelegramNotifier` (flowpilot-notify)
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Send a general alert (info, warning, or critical).
    async fn send_alert(&self, alert: Alert) -> Result<(), FlowpilotError>;

    /// Send a trade execution notification.
    async fn send_trade_notification(&self, trade: &Trade) -> Result<(), FlowpilotError>;

    /// Send the daily P&L digest.
    async fn send_daily_report(&self, report: &DailyReport) -> Result<(), FlowpilotError>;
}

/// Action returned by a strategy modifier to control execution flow.
///
/// Modifiers return this to signal whether the strategy should continue,
/// pause, or stop entirely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ModifierAction {
    /// Continue normal execution.
    #[default]
    Continue,
    /// Pause the strategy temporarily (no new orders, but keep existing).
    Pause,
    /// Stop the strategy completely (trigger teardown).
    Stop,
}

/// Extended strategy state information passed to modifiers.
///
/// Contains detailed runtime information about the strategy for modifiers
/// to make decisions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModifierState {
    /// Current lifecycle state of the strategy.
    pub state: StrategyState,
    /// Current portfolio snapshot.
    pub portfolio: Portfolio,
    /// Last known price for the primary trading pair.
    pub last_price: Option<Decimal>,
    /// Highest price seen since strategy start.
    pub high_watermark: Decimal,
    /// Lowest price seen since strategy start.
    pub low_watermark: Decimal,
    /// Number of ticks (price updates) processed.
    pub tick_count: u64,
    /// Timestamp of the last tick.
    pub last_tick_time: chrono::DateTime<chrono::Utc>,
    /// Current hour in UTC (0-23), useful for time-based modifiers.
    pub current_hour_utc: u32,
}

impl ModifierState {
    /// Create a new modifier state with initial values.
    pub fn new() -> Self {
        Self {
            state: StrategyState::Initializing,
            portfolio: Portfolio::new(),
            last_price: None,
            high_watermark: Decimal::ZERO,
            low_watermark: Decimal::MAX,
            tick_count: 0,
            last_tick_time: chrono::Utc::now(),
            current_hour_utc: chrono::Utc::now()
                .format("%H")
                .to_string()
                .parse()
                .unwrap_or(0),
        }
    }

    /// Update the state with a new price tick.
    pub fn update_price(&mut self, price: Decimal) {
        self.last_price = Some(price);
        if price > self.high_watermark {
            self.high_watermark = price;
        }
        if price < self.low_watermark {
            self.low_watermark = price;
        }
        self.tick_count += 1;
        self.last_tick_time = chrono::Utc::now();
        self.current_hour_utc = chrono::Utc::now()
            .format("%H")
            .to_string()
            .parse()
            .unwrap_or(0);
    }

    /// Calculate the current drawdown from the high watermark as a percentage.
    pub fn price_drawdown_pct(&self) -> Decimal {
        match self.last_price {
            Some(price) if !self.high_watermark.is_zero() => {
                (self.high_watermark - price) / self.high_watermark * Decimal::from(100)
            }
            _ => Decimal::ZERO,
        }
    }
}

impl Default for ModifierState {
    fn default() -> Self {
        Self::new()
    }
}

/// A modifier that wraps a strategy to add cross-cutting behavior.
///
/// Modifiers are called before and after each strategy tick, allowing them
/// to pause, stop, or modify strategy behavior based on conditions like
/// trailing stops, time-based pauses, or rebalance triggers.
///
/// # Example
///
/// ```rust,ignore
/// use flowpilot_core::traits::{StrategyModifier, ModifierAction, ModifierState};
///
/// struct MyModifier;
///
/// impl StrategyModifier for MyModifier {
///     fn name(&self) -> &str {
///         "my-modifier"
///     }
///
///     fn before_tick(&mut self, state: &ModifierState) -> ModifierAction {
///         if some_condition(state) {
///             ModifierAction::Pause
///         } else {
///             ModifierAction::Continue
///         }
///     }
///
///     fn after_tick(&mut self, _state: &ModifierState) -> ModifierAction {
///         ModifierAction::Continue
///     }
/// }
/// ```
pub trait StrategyModifier: Send + Sync {
    /// Human-readable name of this modifier.
    fn name(&self) -> &str;

    /// Called before each strategy tick.
    ///
    /// Return `ModifierAction::Pause` or `ModifierAction::Stop` to prevent
    /// the strategy from executing this tick.
    fn before_tick(&mut self, state: &ModifierState) -> ModifierAction;

    /// Called after each strategy tick.
    ///
    /// Return `ModifierAction::Pause` or `ModifierAction::Stop` to affect
    /// the next tick.
    fn after_tick(&mut self, state: &ModifierState) -> ModifierAction;

    /// Reset the modifier to its initial state.
    fn reset(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    #[test]
    fn new_initializes_defaults() {
        let state = ModifierState::new();
        assert_eq!(state.state, StrategyState::Initializing);
        assert_eq!(state.high_watermark, Decimal::ZERO);
        assert_eq!(state.low_watermark, Decimal::MAX);
        assert_eq!(state.tick_count, 0);
        assert!(state.last_price.is_none());
    }

    #[test]
    fn update_price_tracks_watermarks() {
        let mut state = ModifierState::new();

        state.update_price(dec!(100));
        assert_eq!(state.high_watermark, dec!(100));
        assert_eq!(state.low_watermark, dec!(100));
        assert_eq!(state.tick_count, 1);
        assert_eq!(state.last_price, Some(dec!(100)));

        state.update_price(dec!(120));
        assert_eq!(state.high_watermark, dec!(120));
        assert_eq!(state.low_watermark, dec!(100));
        assert_eq!(state.tick_count, 2);

        state.update_price(dec!(80));
        assert_eq!(state.high_watermark, dec!(120));
        assert_eq!(state.low_watermark, dec!(80));
        assert_eq!(state.tick_count, 3);
    }

    #[test]
    fn update_price_no_lower_high_watermark() {
        let mut state = ModifierState::new();

        state.update_price(dec!(100));
        assert_eq!(state.high_watermark, dec!(100));

        state.update_price(dec!(80));
        assert_eq!(state.high_watermark, dec!(100));
        assert_eq!(state.last_price, Some(dec!(80)));
    }

    #[test]
    fn price_drawdown_pct_calculation() {
        let mut state = ModifierState::new();

        // Establish high watermark at 200
        state.update_price(dec!(200));
        assert_eq!(state.price_drawdown_pct(), dec!(0));

        // Drop to 150: drawdown = (200 - 150) / 200 * 100 = 25
        state.update_price(dec!(150));
        assert_eq!(state.price_drawdown_pct(), dec!(25));

        // Drop to 100: drawdown = (200 - 100) / 200 * 100 = 50
        state.update_price(dec!(100));
        assert_eq!(state.price_drawdown_pct(), dec!(50));
    }

    #[test]
    fn price_drawdown_pct_zero_when_no_price() {
        let state = ModifierState::new();
        assert!(state.last_price.is_none());
        assert_eq!(state.price_drawdown_pct(), Decimal::ZERO);
    }

    #[test]
    fn price_drawdown_pct_zero_when_watermark_zero() {
        let mut state = ModifierState::new();
        // Manually set last_price without touching high_watermark (which starts at ZERO)
        state.last_price = Some(dec!(50));
        // high_watermark is still ZERO from new()
        assert_eq!(state.high_watermark, Decimal::ZERO);
        assert_eq!(state.price_drawdown_pct(), Decimal::ZERO);
    }
}
