use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use flowpilot_core::config::GridConfig;
use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::{Exchange, RiskGate, Strategy};
use flowpilot_core::types::*;

use crate::grid::{self, calculate_grid_levels};
use crate::state::{GridState, LevelState};

/// Price precision (decimal places) for order prices.
const PRICE_PRECISION: u32 = 2;
/// Quantity precision (decimal places) for order quantities.
const QUANTITY_PRECISION: u32 = 4;

/// Grid trading strategy.
///
/// Places buy orders below the current price and sell orders above,
/// profiting from oscillations within a defined price range.
pub struct GridStrategy {
    config: GridConfig,
    pair: TradePair,
    exchange: Arc<dyn Exchange>,
    risk_gate: Arc<RwLock<dyn RiskGate>>,
    state: GridState,
    strategy_state: StrategyState,
}

impl GridStrategy {
    pub fn new(
        config: GridConfig,
        exchange: Arc<dyn Exchange>,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
    ) -> Self {
        let parts: Vec<&str> = config.pair.split('/').collect();
        let pair = if parts.len() == 2 {
            TradePair::new(parts[0], parts[1])
        } else {
            TradePair::new(&config.pair, "USDT")
        };

        Self {
            config,
            pair,
            exchange,
            risk_gate,
            state: GridState::new(),
            strategy_state: StrategyState::Initializing,
        }
    }

    /// Place initial grid orders: buys below current price, sells above.
    async fn place_initial_orders(&mut self, current_price: Decimal) -> Result<(), FlowpilotError> {
        for (idx, level) in self.state.levels.clone() {
            if level.price < current_price {
                self.place_buy_order(idx).await?;
            } else if level.price > current_price {
                // For levels above current price, we assume we already hold
                // and place sell orders. In a fresh start we only place buys.
                // Sell orders will be placed as buys fill.
            }
            // Skip the level closest to current price
        }
        Ok(())
    }

