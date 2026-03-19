//! Core alpha strategy: scan -> filter -> decide -> execute -> manage.
//!
//! Main loop (every scan_interval_secs):
//! 1. Scan: discover trending tokens via TokenScanner
//! 2. Filter: skip tokens already in open positions
//! 3. Budget: check if budget available for new positions
//! 4. Safety: check each candidate via SafetyGate (respect rate limits)
//! 5. Enter: buy first safe candidate via SwapExecutor
//! 6. Monitor: update prices for all open positions
//! 7. Exit: sell positions hitting trailing stop / take-profit / age limit
//! 8. Notify: log trades, send alerts on entries/exits
//!
//! USDC is the base currency. Buy = USDC -> token, Sell = token -> USDC.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tokio::sync::RwLock;

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::{RiskGate, Strategy};
use flowpilot_core::types::{
    NewOrder, OrderSide, OrderType, Portfolio, RiskDecision, RiskProfile, StrategyState, Trade,
    TradePair,
};

use crate::config::AlphaConfig;
use crate::positions::PositionManager;
use crate::types::{SafetyGate, SwapExecutor, SwapOrder, TokenScanner, USDC_MINT};

/// Signal-driven momentum trading strategy.
pub struct AlphaStrategy {
    config: AlphaConfig,
    scanner: Box<dyn TokenScanner>,
    safety: Box<dyn SafetyGate>,
    executor: Box<dyn SwapExecutor>,
    positions: PositionManager,
    risk_gate: Arc<RwLock<dyn RiskGate>>,
    state: StrategyState,
}

impl AlphaStrategy {
    /// Create a new alpha strategy with all dependencies injected.
    pub fn new(
        config: AlphaConfig,
        scanner: Box<dyn TokenScanner>,
        safety: Box<dyn SafetyGate>,
        executor: Box<dyn SwapExecutor>,
        positions: PositionManager,
        risk_gate: Arc<RwLock<dyn RiskGate>>,
    ) -> Self {
        Self {
            config,
            scanner,
            safety,
            executor,
            positions,
            risk_gate,
            state: StrategyState::Initializing,
        }
    }

