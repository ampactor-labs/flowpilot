//! DCA strategy implementation.
//!
//! The [`DcaStrategy`] executes periodic purchases of a base asset using
//! quote currency at fixed intervals, implementing the dollar-cost averaging
//! investment approach.

use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{Duration, Instant};
use tracing::{debug, error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::{Exchange, RiskGate, Strategy};
use flowpilot_core::types::*;

use crate::config::DcaConfig;
use crate::state::{DcaPurchase, DcaState};

/// Dollar-Cost Averaging strategy.
///
/// Executes regular purchases at fixed time intervals to achieve an average
/// entry price over time, reducing the impact of short-term volatility.
pub struct DcaStrategy {
    config: DcaConfig,
    pair: TradePair,
    exchange: Arc<dyn Exchange>,
    risk_gate: Arc<RwLock<dyn RiskGate>>,
    state: DcaState,
    strategy_state: StrategyState,
}

impl DcaStrategy {
    /// Create a new DCA strategy.
    pub fn new(
        config: DcaConfig,
        exchange: Arc<dyn Exchange>,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
    ) -> Self {
        let parts: Vec<&str> = config.pair.split('/').collect();
        let pair = if parts.len() == 2 {
            TradePair::new(parts[0], parts[1])
        } else {
            TradePair::new(&config.pair, "USDC")
        };

        Self {
            config,
            pair,
            exchange,
            risk_gate,
            state: DcaState::new(),
            strategy_state: StrategyState::Initializing,
        }
    }

    /// Create a new DCA strategy with existing state (for resuming).
    pub fn with_state(
        config: DcaConfig,
        exchange: Arc<dyn Exchange>,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
        state: DcaState,
    ) -> Self {
        let parts: Vec<&str> = config.pair.split('/').collect();
        let pair = if parts.len() == 2 {
            TradePair::new(parts[0], parts[1])
        } else {
            TradePair::new(&config.pair, "USDC")
        };

        Self {
            config,
            pair,
            exchange,
            risk_gate,
            state,
            strategy_state: StrategyState::Initializing,
        }
    }

    /// Get the current DCA state (for persistence).
    pub fn state(&self) -> &DcaState {
        &self.state
    }

    /// Check if the current price is within configured limits.
    fn is_price_acceptable(&self, price: Decimal) -> bool {
        if let Some(max) = self.config.max_price_usd
            && price > max
        {
            return false;
        }
        if let Some(min) = self.config.min_price_usd
            && price < min
        {
            return false;
        }
        true
    }

    /// Execute a single DCA purchase.
    async fn execute_purchase(&mut self) -> Result<bool, FlowpilotError> {
        // Check if budget is exhausted
        if self.state.is_budget_exhausted(
            self.config.total_budget_usd,
            self.config.purchase_amount_usd,
        ) {
            info!(
                total_spent = %self.state.total_spent,
                budget = %self.config.total_budget_usd,
                "budget exhausted, stopping DCA"
            );
            return Ok(false);
        }

        // Get current price
        let ticker = self.exchange.get_ticker(&self.pair).await?;
        let current_price = ticker.last;

        // Check price limits
        if !self.is_price_acceptable(current_price) {
            info!(
                price = %current_price,
                max_price = ?self.config.max_price_usd,
                min_price = ?self.config.min_price_usd,
                "price outside limits, skipping purchase"
            );
            self.state.record_skip();
            return Ok(true); // Continue, just skip this interval
        }

        // Calculate quantity to buy
        let quantity = self.config.purchase_amount_usd / current_price;

        // Build order
        let new_order = NewOrder {
            pair: self.pair.clone(),
            side: OrderSide::Buy,
            order_type: OrderType::Market,
            price: None,
            quantity,
            client_order_id: format!(
                "dca-{}-{}",
                self.state.purchase_count(),
                chrono::Utc::now().timestamp()
            ),
        };

        // Check risk gate
        let portfolio = self.build_portfolio().await?;
        let decision = self
            .risk_gate
            .read()
            .await
            .check_order(&new_order, &portfolio)
            .await;

        let final_order = match decision {
            RiskDecision::Rejected { reason } => {
                warn!(reason, "risk gate rejected DCA purchase");
                return Err(FlowpilotError::RiskViolation(reason.to_string()));
            }
            RiskDecision::ReduceSize { max_quantity } => {
                debug!(%max_quantity, "risk gate reduced order size");
                NewOrder {
                    quantity: max_quantity,
                    ..new_order
                }
            }
            RiskDecision::Approved => new_order,
        };

        // Place the order
        let result = self.exchange.place_order(&final_order).await?;

        // Record the purchase
        let fill_price = result.filled_price.unwrap_or(current_price);
        let fill_quantity = result.filled_quantity;
        let cost = fill_price * fill_quantity;

        let purchase = DcaPurchase::new(fill_price, fill_quantity, cost, None);

        info!(
            purchase_num = self.state.purchase_count() + 1,
            price = %fill_price,
            quantity = %fill_quantity,
            cost = %cost,
            avg_price = %self.state.average_price,
            total_acquired = %self.state.total_acquired,
            remaining_budget = %self.state.remaining_budget(self.config.total_budget_usd),
            "DCA purchase executed"
        );

        self.state.record_purchase(purchase);

        // Check if budget is now exhausted
        if self.state.is_budget_exhausted(
            self.config.total_budget_usd,
            self.config.purchase_amount_usd,
        ) {
            info!(
                purchases = self.state.purchase_count(),
                total_spent = %self.state.total_spent,
                total_acquired = %self.state.total_acquired,
                avg_price = %self.state.average_price,
                "DCA budget fully deployed"
            );
            return Ok(false);
        }

        Ok(true)
    }

    /// Build a simplified portfolio snapshot for risk checks.
    async fn build_portfolio(&self) -> Result<Portfolio, FlowpilotError> {
        let quote_balance = self
            .exchange
            .get_balance(&self.pair.quote)
            .await
            .unwrap_or(Decimal::ZERO);
        let base_balance = self
            .exchange
            .get_balance(&self.pair.base)
            .await
            .unwrap_or(Decimal::ZERO);

        let mut portfolio = Portfolio::new();
        portfolio
            .balances
            .insert(self.pair.quote.clone(), quote_balance);
        portfolio
            .balances
            .insert(self.pair.base.clone(), base_balance);

        Ok(portfolio)
    }

    /// Calculate seconds until the next scheduled purchase.
    fn seconds_until_next_purchase(&self) -> u64 {
        match self.state.seconds_since_last_purchase() {
            Some(elapsed) => {
                let interval = self.config.interval_secs as i64;
                let remaining = interval - elapsed;
                if remaining > 0 { remaining as u64 } else { 0 }
            }
            None => 0, // No previous purchase, execute immediately
        }
    }
}

#[async_trait]
impl Strategy for DcaStrategy {
    fn name(&self) -> &str {
        "dca"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::Low
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        info!(
            pair = %self.pair,
            purchase_amount = %self.config.purchase_amount_usd,
            interval_secs = self.config.interval_secs,
            total_budget = %self.config.total_budget_usd,
            max_price = ?self.config.max_price_usd,
            min_price = ?self.config.min_price_usd,
            use_jito = self.config.use_jito,
            "initializing DCA strategy"
        );

        // Validate config
        if let Some(err) = self.config.validate() {
            return Err(FlowpilotError::Config(err.to_string()));
        }

        // Check if we have any remaining budget
        if self.state.is_budget_exhausted(
            self.config.total_budget_usd,
            self.config.purchase_amount_usd,
        ) {
            return Err(FlowpilotError::Strategy(
                "DCA budget already exhausted".into(),
            ));
        }

        // Log resumption info if we have existing state
        if self.state.purchase_count() > 0 {
            info!(
                prior_purchases = self.state.purchase_count(),
                prior_spent = %self.state.total_spent,
                prior_acquired = %self.state.total_acquired,
                avg_price = %self.state.average_price,
                "resuming DCA with existing state"
            );
        }

        self.strategy_state = StrategyState::Running;
        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        info!("DCA strategy started");

        loop {
            // Calculate wait time until next purchase
            let wait_secs = self.seconds_until_next_purchase();

            if wait_secs > 0 {
                debug!(wait_secs, "waiting until next DCA purchase");
            }

            let next_purchase = Instant::now() + Duration::from_secs(wait_secs);

            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("DCA strategy received shutdown signal");
                        self.strategy_state = StrategyState::Stopped;
                        break;
                    }
                }
                _ = tokio::time::sleep_until(next_purchase) => {
                    match self.execute_purchase().await {
                        Ok(true) => {
                            // Continue to next purchase
                        }
                        Ok(false) => {
                            // Budget exhausted, stop gracefully
                            info!("DCA strategy completed, budget exhausted");
                            self.strategy_state = StrategyState::Stopped;
                            break;
                        }
                        Err(e) => {
                            error!(error = %e, "DCA purchase failed");
                            // For transient errors, continue; for fatal errors, stop
                            match &e {
                                FlowpilotError::RateLimited { .. } => {
                                    warn!("rate limited, will retry next interval");
                                }
                                FlowpilotError::InsufficientBalance { .. } => {
                                    warn!("insufficient balance, will retry next interval");
                                }
                                FlowpilotError::CircuitBreaker(_) => {
                                    self.strategy_state = StrategyState::Paused;
                                    warn!("circuit breaker active, pausing DCA");
                                }
                                _ => {
                                    // Continue on other errors
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        info!(
            purchases = self.state.purchase_count(),
            total_spent = %self.state.total_spent,
            total_acquired = %self.state.total_acquired,
            avg_price = %self.state.average_price,
            skipped = self.state.skipped_count,
            "DCA strategy teardown complete"
        );

        self.strategy_state = StrategyState::Stopped;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.strategy_state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn test_config() -> DcaConfig {
        DcaConfig {
            enabled: true,
            pair: "SOL/USDC".into(),
            purchase_amount_usd: dec!(10),
            interval_secs: 3600,
            total_budget_usd: dec!(100),
            max_price_usd: Some(dec!(200)),
            min_price_usd: Some(dec!(50)),
            use_jito: false,
            jito_tip_lamports: 10_000,
        }
    }

    #[test]
    fn test_price_acceptable_within_range() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = DcaStrategy::new(config, exchange, risk);

        assert!(strategy.is_price_acceptable(dec!(100)));
        assert!(strategy.is_price_acceptable(dec!(50)));
        assert!(strategy.is_price_acceptable(dec!(200)));
    }

    #[test]
    fn test_price_not_acceptable_above_max() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = DcaStrategy::new(config, exchange, risk);

        assert!(!strategy.is_price_acceptable(dec!(201)));
        assert!(!strategy.is_price_acceptable(dec!(500)));
    }

    #[test]
    fn test_price_not_acceptable_below_min() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = DcaStrategy::new(config, exchange, risk);

        assert!(!strategy.is_price_acceptable(dec!(49)));
        assert!(!strategy.is_price_acceptable(dec!(10)));
    }

    #[test]
    fn test_pair_parsing() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = DcaStrategy::new(config, exchange, risk);

        assert_eq!(strategy.pair.base, "SOL");
        assert_eq!(strategy.pair.quote, "USDC");
    }

    #[test]
    fn test_name_and_profile() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = DcaStrategy::new(config, exchange, risk);

        assert_eq!(strategy.name(), "dca");
        assert_eq!(strategy.risk_profile(), RiskProfile::Low);
    }

    #[test]
    fn test_seconds_until_next_purchase_no_history() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = DcaStrategy::new(config, exchange, risk);

        // No previous purchase, should execute immediately
        assert_eq!(strategy.seconds_until_next_purchase(), 0);
    }

    #[test]
    fn test_with_state_restoration() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));

        let mut state = DcaState::new();
        state.record_purchase(DcaPurchase::new(dec!(100), dec!(0.1), dec!(10), None));

        let strategy = DcaStrategy::with_state(config, exchange, risk, state);

        assert_eq!(strategy.state().purchase_count(), 1);
        assert_eq!(strategy.state().total_spent, dec!(10));
    }

    // Minimal mock implementations for sync tests
    struct MockExchange;

    #[async_trait]
    impl Exchange for MockExchange {
        async fn get_balance(&self, _asset: &str) -> Result<Decimal, FlowpilotError> {
            Ok(dec!(10000))
        }
        async fn get_ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError> {
            Ok(TickerPrice {
                pair: pair.clone(),
                bid: dec!(100),
                ask: dec!(101),
                last: dec!(100),
                timestamp: chrono::Utc::now(),
            })
        }
        async fn place_order(&self, order: &NewOrder) -> Result<OrderResult, FlowpilotError> {
            Ok(OrderResult {
                order_id: "mock-order".into(),
                client_order_id: order.client_order_id.clone(),
                status: OrderStatus::Filled,
                filled_quantity: order.quantity,
                filled_price: Some(dec!(100)),
            })
        }
        async fn cancel_order(&self, _pair: &TradePair, _id: &str) -> Result<(), FlowpilotError> {
            Ok(())
        }
        async fn get_open_orders(&self, _pair: &TradePair) -> Result<Vec<Order>, FlowpilotError> {
            Ok(vec![])
        }
        async fn subscribe_price(&self, _pair: &TradePair) -> Result<PriceStream, FlowpilotError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
        async fn subscribe_user_data(&self) -> Result<UserDataStream, FlowpilotError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    struct MockRisk;

    #[async_trait]
    impl RiskGate for MockRisk {
        async fn check_order(&self, _order: &NewOrder, _portfolio: &Portfolio) -> RiskDecision {
            RiskDecision::Approved
        }
        async fn check_drawdown(&self, _portfolio: &Portfolio) -> RiskDecision {
            RiskDecision::Approved
        }
        fn record_trade(&mut self, _trade: &Trade) {}
        fn is_circuit_breaker_active(&self) -> bool {
            false
        }
        fn reset_daily(&mut self) {}
    }
}