    /// Place a buy limit order at the given grid level.
    async fn place_buy_order(&mut self, level_index: u32) -> Result<(), FlowpilotError> {
        let level = match self.state.levels.get(&level_index) {
            Some(l) => l.clone(),
            None => return Ok(()),
        };

        let new_order = NewOrder {
            pair: self.pair.clone(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(level.price),
            quantity: level.quantity,
            client_order_id: format!("grid-buy-{}", level_index),
        };

        // Check risk gate
        let portfolio = self.build_portfolio().await?;
        let decision = self
            .risk_gate
            .read()
            .await
            .check_order(&new_order, &portfolio)
            .await;
        match decision {
            RiskDecision::Rejected { reason } => {
                warn!(level_index, reason, "risk gate rejected buy order");
                return Err(FlowpilotError::RiskViolation(reason.to_string()));
            }
            RiskDecision::ReduceSize { max_quantity } => {
                debug!(level_index, %max_quantity, "risk gate reduced order size");
                let mut adjusted = new_order;
                adjusted.quantity = max_quantity;
                let result = self.exchange.place_order(&adjusted).await?;
                if let Some(lvl) = self.state.levels.get_mut(&level_index) {
                    lvl.place_buy(result.order_id);
                }
                return Ok(());
            }
            RiskDecision::Approved => {}
        }

        let result = self.exchange.place_order(&new_order).await?;
        info!(level_index, order_id = %result.order_id, price = %level.price, "placed grid buy order");

        if let Some(lvl) = self.state.levels.get_mut(&level_index) {
            lvl.place_buy(result.order_id);
        }

        Ok(())
    }

    /// Place a sell limit order at the level above a filled buy.
    async fn place_sell_order(&mut self, level_index: u32) -> Result<(), FlowpilotError> {
        let sell_price = grid::sell_price_for_level(
            self.state
                .levels
                .get(&level_index)
                .map(|l| l.price)
                .unwrap_or(Decimal::ZERO),
            &self.config.grid_type,
            self.config.lower_price,
            self.config.upper_price,
            self.config.grid_count,
            PRICE_PRECISION,
        );

        let quantity = self
            .state
            .levels
            .get(&level_index)
            .map(|l| l.quantity)
            .unwrap_or(Decimal::ZERO);

        let new_order = NewOrder {
            pair: self.pair.clone(),
            side: OrderSide::Sell,
            order_type: OrderType::Limit,
            price: Some(sell_price),
            quantity,
            client_order_id: format!("grid-sell-{}", level_index),
        };

        let portfolio = self.build_portfolio().await?;
        let decision = self
            .risk_gate
            .read()
            .await
            .check_order(&new_order, &portfolio)
            .await;
        match decision {
            RiskDecision::Rejected { reason } => {
                warn!(level_index, reason, "risk gate rejected sell order");
                return Err(FlowpilotError::RiskViolation(reason.to_string()));
            }
            RiskDecision::ReduceSize { max_quantity } => {
                let mut adjusted = new_order;
                adjusted.quantity = max_quantity;
                let result = self.exchange.place_order(&adjusted).await?;
                if let Some(lvl) = self.state.levels.get_mut(&level_index) {
                    lvl.place_sell(result.order_id);
                }
                return Ok(());
            }
            RiskDecision::Approved => {}
        }

        let result = self.exchange.place_order(&new_order).await?;
        info!(level_index, order_id = %result.order_id, price = %sell_price, "placed grid sell order");

        if let Some(lvl) = self.state.levels.get_mut(&level_index) {
            lvl.place_sell(result.order_id);
        }

        Ok(())
    }

    /// Handle a buy fill at a given level: transition state and place sell.
    async fn handle_buy_fill(
        &mut self,
        level_index: u32,
        fill_price: Decimal,
    ) -> Result<(), FlowpilotError> {
        if let Some(lvl) = self.state.levels.get_mut(&level_index) {
            lvl.buy_filled(fill_price);
        }
        info!(level_index, %fill_price, "grid buy filled");

        // Place sell at the next level up
        self.place_sell_order(level_index).await
    }

    /// Handle a sell fill at a given level: record profit, reset, and place buy at level below.
    async fn handle_sell_fill(
        &mut self,
        level_index: u32,
        fill_price: Decimal,
    ) -> Result<(), FlowpilotError> {
        if let Some(lvl) = self.state.levels.get_mut(&level_index) {
            lvl.sell_filled(fill_price);
        }

        self.state.record_round_trip(level_index);
        let profit = self
            .state
            .levels
            .get(&level_index)
            .and_then(|l| l.round_trip_profit())
            .unwrap_or(Decimal::ZERO);
        info!(
            level_index,
            %fill_price,
            %profit,
            total_pnl = %self.state.total_realized_pnl,
            "grid sell filled, round-trip complete"
        );

        // Reset level and place a new buy order
        if let Some(lvl) = self.state.levels.get_mut(&level_index) {
            lvl.reset();
        }

        // Place buy at this level again (or level below for proper cycling)
        self.place_buy_order(level_index).await
    }

    /// Process a user data event (order fill or balance update).
    async fn process_user_event(&mut self, event: UserDataEvent) -> Result<(), FlowpilotError> {
        match event {
            UserDataEvent::OrderUpdate(order) => {
                if order.status != OrderStatus::Filled {
                    return Ok(());
                }

                // Try to find the level by order ID
                let level_idx = self
                    .state
                    .find_level_by_order_id(&order.id)
                    .or_else(|| self.state.find_level_by_client_oid(&order.client_order_id));

                let level_idx = match level_idx {
                    Some(idx) => idx,
                    None => {
                        debug!(order_id = %order.id, "ignoring order fill for unknown grid level");
                        return Ok(());
                    }
                };

                let fill_price = order.price;
                let level_state = self
                    .state
                    .levels
                    .get(&level_idx)
                    .map(|l| l.state)
                    .unwrap_or(LevelState::Empty);

                match (order.side, level_state) {
                    (OrderSide::Buy, LevelState::WaitingToBuy) => {
                        self.handle_buy_fill(level_idx, fill_price).await?;
                    }
                    (OrderSide::Sell, LevelState::WaitingToSell) => {
                        self.handle_sell_fill(level_idx, fill_price).await?;
                    }
                    _ => {
                        debug!(
                            level_idx,
                            ?level_state,
                            side = ?order.side,
                            "unexpected fill state combination"
                        );
                    }
                }
            }
            UserDataEvent::BalanceUpdate { .. } => {
                // Balance updates are informational; we don't act on them directly
            }
        }
        Ok(())
    }

    /// Check if current price is outside the grid range.
    fn is_price_out_of_range(&self, price: Decimal) -> bool {
        price < self.config.lower_price || price > self.config.upper_price
    }

    /// Check stop-loss and take-profit conditions.
    fn check_exit_conditions(&self, current_price: Decimal) -> Option<&'static str> {
        if let Some(sl) = self.config.stop_loss_price
            && current_price <= sl
        {
            return Some("stop-loss triggered");
        }
        if let Some(tp) = self.config.take_profit_price
            && current_price >= tp
        {
            return Some("take-profit triggered");
        }
        None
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
        portfolio.realized_pnl = self.state.total_realized_pnl;

        Ok(portfolio)
    }

    /// Cancel all open grid orders.
    async fn cancel_all_orders(&self) -> Result<(), FlowpilotError> {
        let open_orders = self.exchange.get_open_orders(&self.pair).await?;
        for order in &open_orders {
            if let Err(e) = self.exchange.cancel_order(&self.pair, &order.id).await {
                warn!(order_id = %order.id, error = %e, "failed to cancel order during teardown");
            }
        }
        info!(count = open_orders.len(), "cancelled all open grid orders");
        Ok(())
    }
}

