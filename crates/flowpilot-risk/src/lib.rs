//! Risk management for flowpilot trading strategies.
//!
//! This crate implements the [`RiskGate`] trait via
//! [`RiskManager`], which is shared across all strategies. Every order passes through
//! the risk gate before submission to enforce position limits, daily loss limits,
//! and drawdown circuit breakers.
//!
//! # Main Types
//!
//! - [`RiskManager`]: Central risk gate implementing `RiskGate`
//! - [`circuit_breaker`]: Drawdown-triggered trading halt
//! - [`limits`]: Position size, open orders, and daily loss limits
//! - [`position`]: Position tracking per asset
//! - [`stop_loss`]: Per-strategy stop-loss thresholds
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_risk::RiskManager;
//! use flowpilot_core::{traits::RiskGate, types::RiskDecision};
//!
//! let rm = RiskManager::new(&risk_config);
//! match rm.check_order(&order, &portfolio).await {
//!     RiskDecision::Approved => { /* place order */ }
//!     RiskDecision::Rejected { reason } => { /* log rejection */ }
//!     RiskDecision::ReduceSize { max_quantity } => { /* adjust and retry */ }
//! }
//! ```

#![allow(missing_docs)]

pub mod circuit_breaker;
pub mod limits;
pub mod position;
pub mod stop_loss;

use async_trait::async_trait;
use rust_decimal::Decimal;
use tracing::{debug, info, warn};

use flowpilot_core::config::RiskConfig;
use flowpilot_core::traits::RiskGate;
use flowpilot_core::types::*;

use circuit_breaker::CircuitBreaker;
use limits::LimitChecker;
use position::PositionTracker;
use stop_loss::StopLoss;

/// Central risk manager implementing the `RiskGate` trait.
/// Designed to be shared via `Arc<RwLock<RiskManager>>` across strategies.
pub struct RiskManager {
    position_tracker: PositionTracker,
    limit_checker: LimitChecker,
    circuit_breaker: CircuitBreaker,
    stop_losses: Vec<StopLoss>,
}

impl RiskManager {
    /// Create a new RiskManager from config.
    pub fn new(config: &RiskConfig) -> Self {
        let circuit_breaker = CircuitBreaker::new(
            config.max_drawdown_pct,
            config.circuit_breaker_cooldown_secs,
        );
        let limit_checker = LimitChecker::new(config);
        let position_tracker = PositionTracker::new();

        info!(
            max_drawdown_pct = %config.max_drawdown_pct,
            max_position_pct = %config.max_position_pct,
            daily_loss_limit = %config.daily_loss_limit_usd,
            max_open_orders = config.max_open_orders,
            "risk manager initialized"
        );

        Self {
            position_tracker,
            limit_checker,
            circuit_breaker,
            stop_losses: Vec::new(),
        }
    }

    /// Add a stop-loss threshold for a strategy.
    pub fn add_stop_loss(&mut self, threshold_pct: Decimal) {
        self.stop_losses.push(StopLoss::new(threshold_pct));
    }

    /// Get a reference to the position tracker.
    pub fn positions(&self) -> &PositionTracker {
        &self.position_tracker
    }

    /// Get a reference to the limit checker.
    pub fn limits(&self) -> &LimitChecker {
        &self.limit_checker
    }

    /// Update the daily loss limit for percentage-based scaling.
    pub fn set_daily_loss_limit(&mut self, amount: Decimal) {
        self.limit_checker.set_daily_loss_limit(amount);
    }
}

#[async_trait]
impl RiskGate for RiskManager {
    async fn check_order(&self, order: &NewOrder, portfolio: &Portfolio) -> RiskDecision {
        // 1. Circuit breaker — evaluates drawdown and trips if needed
        let cb_decision = self.circuit_breaker.check(portfolio);
        if !matches!(cb_decision, RiskDecision::Approved) {
            debug!(order_id = %order.client_order_id, "order rejected: circuit breaker");
            return cb_decision;
        }

        // 2. Daily loss limit
        let daily = self.limit_checker.check_daily_loss();
        if !matches!(daily, RiskDecision::Approved) {
            debug!(order_id = %order.client_order_id, "order rejected: daily loss limit");
            return daily;
        }

        // 3. Open orders limit
        let open = self.limit_checker.check_open_orders(portfolio);
        if !matches!(open, RiskDecision::Approved) {
            debug!(order_id = %order.client_order_id, "order rejected: open orders limit");
            return open;
        }

        // 4. Position size limit
        let pos = self.limit_checker.check_position_size(order, portfolio);
        if !matches!(pos, RiskDecision::Approved) {
            debug!(order_id = %order.client_order_id, "order size adjusted or rejected");
            return pos;
        }

        // 5. Stop losses — evaluate current drawdown, then check
        for sl in &self.stop_losses {
            sl.evaluate(portfolio);
            if sl.is_triggered() {
                debug!(order_id = %order.client_order_id, "order rejected: stop-loss triggered");
                return RiskDecision::Rejected {
                    reason: "stop-loss is active for this strategy",
                };
            }
        }

        debug!(order_id = %order.client_order_id, "order approved by risk gate");
        RiskDecision::Approved
    }

    async fn check_drawdown(&self, portfolio: &Portfolio) -> RiskDecision {
        self.circuit_breaker.check(portfolio)
    }