    /// Build a minimal portfolio snapshot for risk gate checks.
    fn build_portfolio(&self) -> Portfolio {
        let invested: Decimal = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.entry_amount_usd)
            .sum();
        let current_value: Decimal = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.token_amount * p.current_price)
            .sum();
        let total_value = self.positions.available_budget() + current_value;

        let mut portfolio = Portfolio::new();
        portfolio.total_value_usd = total_value;
        if invested > Decimal::ZERO {
            let drawdown = (invested - current_value) / invested * dec!(100);
            portfolio.current_drawdown_pct = drawdown.max(Decimal::ZERO);
        }
        portfolio
    }

    /// Execute one full cycle: scan -> filter -> safety -> enter -> monitor -> exit -> save.
    async fn tick(&mut self) -> anyhow::Result<()> {
        // 1. Scan for candidates
        let candidates = match self.scanner.scan().await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "alpha scanner failed, skipping entries this tick");
                Vec::new()
            }
        };
        tracing::info!("Scanned {} candidates", candidates.len());

        // 2. Filter out tokens we already hold
        let open_mints: Vec<String> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.mint.clone())
            .collect();

        let filtered: Vec<_> = candidates
            .into_iter()
            .filter(|c| !open_mints.contains(&c.mint))
            .collect();

        // 3. Budget check
        let budget = self.positions.available_budget();
        let can_enter = budget >= self.config.position_size_usd
            && self.positions.open_positions().len() < self.config.max_positions;

        if can_enter {
            // 4. Safety gate: check top 5 candidates
            let mut safe_candidate = None;
            for candidate in filtered.iter().take(5) {
                let check = self.safety.check(&candidate.mint).await?;
                if check.is_safe {
                    safe_candidate = Some(candidate.clone());
                    break;
                }
                tracing::info!(
                    "Safety rejected {} ({}): risk_score={}, level={}",
                    candidate.symbol,
                    candidate.mint,
                    check.risk_score,
                    check.risk_level,
                );
                // Rate limit between safety checks
                tokio::time::sleep(Duration::from_secs(6)).await;
            }

            // 5. Enter position if we found a safe candidate
            if let Some(candidate) = safe_candidate {
                let position_size_usd = self.config.position_size_usd;

                // Risk gate check before entry
                let portfolio = self.build_portfolio();
                let risk_order = NewOrder {
                    pair: TradePair::new(&candidate.symbol, "USDC"),
                    side: OrderSide::Buy,
                    order_type: OrderType::Market,
                    price: None,
                    quantity: position_size_usd,
                    client_order_id: format!("alpha-{}", uuid::Uuid::new_v4()),
                };
                let decision = self
                    .risk_gate
                    .read()
                    .await
                    .check_order(&risk_order, &portfolio)
                    .await;
                match decision {
                    RiskDecision::Approved => {}
                    RiskDecision::Rejected { reason } => {
                        tracing::warn!(
                            symbol = %candidate.symbol,
                            %reason,
                            "risk gate rejected alpha entry"
                        );
                        return Ok(());
                    }
                    RiskDecision::ReduceSize { max_quantity } => {
                        tracing::warn!(
                            symbol = %candidate.symbol,
                            %max_quantity,
                            "risk gate wants size reduction, skipping"
                        );
                        return Ok(());
                    }
                }

                let amount_lamports = (position_size_usd * dec!(1_000_000)).to_u64().unwrap_or(0);
                if amount_lamports == 0 {
                    tracing::warn!(
                        symbol = %candidate.symbol,
                        "computed zero amount_lamports for entry, skipping"
                    );
                    return Ok(());
                }

                let order = SwapOrder {
                    input_mint: USDC_MINT.to_string(),
                    output_mint: candidate.mint.clone(),
                    amount_lamports,
                    slippage_bps: Some(100),
                    output_decimals: Some(candidate.decimals),
                    input_decimals: None, // USDC buy side
                    pool_liquidity_usd: None,
                };

                let result = self.executor.execute_swap(&order).await?;

                let raw_token_amount: Decimal = match result.out_amount.parse::<Decimal>() {
                    Ok(amt) if amt > Decimal::ZERO => amt,
                    Ok(_) => {
                        tracing::error!(
                            symbol = %candidate.symbol,
                            out_amount = %result.out_amount,
                            "swap returned zero tokens"
                        );
                        return Ok(());
                    }
                    Err(e) => {
                        tracing::error!(
                            symbol = %candidate.symbol,
                            out_amount = %result.out_amount,
                            error = %e,
                            "failed to parse swap out_amount"
                        );
                        return Ok(());
                    }
                };

                // The parsed amount is raw lamports. Normalize to human units.
                let divisor = Decimal::from(10u64.pow(candidate.decimals as u32));
                let token_amount = raw_token_amount / divisor;
                let entry_price = position_size_usd / token_amount;

                let pos = self.positions.open_position(
                    candidate.mint,
                    candidate.symbol.clone(),
                    entry_price,
                    position_size_usd,
                    token_amount,
                    candidate.decimals,
                );

                // Eager save after opening position
                if let Err(e) = self.positions.save(&self.config.data_dir) {
                    tracing::error!(error = %e, "failed to save positions after entry");
                }

                // Record trade in risk manager
                let trade = Trade {
                    id: result.signature.clone(),
                    order_id: risk_order.client_order_id,
                    pair: TradePair::new(&candidate.symbol, "USDC"),
                    side: OrderSide::Buy,
                    price: entry_price,
                    quantity: token_amount,
                    fee: Decimal::ZERO,
                    fee_asset: "USDC".into(),
                    timestamp: Utc::now(),
                    strategy: "alpha".into(),
                };
                self.risk_gate.write().await.record_trade(&trade);

                tracing::info!(
                    "ENTERED {} at ${} -- {}",
                    candidate.symbol,
                    entry_price,
                    result.signature,
                );
                tracing::debug!("Position opened: {:?}", pos.id);
            }
        } else {
            tracing::info!(
                "Skipping entry: budget=${}, open={}/{}",
                budget,
                self.positions.open_positions().len(),
                self.config.max_positions,
            );
        }

        // 6. Monitor: update prices for open positions
        let open_positions: Vec<(String, String)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.mint.clone(), p.symbol.clone()))
            .collect();

        for (mint, symbol) in &open_positions {
            match self.executor.price(mint).await {
                Ok(price) => match Decimal::try_from(price) {
                    Ok(price_dec) if price_dec > Decimal::ZERO => {
                        self.positions.update_price(mint, price_dec);
                    }
                    Ok(_) => {
                        tracing::warn!("price for {} ({}) is zero, skipping update", symbol, mint);
                    }
                    Err(e) => {
                        tracing::warn!(
                            "failed to convert price for {} ({}): {}, skipping",
                            symbol,
                            mint,
                            e
                        );
                    }
                },
                Err(e) => {
                    tracing::warn!("Failed to get price for {} ({}): {}", symbol, mint, e);
                }
            }
        }

        // 7. Exit: check for positions that should be closed
        let exits = self.positions.check_exits();
        for (position, reason) in exits {
            // Convert human-unit token amount back to raw lamports for the sell order
            let raw_amount = (position.token_amount
                * Decimal::from(10u64.pow(position.token_decimals as u32)))
            .to_u64()
            .unwrap_or(0);

            if raw_amount == 0 {
                tracing::warn!(
                    symbol = %position.symbol,
                    "computed zero raw_amount for exit, skipping"
                );
                continue;
            }

            let order = SwapOrder {
                input_mint: position.mint.clone(),
                output_mint: USDC_MINT.to_string(),
                amount_lamports: raw_amount,
                slippage_bps: Some(200),
                output_decimals: Some(6),
                input_decimals: Some(position.token_decimals),
                pool_liquidity_usd: None,
            };

            match self.executor.execute_swap(&order).await {
                Ok(result) => {
                    // Parse USD received from swap (raw USDC lamports, 6 decimals)
                    let raw_usd: Decimal = result.out_amount.parse().unwrap_or(Decimal::ZERO);
                    let usd_received = raw_usd / Decimal::from(1_000_000u64);
                    let exit_price = if position.token_amount > Decimal::ZERO {
                        usd_received / position.token_amount
                    } else {
                        Decimal::ZERO
                    };

                    tracing::info!(
                        "EXITED {} -- {:?}, P&L: {}%  sig={}",
                        position.symbol,
                        reason,
                        position.pnl_pct,
                        result.signature,
                    );
                    self.positions.close_position(&position.id, reason);

                    // Eager save after closing position
                    if let Err(e) = self.positions.save(&self.config.data_dir) {
                        tracing::error!(error = %e, "failed to save positions after exit");
                    }

                    // Record sell trade in risk manager
                    let trade = Trade {
                        id: result.signature,
                        order_id: format!("alpha-exit-{}", position.id),
                        pair: TradePair::new(&position.symbol, "USDC"),
                        side: OrderSide::Sell,
                        price: exit_price,
                        quantity: position.token_amount,
                        fee: Decimal::ZERO,
                        fee_asset: "USDC".into(),
                        timestamp: Utc::now(),
                        strategy: "alpha".into(),
                    };
                    self.risk_gate.write().await.record_trade(&trade);
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to exit {} ({}): {}",
                        position.symbol,
                        position.mint,
                        e,
                    );
                }
            }
        }

        // 8. Save state
        self.positions.save(&self.config.data_dir)?;

        Ok(())
    }
}

