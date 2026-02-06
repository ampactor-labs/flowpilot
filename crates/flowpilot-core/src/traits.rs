//! Core trait definitions for the flowpilot trading platform.
//!
//! These traits define the interfaces between components. All implementations
//! are in separate crates to maintain clean dependency boundaries.

use async_trait::async_trait;
use rust_decimal::Decimal;

use crate::error::FlowpilotError;
use crate::types::*;

/// Abstraction over any exchange (CEX, DEX, or simulated).
///
/// Implementors: `CexClient` (flowpilot-exchange), `PaperExchange` (flowpilot-paper)
#[async_trait]
pub trait Exchange: Send + Sync {
    /// Get available (free) balance for an asset.
    async fn get_balance(&self, asset: &str) -> Result<Decimal, FlowpilotError>;

    /// Get current ticker price for a trading pair.
    async fn get_ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError>;

    /// Place a new order. Returns immediately with order result (may or may not be filled).
    async fn place_order(&self, order: &NewOrder) -> Result<OrderResult, FlowpilotError>;

    /// Cancel an existing order by exchange order ID.
    async fn cancel_order(&self, pair: &TradePair, order_id: &str) -> Result<(), FlowpilotError>;

    /// Get all open (active) orders for a trading pair.
    async fn get_open_orders(&self, pair: &TradePair) -> Result<Vec<Order>, FlowpilotError>;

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
