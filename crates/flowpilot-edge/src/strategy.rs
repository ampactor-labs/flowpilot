//! Core edge strategy: scan -> score -> safety -> buy -> place triggers -> manage.
//!
//! Main loop (simpler than alpha because exits are on-chain):
//! 1. Check trigger fills (partial exits)
//! 2. Update trailing stops for positions at new highs
//! 3. Age check: force-close expired positions
//! 4. Circuit breaker: halt entries if portfolio drawdown too large
//! 5. Scan for new entries if slots available
//! 6. Persist state

use std::time::Duration;

use async_trait::async_trait;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tracing::{error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Strategy;
use flowpilot_core::types::{RiskProfile, StrategyState};

use crate::config::EdgeConfig;
use crate::copy_trader::CopyTrader;
use crate::positions::EdgePositionManager;
use crate::scoring;
use crate::types::{
    CloseReason, SafetyGate, SwapExecutor, SwapOrder, TokenScanner, TriggerManager,
    TriggerOrderStatus, USDC_MINT,
};

/// Edge trading strategy with on-chain exits and multi-source scoring.
pub struct EdgeStrategy {
    config: EdgeConfig,
    scanner: Box<dyn TokenScanner>,
    safety: Box<dyn SafetyGate>,
    executor: Box<dyn SwapExecutor>,
    trigger: Box<dyn TriggerManager>,
    positions: EdgePositionManager,
    copy_trader: CopyTrader,
    state: StrategyState,
}

impl EdgeStrategy {
    /// Create a new edge strategy with all dependencies injected.
    pub fn new(
        config: EdgeConfig,
        scanner: Box<dyn TokenScanner>,
        safety: Box<dyn SafetyGate>,
        executor: Box<dyn SwapExecutor>,
        trigger: Box<dyn TriggerManager>,
        positions: EdgePositionManager,
        copy_trader: CopyTrader,
    ) -> Self {
        Self {
            config,
            scanner,
            safety,
            executor,
            trigger,
            positions,
            copy_trader,
            state: StrategyState::Initializing,
        }
    }

    /// Execute one full cycle.
    async fn tick(&mut self) -> anyhow::Result<()> {
        // 1. CHECK TRIGGER FILLS
        self.check_trigger_fills().await;

        // 2. UPDATE TRAILING STOPS for positions at new highs
        self.update_prices_and_trailing_stops().await;

        // 3. AGE CHECK: force-close expired positions
        self.check_age_expired().await;

        // 4. CIRCUIT BREAKER: halt if portfolio drawdown too large
        let circuit_breaker_active = self.check_circuit_breaker();

        // 5. SCAN FOR NEW ENTRIES
        if !circuit_breaker_active {
            self.scan_and_enter().await;
        }

        // 6. PERSIST
        if let Err(e) = self.positions.save() {
            error!("failed to save positions: {e}");
        }

        Ok(())
    }

    /// Step 1: Query trigger API for filled orders, update positions.
    async fn check_trigger_fills(&mut self) {
        let open_positions: Vec<_> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.id.clone(), p.trigger_orders.clone()))
            .collect();

        for (pos_id, trigger_orders) in open_positions {
            for order in &trigger_orders {
                if order.status != TriggerOrderStatus::Open {
                    continue;
                }

                // Query the trigger API for this order's current status
                match self.trigger.get_open_orders().await {
                    Ok(api_orders) => {
                        let still_open = api_orders.iter().any(|o| o.order_id == order.order_id);
                        if !still_open && order.status == TriggerOrderStatus::Open {
                            // Order was filled (no longer in open orders)
                            let usd_received = Decimal::from(order.amount) * order.target_price;

                            info!(
                                position = %pos_id,
                                order = %order.order_id,
                                tier = ?order.tier,
                                usd = %usd_received,
                                "trigger order filled"
                            );

                            self.positions.record_trigger_fill(
                                &pos_id,
                                &order.order_id,
                                usd_received,
                                format!("trigger-fill-{}", order.order_id),
                            );
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to query trigger orders");
                        break; // Don't spam API on failure
                    }
                }
            }
        }
    }

    /// Step 2: Update prices for all open positions, update trailing stops.
    async fn update_prices_and_trailing_stops(&mut self) {
        let open_mints: Vec<(String, String)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.id.clone(), p.mint.clone()))
            .collect();

        for (id, mint) in &open_mints {
            // Update price
            match self.executor.get_price(mint).await {
                Ok(price) => {
                    let price_dec = Decimal::try_from(price).unwrap_or(Decimal::ZERO);
                    self.positions.update_price(mint, price_dec);
                }
                Err(e) => {
                    warn!(mint, error = %e, "failed to get price");
                    continue;
                }
            }

            // Check if trailing stop needs updating
            if let Some((new_floor, old_order_id)) = self.positions.should_update_trailing_stop(id)
            {
                let open = self.positions.open_positions();
                let pos = open.iter().find(|p| p.id == *id);
                let remaining = pos.map(|p| p.remaining_tokens).unwrap_or(Decimal::ZERO);
                let remaining_u64 = remaining.to_u64().unwrap_or(0);

                match self
                    .trigger
                    .update_trailing_stop(&old_order_id, mint, remaining_u64, new_floor)
                    .await
                {
                    Ok(new_order) => {
                        self.positions
                            .update_trailing_stop_order(id, &old_order_id, new_order);
                        info!(
                            position = %id,
                            %new_floor,
                            "trailing stop raised"
                        );
                    }
                    Err(e) => {
                        warn!(position = %id, error = %e, "failed to update trailing stop");
                    }
                }
            }
        }
    }

    /// Step 3: Force-close positions past max age.
    async fn check_age_expired(&mut self) {
        let expired_ids: Vec<(String, String)> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| self.positions.check_age_expired(&p.id))
            .map(|p| (p.id.clone(), p.mint.clone()))
            .collect();

        for (id, mint) in expired_ids {
            // Cancel all open trigger orders for this position
            let orders: Vec<String> = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| {
                    p.trigger_orders
                        .iter()
                        .filter(|o| o.status == TriggerOrderStatus::Open)
                        .map(|o| o.order_id.clone())
                        .collect()
                })
                .unwrap_or_default();

            for order_id in &orders {
                if let Err(e) = self.trigger.cancel_order(order_id).await {
                    warn!(order_id, error = %e, "failed to cancel trigger order");
                }
            }

            // Market sell remaining tokens
            let remaining = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.remaining_tokens)
                .unwrap_or(Decimal::ZERO);

            if remaining > Decimal::ZERO {
                let token_lamports = remaining.to_u64().unwrap_or(0);
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: token_lamports,
                    slippage_bps: Some(self.config.max_slippage_bps),
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        info!(
                            position = %id,
                            mint = %mint,
                            sig = %result.signature,
                            "age-expired position force-closed"
                        );
                    }
                    Err(e) => {
                        error!(position = %id, error = %e, "failed to force-close position");
                    }
                }
            }

            self.positions.close_position(&id, CloseReason::AgeExpired);
        }
    }

    /// Step 4: Check portfolio circuit breaker.
    fn check_circuit_breaker(&self) -> bool {
        let portfolio_value = self.positions.estimate_portfolio_value();
        let invested = self.positions.total_invested();

        if invested <= Decimal::ZERO {
            return false;
        }

        let drawdown_pct = (invested - portfolio_value) / invested * dec!(100);
        if drawdown_pct >= self.config.circuit_breaker_pct {
            warn!(
                %drawdown_pct,
                threshold = %self.config.circuit_breaker_pct,
                "circuit breaker active — skipping new entries"
            );
            return true;
        }

        false
    }

    /// Step 5: Scan for new entries, score, safety-check, buy, place triggers.
    async fn scan_and_enter(&mut self) {
        let available_slots = self
            .config
            .max_positions
            .saturating_sub(self.positions.open_count());
        if available_slots == 0 {
            return;
        }

        let available_usdc = self.config.total_budget_usd - self.positions.total_invested();
        if available_usdc <= Decimal::ZERO {
            return;
        }

        // Scan from all sources
        let mut candidates = match self.scanner.scan().await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "scanner failed");
                Vec::new()
            }
        };

        // Add copy trade signals (if enabled)
        match self.copy_trader.check_wallet_activity().await {
            Ok(copy_signals) => {
                for mut signal in copy_signals {
                    signal.signal_score = scoring::score_candidate(&signal);
                    candidates.push(signal);
                }
            }
            Err(e) => {
                warn!(error = %e, "copy trader failed");
            }
        }

        // Sort by signal score
        candidates.sort_by(|a, b| {
            b.signal_score
                .partial_cmp(&a.signal_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Filter: min score, not already held
        candidates.retain(|c| {
            c.signal_score >= self.config.min_signal_score && !self.positions.has_position(&c.mint)
        });

        info!(
            candidates = candidates.len(),
            slots = available_slots,
            "scanning for entries"
        );

        let mut entries_made = 0;
        for candidate in candidates.iter().take(available_slots) {
            // Safety gate (triple check)
            let safety = match self.safety.check(&candidate.mint, Some(candidate)).await {
                Ok(s) => s,
                Err(e) => {
                    warn!(
                        mint = %candidate.mint,
                        error = %e,
                        "safety check failed"
                    );
                    continue;
                }
            };

            if !safety.is_safe {
                info!(
                    symbol = %candidate.symbol,
                    mint = %candidate.mint,
                    risk_score = safety.risk_score,
                    warnings = ?safety.shield_warnings,
                    "safety rejected"
                );
                // Rate limit between Tokensafe calls
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }

            // Calculate position size (dynamic compounding)
            let remaining_usdc = self.config.total_budget_usd - self.positions.total_invested();
            let position_size = self.positions.calculate_position_size(remaining_usdc);
            if position_size < dec!(1) {
                info!("insufficient budget for entry");
                break;
            }

            // Execute buy: USDC -> token
            let amount_lamports = (position_size * dec!(1_000_000)).to_u64().unwrap_or(0);
            let order = SwapOrder {
                input_mint: USDC_MINT.to_string(),
                output_mint: candidate.mint.clone(),
                amount_lamports,
                slippage_bps: Some(self.config.max_slippage_bps),
            };

            let swap_result = match self.executor.execute_swap(&order).await {
                Ok(r) => r,
                Err(e) => {
                    error!(
                        symbol = %candidate.symbol,
                        error = %e,
                        "swap execution failed"
                    );
                    continue;
                }
            };

            let token_amount: Decimal = swap_result.out_amount.parse().unwrap_or(Decimal::ZERO);

            let entry_price = if token_amount > Decimal::ZERO {
                position_size / token_amount
            } else {
                Decimal::ZERO
            };

            // Open position (without triggers for now)
            let mut pos = self.positions.open_position(
                candidate.mint.clone(),
                candidate.symbol.clone(),
                entry_price,
                position_size,
                token_amount,
                Vec::new(),
            );

            // Place graduated exit orders on-chain
            match self.trigger.place_graduated_exits(&pos).await {
                Ok(trigger_orders) => {
                    // Update position with trigger order refs
                    pos.trigger_orders = trigger_orders;
                }
                Err(e) => {
                    warn!(
                        symbol = %candidate.symbol,
                        error = %e,
                        "failed to place graduated exits"
                    );
                }
            }

            // Place initial trailing stop
            let stop_floor =
                entry_price * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
            let remaining_u64 = token_amount.to_u64().unwrap_or(0);
            match self
                .trigger
                .place_stop_loss(&candidate.mint, remaining_u64, stop_floor)
                .await
            {
                Ok(stop_order) => {
                    pos.trigger_orders.push(stop_order);
                }
                Err(e) => {
                    warn!(error = %e, "failed to place trailing stop");
                }
            }

            info!(
                symbol = %candidate.symbol,
                mint = %candidate.mint,
                entry_price = %entry_price,
                position_size = %position_size,
                tokens = %token_amount,
                sig = %swap_result.signature,
                score = candidate.signal_score,
                source = ?candidate.source,
                triggers = pos.trigger_orders.len(),
                "ENTERED position"
            );

            entries_made += 1;
        }

        if entries_made > 0 {
            info!(entries = entries_made, "new positions opened");
        }
    }
}

#[async_trait]
impl Strategy for EdgeStrategy {
    fn name(&self) -> &str {
        "edge"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::High
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        self.positions
            .load()
            .map_err(|e| FlowpilotError::Config(format!("failed to load positions: {e}")))?;

        let (_, open, closed, win_rate) = self.positions.summary();
        info!(
            budget = %self.config.total_budget_usd,
            max_positions = self.config.max_positions,
            open,
            closed,
            win_rate = format!("{:.1}%", win_rate * 100.0),
            paper = self.config.paper_mode,
            "edge strategy initialized"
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
                error!("edge tick error: {e}");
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
            .save()
            .map_err(|e| FlowpilotError::Strategy(format!("failed to save positions: {e}")))?;

        let (total_pnl, open, closed, win_rate) = self.positions.summary();
        info!(
            total_pnl = %total_pnl,
            open,
            closed,
            win_rate = format!("{:.1}%", win_rate * 100.0),
            "edge teardown complete"
        );

        self.state = StrategyState::Stopped;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.state
    }
}