    fn record_trade(&mut self, trade: &Trade) {
        info!(
            trade_id = %trade.id,
            pair = %trade.pair,
            side = ?trade.side,
            price = %trade.price,
            quantity = %trade.quantity,
            "recording trade in risk manager"
        );

        // Capture avg entry BEFORE record_trade — full close removes it from the tracker
        let avg_entry = if trade.side == OrderSide::Sell {
            self.position_tracker.avg_entry_price(&trade.pair.base)
        } else {
            Decimal::ZERO
        };

        self.position_tracker.record_trade(trade);

        // Track losses for daily limit
        if trade.side == OrderSide::Sell && avg_entry > Decimal::ZERO && trade.price < avg_entry {
            let loss = (avg_entry - trade.price) * trade.quantity;
            self.limit_checker.record_loss(loss);
            warn!(loss = %loss, "realized loss recorded");
        }
    }

    fn is_circuit_breaker_active(&self) -> bool {
        self.circuit_breaker.is_active()
    }

    fn reset_daily(&mut self) {
        info!("resetting daily risk counters");
        self.limit_checker.reset_daily();
        // Reset stop losses too
        for sl in &mut self.stop_losses {
            sl.reset();
        }
    }

    fn set_daily_loss_limit(&mut self, amount: rust_decimal::Decimal) {
        self.limit_checker.set_daily_loss_limit(amount);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn test_config() -> RiskConfig {
        RiskConfig {
            max_drawdown_pct: dec!(10),
            max_position_pct: dec!(50),
            daily_loss_limit_usd: dec!(100),
            max_open_orders: 10,
            circuit_breaker_cooldown_secs: 300,
        }
    }

    fn test_portfolio() -> Portfolio {
        let mut p = Portfolio::new();
        p.total_value_usd = dec!(1000);
        p
    }

    fn test_order() -> NewOrder {
        NewOrder {
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(50000)),
            quantity: dec!(0.001),
            client_order_id: "test-order-1".into(),
        }
    }

    fn test_trade(side: OrderSide, price: Decimal, quantity: Decimal) -> Trade {
        Trade {
            id: "t1".into(),
            order_id: "o1".into(),
            pair: TradePair::new("BTC", "USDT"),
            side,
            price,
            quantity,
            fee: dec!(0.01),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "test".into(),
        }
    }

    #[tokio::test]
    async fn test_check_order_approved() {
        let rm = RiskManager::new(&test_config());
        let order = test_order();
        let portfolio = test_portfolio();
        match rm.check_order(&order, &portfolio).await {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_check_order_with_stop_loss() {
        let mut rm = RiskManager::new(&test_config());
        rm.add_stop_loss(dec!(5));
        // Manually trigger the stop-loss
        let mut portfolio = test_portfolio();
        portfolio.current_drawdown_pct = dec!(6);
        rm.stop_losses[0].evaluate(&portfolio);

        let order = test_order();
        let clean_portfolio = test_portfolio();
        match rm.check_order(&order, &clean_portfolio).await {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("stop-loss"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_record_trade_updates_position() {
        let mut rm = RiskManager::new(&test_config());
        let trade = test_trade(OrderSide::Buy, dec!(50000), dec!(1.0));
        rm.record_trade(&trade);
        assert_eq!(rm.positions().position_qty("BTC"), dec!(1.0));
    }

    #[tokio::test]
    async fn test_check_drawdown_ok() {
        let rm = RiskManager::new(&test_config());
        let portfolio = test_portfolio();
        match rm.check_drawdown(&portfolio).await {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_check_drawdown_exceeded() {
        let rm = RiskManager::new(&test_config());
        let mut portfolio = test_portfolio();
        portfolio.current_drawdown_pct = dec!(15);
        match rm.check_drawdown(&portfolio).await {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("drawdown"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
    }

    #[test]
    fn test_reset_daily() {
        let mut rm = RiskManager::new(&test_config());
        rm.add_stop_loss(dec!(5));
        // Trigger stop-loss
        let mut p = test_portfolio();
        p.current_drawdown_pct = dec!(6);
        rm.stop_losses[0].evaluate(&p);
        assert!(rm.stop_losses[0].is_triggered());

        rm.reset_daily();
        assert!(!rm.stop_losses[0].is_triggered());
        assert_eq!(rm.limits().daily_loss(), dec!(0));
    }

    #[test]
    fn test_circuit_breaker_not_active_initially() {
        let rm = RiskManager::new(&test_config());
        assert!(!rm.is_circuit_breaker_active());
    }

    #[test]
    fn test_full_close_records_loss() {
        // C1: buy at 50k, full-close sell at 40k → daily_loss must be 10k
        let mut rm = RiskManager::new(&test_config());
        let buy = test_trade(OrderSide::Buy, dec!(50000), dec!(1.0));
        rm.record_trade(&buy);
        assert_eq!(rm.limits().daily_loss(), dec!(0));

        let sell = test_trade(OrderSide::Sell, dec!(40000), dec!(1.0));
        rm.record_trade(&sell);
        assert_eq!(rm.limits().daily_loss(), dec!(10000));
    }

    #[tokio::test]
    async fn test_stop_loss_evaluate_called_in_check_order() {
        // C6: 5% stop-loss, 6% drawdown → check_order must reject
        let mut rm = RiskManager::new(&test_config());
        rm.add_stop_loss(dec!(5));

        let order = test_order();
        let mut portfolio = test_portfolio();
        portfolio.current_drawdown_pct = dec!(6);

        match rm.check_order(&order, &portfolio).await {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("stop-loss"));
            }
            other => panic!("expected Rejected from stop-loss, got {:?}", other),
        }
    }
}