#[async_trait]
impl Strategy for GridStrategy {
    fn name(&self) -> &str {
        "grid"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::Low
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        info!(
            pair = %self.pair,
            lower = %self.config.lower_price,
            upper = %self.config.upper_price,
            count = self.config.grid_count,
            grid_type = ?self.config.grid_type,
            investment = %self.config.total_investment_usd,
            "initializing grid strategy"
        );

        let levels = calculate_grid_levels(
            self.config.lower_price,
            self.config.upper_price,
            self.config.grid_count,
            &self.config.grid_type,
            self.config.total_investment_usd,
            QUANTITY_PRECISION,
        );

        if levels.is_empty() {
            return Err(FlowpilotError::Strategy("no grid levels computed".into()));
        }

        info!(level_count = levels.len(), "computed grid levels");
        self.state.init_levels(&levels);
        self.strategy_state = StrategyState::Running;

        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        // Get current price
        let ticker = self.exchange.get_ticker(&self.pair).await?;
        let current_price = ticker.last;
        info!(%current_price, "current price fetched");

        if self.is_price_out_of_range(current_price) {
            warn!(%current_price, "price is outside grid range");
            return Err(FlowpilotError::PriceOutsideGrid);
        }

        // Place initial orders
        self.place_initial_orders(current_price).await?;
        info!("initial grid orders placed");

        // Subscribe to user data stream for order fills
        let mut user_stream = self.exchange.subscribe_user_data().await?;

        // Subscribe to price stream for monitoring
        let mut price_stream = self.exchange.subscribe_price(&self.pair).await?;

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("grid strategy received shutdown signal");
                        self.strategy_state = StrategyState::Stopped;
                        break;
                    }
                }
                Some(event) = user_stream.recv() => {
                    if let Err(e) = self.process_user_event(event).await {
                        error!(error = %e, "error processing user event");
                    }
                }
                Some(ticker) = price_stream.recv() => {
                    // Check exit conditions
                    if let Some(reason) = self.check_exit_conditions(ticker.last) {
                        warn!(reason, price = %ticker.last, "exit condition met");
                        self.strategy_state = StrategyState::Stopped;
                        break;
                    }
                    if self.is_price_out_of_range(ticker.last) {
                        warn!(price = %ticker.last, "price exited grid range, pausing");
                        self.strategy_state = StrategyState::Paused;
                    } else if self.strategy_state == StrategyState::Paused {
                        info!(price = %ticker.last, "price re-entered grid range, resuming");
                        self.strategy_state = StrategyState::Running;
                    }
                }
            }
        }

        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        info!("tearing down grid strategy");
        self.cancel_all_orders().await?;
        self.strategy_state = StrategyState::Stopped;
        info!(
            total_pnl = %self.state.total_realized_pnl,
            round_trips = self.state.total_round_trips,
            "grid strategy teardown complete"
        );
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.strategy_state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowpilot_core::config::GridType;
    use rust_decimal_macros::dec;

    fn test_config() -> GridConfig {
        GridConfig {
            enabled: true,
            pair: "BTC/USDT".into(),
            upper_price: dec!(200),
            lower_price: dec!(100),
            grid_count: 5,
            grid_type: GridType::Arithmetic,
            total_investment_usd: dec!(1000),
            take_profit_price: Some(dec!(250)),
            stop_loss_price: Some(dec!(80)),
        }
    }

    #[test]
    fn test_price_out_of_range() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = GridStrategy::new(config, exchange, risk);

        assert!(strategy.is_price_out_of_range(dec!(50)));
        assert!(strategy.is_price_out_of_range(dec!(300)));
        assert!(!strategy.is_price_out_of_range(dec!(150)));
    }

    #[test]
    fn test_check_exit_conditions() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = GridStrategy::new(config, exchange, risk);

        assert!(strategy.check_exit_conditions(dec!(70)).is_some());
        assert!(strategy.check_exit_conditions(dec!(260)).is_some());
        assert!(strategy.check_exit_conditions(dec!(150)).is_none());
    }

    #[test]
    fn test_pair_parsing() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = GridStrategy::new(config, exchange, risk);

        assert_eq!(strategy.pair.base, "BTC");
        assert_eq!(strategy.pair.quote, "USDT");
    }

    #[test]
    fn test_name_and_profile() {
        let config = test_config();
        let exchange: Arc<dyn Exchange> = Arc::new(MockExchange);
        let risk: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(MockRisk));
        let strategy = GridStrategy::new(config, exchange, risk);

        assert_eq!(strategy.name(), "grid");
        assert_eq!(strategy.risk_profile(), RiskProfile::Low);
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
                bid: dec!(150),
                ask: dec!(151),
                last: dec!(150),
                timestamp: chrono::Utc::now(),
            })
        }
        async fn place_order(&self, _order: &NewOrder) -> Result<OrderResult, FlowpilotError> {
            Ok(OrderResult {
                order_id: "mock-order".into(),
                client_order_id: String::new(),
                status: OrderStatus::New,
                filled_quantity: Decimal::ZERO,
                filled_price: None,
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