#[async_trait]
impl Strategy for AlphaStrategy {
    fn name(&self) -> &str {
        "alpha"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::High
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        self.positions
            .load(&self.config.data_dir)
            .map_err(|e| FlowpilotError::Config(format!("failed to load positions: {e}")))?;

        let (_, open, _, _) = self.positions.summary();
        tracing::info!(
            "Alpha strategy initialized. Budget: ${}, Max positions: {}, Open: {}",
            self.config.seed_budget_usd,
            self.config.max_positions,
            open,
        );

        self.state = StrategyState::Running;
        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        self.state = StrategyState::Running;

        loop {
            if *shutdown.borrow() {
                break;
            }

            if let Err(e) = self.tick().await {
                tracing::error!("Alpha tick error: {e}");
            }

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(self.config.scan_interval_secs)) => {},
                _ = shutdown.changed() => { break; }
            }
        }

        self.state = StrategyState::Stopped;
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        self.positions
            .save(&self.config.data_dir)
            .map_err(|e| FlowpilotError::Strategy(format!("failed to save positions: {e}")))?;

        let (total_pnl, open, closed, win_rate) = self.positions.summary();
        tracing::info!(
            "Alpha teardown complete. Total P&L: ${}, Open: {}, Closed: {}, Win rate: {:.1}%",
            total_pnl,
            open,
            closed,
            win_rate * 100.0,
        );

        self.state = StrategyState::Stopped;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AlphaConfig;
    use crate::positions::PositionManager;
    use crate::types::{MockSafetyGate, MockSwapExecutor, MockTokenScanner};
    use rust_decimal_macros::dec;

    /// Stub RiskGate that always approves orders.
    struct StubRiskGate;

    #[async_trait]
    impl RiskGate for StubRiskGate {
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

    fn test_config() -> AlphaConfig {
        AlphaConfig {
            enabled: true,
            scan_interval_secs: 300,
            max_positions: 4,
            position_size_usd: dec!(5.00),
            seed_budget_usd: dec!(20.00),
            min_liquidity_usd: dec!(10_000),
            min_volume_24h: dec!(5_000),
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15),
            take_profit_pct: dec!(100),
            max_position_age_hours: 48,
            tokensafe_url: "http://localhost:3000".into(),
            jupiter_api_key: None,
            data_dir: "data".into(),
            tokensafe_enabled: true,
        }
    }

    fn make_strategy(config: AlphaConfig) -> AlphaStrategy {
        let positions = PositionManager::new(config.clone());
        let risk_gate: Arc<RwLock<dyn RiskGate>> = Arc::new(RwLock::new(StubRiskGate));
        AlphaStrategy::new(
            config,
            Box::new(MockTokenScanner::new()),
            Box::new(MockSafetyGate::new()),
            Box::new(MockSwapExecutor::new()),
            positions,
            risk_gate,
        )
    }

    // ── build_portfolio — no positions ─────────────────────────────────

    #[test]
    fn build_portfolio_empty() {
        let config = test_config();
        let strategy = make_strategy(config.clone());
        let portfolio = strategy.build_portfolio();

        // No positions: total_value = available_budget (20) + 0 current_value
        assert_eq!(portfolio.total_value_usd, config.seed_budget_usd);
        assert_eq!(portfolio.current_drawdown_pct, Decimal::ZERO);
    }

    // ── build_portfolio — with positions at entry price ────────────────

    #[test]
    fn build_portfolio_with_positions_no_drawdown() {
        let config = test_config();
        let mut strategy = make_strategy(config.clone());

        // Open a position: $5 invested, 5 tokens at $1.00
        strategy.positions.open_position(
            "MINT_A".to_string(),
            "AAA".to_string(),
            dec!(1.00),
            dec!(5.00),
            dec!(5.0),
            9,
        );

        let portfolio = strategy.build_portfolio();

        // available_budget = 20 - 5 = 15
        // current_value = 5.0 tokens * $1.00 = $5.00
        // total_value = 15 + 5 = 20
        assert_eq!(portfolio.total_value_usd, dec!(20.00));
        // invested = 5.00, current_value = 5.00, drawdown = 0
        assert_eq!(portfolio.current_drawdown_pct, Decimal::ZERO);
    }

    // ── build_portfolio — with drawdown ───────────────────────────────

    #[test]
    fn build_portfolio_with_drawdown() {
        let config = test_config();
        let mut strategy = make_strategy(config);

        // Open position: $5 invested, 5 tokens at $1.00
        strategy.positions.open_position(
            "MINT_A".to_string(),
            "AAA".to_string(),
            dec!(1.00),
            dec!(5.00),
            dec!(5.0),
            9,
        );

        // Price drops to $0.80 — 20% drawdown on invested capital
        strategy.positions.update_price("MINT_A", dec!(0.80));

        let portfolio = strategy.build_portfolio();

        // available_budget = 20 - 5 = 15
        // current_value = 5.0 * 0.80 = 4.00
        // total_value = 15 + 4 = 19
        assert_eq!(portfolio.total_value_usd, dec!(19.00));
        // drawdown = (invested - current_value) / invested * 100
        // = (5.00 - 4.00) / 5.00 * 100 = 20
        assert_eq!(portfolio.current_drawdown_pct, dec!(20));
    }

    // ── build_portfolio — gain means no drawdown ──────────────────────

    #[test]
    fn build_portfolio_gain_no_drawdown() {
        let config = test_config();
        let mut strategy = make_strategy(config);

        strategy.positions.open_position(
            "MINT_A".to_string(),
            "AAA".to_string(),
            dec!(1.00),
            dec!(5.00),
            dec!(5.0),
            9,
        );

        // Price goes up to $1.50 — a gain, not a drawdown
        strategy.positions.update_price("MINT_A", dec!(1.50));

        let portfolio = strategy.build_portfolio();

        // current_value = 5.0 * 1.50 = 7.50
        // invested = 5.00, current_value > invested → raw drawdown negative → clamped to 0
        assert_eq!(portfolio.current_drawdown_pct, Decimal::ZERO);
        // total_value = 15 (budget) + 7.50 = 22.50
        assert_eq!(portfolio.total_value_usd, dec!(22.50));
    }

    // ── Strategy trait basics ─────────────────────────────────────────

    #[test]
    fn strategy_name() {
        let strategy = make_strategy(test_config());
        assert_eq!(strategy.name(), "alpha");
    }

    #[test]
    fn strategy_risk_profile() {
        let strategy = make_strategy(test_config());
        assert_eq!(strategy.risk_profile(), RiskProfile::High);
    }

    #[test]
    fn strategy_initial_state() {
        let strategy = make_strategy(test_config());
        assert_eq!(strategy.current_state(), StrategyState::Initializing);
    }
}
