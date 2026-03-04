//! Core edge strategy: scan -> score -> safety -> buy -> place triggers -> manage.
//!
//! Main loop (simpler than alpha because exits are on-chain):
//! 1. Check trigger fills (partial exits)
//! 2. Update trailing stops for positions at new highs
//! 3. Age check: force-close expired positions
//! 4. Circuit breaker: halt entries if portfolio drawdown too large
//! 5. Scan for new entries if slots available
//! 6. Persist state

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::{Notifier, RiskGate, Strategy};
use flowpilot_core::types::{
    Alert, NewOrder, OrderSide, OrderType, Portfolio, RiskDecision, RiskProfile, StrategyState,
    Trade, TradePair,
};
use flowpilot_solana::SolanaClient;
use solana_sdk::pubkey::Pubkey;

use crate::config::EdgeConfig;
use crate::copy_trader::CopyTrader;
use crate::positions::EdgePositionManager;
use crate::scoring;
use crate::types::{
    CloseReason, NewPosition, Position, PositionStatus, SafetyGate, SwapExecutor, SwapOrder,
    TokenScanner, TriggerManager, TriggerOrderStatus, USDC_MINT,
};

/// Injected dependencies for EdgeStrategy construction.
pub struct EdgeDeps {
    pub scanner: Box<dyn TokenScanner>,
    pub safety: Box<dyn SafetyGate>,
    pub executor: Box<dyn SwapExecutor>,
    pub trigger: Box<dyn TriggerManager>,
    pub copy_trader: CopyTrader,
    pub risk_gate: Arc<RwLock<dyn RiskGate>>,
    pub notifier: Option<Arc<dyn Notifier>>,
    pub sol_client: Option<SolanaClient>,
    pub wallet_pubkey: Option<Pubkey>,
}

/// Edge trading strategy with on-chain exits and multi-source scoring.
pub struct EdgeStrategy {
    config: EdgeConfig,
    scanner: Box<dyn TokenScanner>,
    safety: Box<dyn SafetyGate>,
    executor: Box<dyn SwapExecutor>,
    trigger: Box<dyn TriggerManager>,
    positions: EdgePositionManager,
    copy_trader: CopyTrader,
    risk_gate: Arc<RwLock<dyn RiskGate>>,
    notifier: Option<Arc<dyn Notifier>>,
    sol_client: Option<SolanaClient>,
    wallet_pubkey: Option<Pubkey>,
    gas_alert_sent: bool,
    state: StrategyState,
}

impl EdgeStrategy {
    /// Create a new edge strategy with all dependencies injected.
    pub fn new(config: EdgeConfig, positions: EdgePositionManager, deps: EdgeDeps) -> Self {
        Self {
            config,
            scanner: deps.scanner,
            safety: deps.safety,
            executor: deps.executor,
            trigger: deps.trigger,
            positions,
            copy_trader: deps.copy_trader,
            risk_gate: deps.risk_gate,
            notifier: deps.notifier,
            sol_client: deps.sol_client,
            wallet_pubkey: deps.wallet_pubkey,
            gas_alert_sent: false,
            state: StrategyState::Initializing,
        }
    }

    /// Send a notification (no-op if notifier not configured).
    async fn notify(&self, alert: Alert) {
        if let Some(ref notifier) = self.notifier
            && let Err(e) = notifier.send_alert(alert).await {
                warn!(error = %e, "failed to send notification");
            }
    }

    /// Check SOL gas balance. Returns true if sufficient, false if below reserve.
    /// Sends a Telegram alert on first breach (resets when balance recovers).
    async fn check_gas_balance(&mut self) -> bool {
        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return true, // No RPC configured (paper-only), assume OK
        };

        let balance = match client.balance_sol(pubkey).await {
            Ok(b) => b,
            Err(e) => {
                warn!(error = %e, "failed to check SOL gas balance, proceeding anyway");
                return true; // Don't block on RPC errors
            }
        };

        let reserve = Decimal::try_from(self.config.min_sol_reserve).unwrap_or(dec!(0.05));
        if balance < reserve {
            if !self.gas_alert_sent {
                warn!(
                    %balance,
                    reserve = %reserve,
                    "SOL gas balance below reserve — pausing new entries"
                );
                self.notify(Alert::warning(
                    "EDGE GAS LOW",
                    format!(
                        "SOL balance {:.4} < {:.2} reserve. New entries paused. Send SOL to {}",
                        balance, reserve, pubkey
                    ),
                ))
                .await;
                self.gas_alert_sent = true;
            }
            return false;
        }

        // Balance recovered — reset alert flag
        if self.gas_alert_sent {
            info!(%balance, "SOL gas balance recovered above reserve");
            self.gas_alert_sent = false;
        }
        true
    }

    /// Build a minimal portfolio snapshot for risk gate checks.
    fn build_portfolio(&self) -> Portfolio {
        let portfolio_value = self.positions.estimate_portfolio_value();
        let invested = self.positions.total_invested();
        let effective = self.positions.effective_budget();

        let mut portfolio = Portfolio::new();
        portfolio.total_value_usd = portfolio_value + (effective - invested).max(Decimal::ZERO);
        if invested > Decimal::ZERO {
            let drawdown = (invested - portfolio_value) / invested * dec!(100);
            portfolio.current_drawdown_pct = drawdown.max(Decimal::ZERO);
        }
        portfolio
    }

    /// Execute one full cycle.
    async fn tick(&mut self) -> anyhow::Result<()> {
        // 1. CHECK TRIGGER FILLS
        self.check_trigger_fills().await;

        // 1b. RETRY EXIT PLACEMENT for positions that failed on entry
        let needs_exits: Vec<Position> = self.positions.positions_needing_exits();
        for position in needs_exits {
            let retry_count = self.positions.increment_exit_retry(&position.id);
            if retry_count > 10 {
                // Too many retries — force-sell via market swap
                error!(
                    symbol = %position.symbol,
                    retries = retry_count,
                    "exit placement retry limit exceeded, force-selling position"
                );
                self.notify(Alert::critical(
                    "EDGE FORCE-SELL",
                    format!(
                        "{} exit placement failed {}x, force-selling",
                        position.symbol, retry_count
                    ),
                ))
                .await;
                let raw_amount = (position.remaining_tokens
                    * Decimal::from(10u64.pow(position.token_decimals as u32)))
                .to_u64()
                .unwrap_or(0);
                if raw_amount > 0 {
                    let order = SwapOrder {
                        input_mint: position.mint.clone(),
                        output_mint: USDC_MINT.to_string(),
                        amount_lamports: raw_amount,
                        slippage_bps: Some(self.config.max_slippage_bps),
                        output_decimals: Some(6),
                    };
                    match self.executor.execute_swap(&order).await {
                        Ok(r) => {
                            info!(
                                symbol = %position.symbol,
                                sig = %r.signature,
                                "force-sold position after exit retry limit"
                            );
                            self.positions.close_position(
                                &position.id,
                                CloseReason::ExitPlacementRollbackFailed,
                            );
                        }
                        Err(e) => {
                            error!(
                                symbol = %position.symbol,
                                error = %e,
                                "force-sell also failed, position stuck"
                            );
                        }
                    }
                } else {
                    self.positions
                        .close_position(&position.id, CloseReason::ExitPlacementRollbackFailed);
                }
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after force-sell");
                }
                continue;
            }

            match self.trigger.place_graduated_exits(&position).await {
                Ok(orders) => {
                    self.positions.attach_trigger_orders(&position.id, orders);
                    self.positions
                        .set_status(&position.id, PositionStatus::Open);
                    info!(symbol = %position.symbol, "retry: exit orders placed");
                }
                Err(e) => {
                    warn!(
                        symbol = %position.symbol,
                        error = %e,
                        retry = retry_count,
                        "retry: exit placement still failing"
                    );
                }
            }
        }

        // 2. UPDATE TRAILING STOPS for positions at new highs
        self.update_prices_and_trailing_stops().await;

        // 2b. PAPER TRIGGER SIMULATION: check simulated fills
        {
            let mut price_map = std::collections::HashMap::new();
            for pos in self.positions.open_positions() {
                if let Ok(price_f64) = pos.current_price.to_f64().ok_or(()) {
                    price_map.insert(pos.mint.clone(), price_f64);
                }
            }
            let filled = self.trigger.check_simulated_fills(&price_map).await;
            for order in filled {
                // Find the position that owns this order
                let pos_info: Option<(String, u8)> = self
                    .positions
                    .open_positions()
                    .iter()
                    .find(|p| {
                        p.trigger_orders
                            .iter()
                            .any(|o| o.order_id == order.order_id)
                    })
                    .map(|p| (p.id.clone(), p.token_decimals));

                if let Some((pos_id, token_decimals)) = pos_info {
                    let human_tokens = Decimal::from(order.amount)
                        / Decimal::from(10u64.pow(token_decimals as u32));
                    let usd_received = human_tokens * order.target_price;

                    info!(
                        position = %pos_id,
                        order = %order.order_id,
                        tier = ?order.tier,
                        usd = %usd_received,
                        "paper trigger fill"
                    );

                    self.positions.record_trigger_fill(
                        &pos_id,
                        &order.order_id,
                        usd_received,
                        format!("paper-fill-{}", order.order_id),
                    );
                }
            }
        }

        // 3. AGE CHECK: force-close expired positions
        self.check_age_expired().await;

        // 4. CIRCUIT BREAKER: halt if portfolio drawdown too large
        let circuit_breaker_active = self.check_circuit_breaker().await;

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

    /// Step 1: Query trigger API once for all open orders, detect fills by absence.
    async fn check_trigger_fills(&mut self) {
        // Fetch all open orders in a single API call (prevents N+1 queries).
        let api_orders = match self.trigger.open_orders().await {
            Ok(orders) => orders,
            Err(e) => {
                warn!(error = %e, "failed to query trigger orders");
                return;
            }
        };
        let open_order_ids: std::collections::HashSet<String> =
            api_orders.iter().map(|o| o.order_id.clone()).collect();

        let open_positions: Vec<_> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.id.clone(), p.token_decimals, p.trigger_orders.clone()))
            .collect();

        for (pos_id, pos_decimals, trigger_orders) in open_positions {
            for order in &trigger_orders {
                if order.status != TriggerOrderStatus::Open {
                    continue;
                }

                // If our tracked order is no longer in the open set, it was filled.
                if !open_order_ids.contains(&order.order_id) {
                    let human_tokens =
                        Decimal::from(order.amount) / Decimal::from(10u64.pow(pos_decimals as u32));
                    let usd_received = human_tokens * order.target_price;

                    info!(
                        position = %pos_id,
                        order = %order.order_id,
                        tier = ?order.tier,
                        usd = %usd_received,
                        "trigger order filled"
                    );
                    self.notify(Alert::info(
                        format!(
                            "EDGE {:?}",
                            order
                                .tier
                                .as_ref()
                                .unwrap_or(&crate::types::ExitTier::TrailingStop)
                        ),
                        format!("{} ${:.2}", order.mint, usd_received),
                    ))
                    .await;

                    self.positions.record_trigger_fill(
                        &pos_id,
                        &order.order_id,
                        usd_received,
                        format!("trigger-fill-{}", order.order_id),
                    );

                    // Eager save after trigger fill
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after trigger fill");
                    }

                    // Record sell trade in risk manager
                    let exit_price = if order.amount > 0 {
                        usd_received / Decimal::from(order.amount)
                    } else {
                        Decimal::ZERO
                    };
                    let trade = Trade {
                        id: format!("trigger-fill-{}", order.order_id),
                        order_id: order.order_id.clone(),
                        pair: TradePair::new(&order.mint, "USDC"),
                        side: OrderSide::Sell,
                        price: exit_price,
                        quantity: Decimal::from(order.amount),
                        fee: Decimal::ZERO,
                        fee_asset: "USDC".into(),
                        timestamp: Utc::now(),
                        strategy: "edge".into(),
                    };
                    self.risk_gate.write().await.record_trade(&trade);
                }
            }
        }
    }

    /// Step 2: Update prices for all open positions, update trailing stops.
    async fn update_prices_and_trailing_stops(&mut self) {
        let open_mints: Vec<(String, String, u8)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.id.clone(), p.mint.clone(), p.token_decimals))
            .collect();

        for (id, mint, pos_decimals) in &open_mints {
            // Update price
            match self.executor.price(mint).await {
                Ok(price) => match Decimal::try_from(price) {
                    Ok(price_dec) if price_dec > Decimal::ZERO => {
                        self.positions.update_price(mint, price_dec);
                    }
                    Ok(_) => {
                        warn!(mint, "price is zero, skipping update");
                    }
                    Err(e) => {
                        warn!(mint, error = %e, "failed to convert price, skipping");
                    }
                },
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
                let raw_amount = (remaining * Decimal::from(10u64.pow(*pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    warn!(position = %id, "computed zero raw_amount for trailing stop update, skipping");
                    continue;
                }

                match self
                    .trigger
                    .update_trailing_stop(&old_order_id, mint, raw_amount, new_floor, *pos_decimals)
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
        let expired_ids: Vec<(String, String, u8)> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| self.positions.check_age_expired(&p.id))
            .map(|p| (p.id.clone(), p.mint.clone(), p.token_decimals))
            .collect();

        for (id, mint, pos_decimals) in expired_ids {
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
                let raw_amount = (remaining * Decimal::from(10u64.pow(pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    warn!(position = %id, "computed zero raw_amount for age-expired close, closing without sell");
                    self.positions.close_position(&id, CloseReason::AgeExpired);
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after age-expired close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.max_slippage_bps),
                    output_decimals: Some(6), // selling to USDC
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        info!(
                            position = %id,
                            mint = %mint,
                            sig = %result.signature,
                            "age-expired position force-closed"
                        );
                        self.notify(Alert::warning(
                            "EDGE EXPIRED",
                            format!(
                                "{} force-closed after {}h",
                                mint, self.config.max_position_age_hours
                            ),
                        ))
                        .await;

                        // Only close after successful force-sell
                        self.positions.close_position(&id, CloseReason::AgeExpired);

                        // Eager save after closing
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after age-expired close");
                        }

                        // Record sell trade in risk manager
                        let usd_received: Decimal =
                            result.out_amount.parse().unwrap_or(Decimal::ZERO);
                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-age-expired-{}", id),
                            pair: TradePair::new("TOKEN", "USDC"),
                            side: OrderSide::Sell,
                            price: exit_price,
                            quantity: remaining,
                            fee: Decimal::ZERO,
                            fee_asset: "USDC".into(),
                            timestamp: Utc::now(),
                            strategy: "edge".into(),
                        };
                        self.risk_gate.write().await.record_trade(&trade);
                    }
                    Err(e) => {
                        error!(
                            position = %id,
                            error = %e,
                            "failed to force-close position, will retry next tick"
                        );
                        // Do NOT close — position stays open for retry
                    }
                }
            } else {
                // No remaining tokens, just close
                self.positions.close_position(&id, CloseReason::AgeExpired);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after age-expired close");
                }
            }
        }
    }

    /// Step 4: Check portfolio circuit breaker.
    async fn check_circuit_breaker(&self) -> bool {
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
            self.notify(Alert::warning(
                "EDGE HALTED",
                format!(
                    "drawdown {:.1}% >= {:.1}% threshold",
                    drawdown_pct, self.config.circuit_breaker_pct
                ),
            ))
            .await;
            return true;
        }

        false
    }

    /// Step 5: Scan for new entries, score, safety-check, buy, place triggers.
    async fn scan_and_enter(&mut self) {
        // Pre-flight: check SOL gas balance
        if !self.check_gas_balance().await {
            return;
        }

        let dynamic_max = self.positions.dynamic_max_positions();
        let available_slots = dynamic_max.saturating_sub(self.positions.open_count());
        if available_slots == 0 {
            return;
        }

        let effective = self.positions.effective_budget();
        let available_usdc = effective - self.positions.total_invested();
        if available_usdc <= Decimal::ZERO {
            return;
        }

        // Scan from all sources
        let mut candidates = match self.scanner.scan().await {
            Ok(c) => c,
            Err(e) => {
                error!(error = %e, "scanner failed, skipping entries this tick");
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

        // Duplicate mint guard: skip mints with any open or NeedsExitPlacement position
        let held_mints: HashSet<String> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.mint.clone())
            .collect();

        // Filter: min score, not already held (including NeedsExitPlacement)
        candidates.retain(|c| {
            if c.signal_score < self.config.min_signal_score {
                debug!(
                    mint = %c.mint,
                    symbol = %c.symbol,
                    score = c.signal_score,
                    min = self.config.min_signal_score,
                    "candidate below min score"
                );
                return false;
            }
            if held_mints.contains(&c.mint) {
                return false;
            }
            true
        });

        info!(
            candidates = candidates.len(),
            slots = available_slots,
            effective_budget = %effective,
            dynamic_max = dynamic_max,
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
                    can_sell = ?safety.can_sell,
                    has_liquidity = safety.has_liquidity,
                    authorities_renounced = safety.authorities_renounced,
                    token_age_hours = ?safety.token_age_hours,
                    data_confidence = ?safety.data_confidence,
                    warnings = ?safety.shield_warnings,
                    "safety rejected"
                );
                // Rate limit between Tokensafe calls
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }

            // Calculate position size (dynamic compounding + bounds + liquidity cap)
            let remaining_usdc = effective - self.positions.total_invested();
            let pool_liquidity = Decimal::try_from(candidate.liquidity_usd).ok();
            let position_size = self
                .positions
                .calculate_position_size(remaining_usdc, pool_liquidity);
            if position_size == Decimal::ZERO {
                info!(
                    symbol = %candidate.symbol,
                    remaining_usdc = %remaining_usdc,
                    pool_liquidity = candidate.liquidity_usd,
                    min_position_usd = %self.config.min_position_usd,
                    "position size below minimum, skipping"
                );
                continue;
            }

            // Risk gate check before entry
            let portfolio = self.build_portfolio();
            let risk_order = NewOrder {
                pair: TradePair::new(&candidate.symbol, "USDC"),
                side: OrderSide::Buy,
                order_type: OrderType::Market,
                price: None,
                quantity: position_size,
                client_order_id: format!("edge-{}", uuid::Uuid::new_v4()),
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
                    warn!(
                        symbol = %candidate.symbol,
                        %reason,
                        "risk gate rejected edge entry"
                    );
                    continue;
                }
                RiskDecision::ReduceSize { max_quantity } => {
                    warn!(
                        symbol = %candidate.symbol,
                        %max_quantity,
                        "risk gate wants size reduction, skipping"
                    );
                    continue;
                }
            }

            // Execute buy: USDC -> token
            let amount_lamports = (position_size * dec!(1_000_000)).to_u64().unwrap_or(0);
            if amount_lamports == 0 {
                warn!(symbol = %candidate.symbol, "computed zero amount_lamports for entry, skipping");
                continue;
            }
            let order = SwapOrder {
                input_mint: USDC_MINT.to_string(),
                output_mint: candidate.mint.clone(),
                amount_lamports,
                slippage_bps: Some(self.config.max_slippage_bps),
                output_decimals: Some(candidate.decimals),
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

            // Normalize swap output: Jupiter returns raw lamports, convert to human units
            let raw_amount: Decimal = match swap_result.out_amount.parse::<Decimal>() {
                Ok(amt) if amt > Decimal::ZERO => amt,
                Ok(_) => {
                    error!(
                        symbol = %candidate.symbol,
                        out_amount = %swap_result.out_amount,
                        "swap returned zero tokens"
                    );
                    continue;
                }
                Err(e) => {
                    error!(
                        symbol = %candidate.symbol,
                        out_amount = %swap_result.out_amount,
                        error = %e,
                        "failed to parse swap out_amount"
                    );
                    continue;
                }
            };
            let divisor = Decimal::from(10u64.pow(candidate.decimals as u32));
            let token_amount = raw_amount / divisor; // Now in human units
            let entry_price = position_size / token_amount; // Now USD/token

            // ── Adaptive exit strategy ──
            // Decide exit mode based on position value vs Jupiter minimums
            let exit_mode = self.positions.exit_mode(position_size);

            let mut trigger_orders = Vec::new();
            let mut exit_placement_ok = true;

            // Build a temporary position for trigger placement
            let temp_pos = crate::types::Position {
                id: String::new(), // placeholder
                mint: candidate.mint.clone(),
                symbol: candidate.symbol.clone(),
                entry_price,
                entry_amount_usd: position_size,
                token_amount,
                remaining_tokens: token_amount,
                token_decimals: candidate.decimals,
                current_price: entry_price,
                highest_price: entry_price,
                pnl_pct: Decimal::ZERO,
                trigger_orders: Vec::new(),
                partial_exits: Vec::new(),
                opened_at: Utc::now().timestamp(),
                status: crate::types::PositionStatus::Open,
                exit_retry_count: 0,
            };

            match exit_mode {
                "graduated" => {
                    // Full 3-tier graduated exits
                    match self.trigger.place_graduated_exits(&temp_pos).await {
                        Ok(orders) => trigger_orders.extend(orders),
                        Err(e) => {
                            warn!(symbol = %candidate.symbol, error = %e, "failed to place graduated exits");
                            exit_placement_ok = false;
                        }
                    }
                }
                "simple" => {
                    // Single TP: sell 100% at TP1 price
                    let tp_price = entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let raw_amount = (token_amount
                        * Decimal::from(10u64.pow(candidate.decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    if raw_amount > 0 {
                        match self
                            .trigger
                            .place_take_profit(
                                &candidate.mint,
                                raw_amount,
                                tp_price,
                                candidate.decimals,
                            )
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                trigger_orders.push(order);
                            }
                            Err(e) => {
                                warn!(symbol = %candidate.symbol, error = %e, "failed to place simple TP");
                                exit_placement_ok = false;
                            }
                        }
                    }
                }
                _ => {
                    // stop_only — no TP orders, just trailing stop below
                }
            }

            // Place trailing stop (always, for all exit modes)
            let stop_floor =
                entry_price * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
            let raw_stop_amount = (token_amount
                * Decimal::from(10u64.pow(candidate.decimals as u32)))
            .to_u64()
            .unwrap_or(0);
            if raw_stop_amount == 0 {
                warn!(symbol = %candidate.symbol, "computed zero raw_stop_amount, skipping stop placement");
                exit_placement_ok = false;
            }
            if raw_stop_amount > 0 {
                match self
                    .trigger
                    .place_stop_loss(
                        &candidate.mint,
                        raw_stop_amount,
                        stop_floor,
                        candidate.decimals,
                    )
                    .await
                {
                    Ok(stop_order) => {
                        trigger_orders.push(stop_order);
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to place trailing stop");
                        exit_placement_ok = false;
                    }
                }
            }

            if !exit_placement_ok && trigger_orders.is_empty() {
                // No exit orders at all — attempt sell-back
                warn!(
                    symbol = %candidate.symbol,
                    "exit placement failed completely, attempting sell-back"
                );
                let raw_sellback = (token_amount
                    * Decimal::from(10u64.pow(candidate.decimals as u32)))
                .to_u64()
                .unwrap_or(0);
                if raw_sellback == 0 {
                    error!(
                        symbol = %candidate.symbol,
                        "CRITICAL: computed zero sell-back amount, opening position with NeedsExitPlacement"
                    );
                    self.positions.open_position(NewPosition {
                        mint: candidate.mint.clone(),
                        symbol: candidate.symbol.clone(),
                        entry_price,
                        invested_usd: position_size,
                        token_amount,
                        trigger_orders: Vec::new(),
                        token_decimals: candidate.decimals,
                    });
                    self.positions
                        .mark_needs_exit_placement_by_mint(&candidate.mint);
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save positions after needs-exit");
                    }
                    continue;
                }
                let sellback = SwapOrder {
                    input_mint: candidate.mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_sellback,
                    slippage_bps: Some(self.config.max_slippage_bps),
                    output_decimals: Some(6), // selling to USDC
                };
                match self.executor.execute_swap(&sellback).await {
                    Ok(r) => {
                        warn!(sig = %r.signature, "sell-back succeeded, no position recorded");
                        continue;
                    }
                    Err(e) => {
                        error!(
                            symbol = %candidate.symbol,
                            error = %e,
                            "CRITICAL: sell-back failed, opening position with NeedsExitPlacement"
                        );
                        // Open position marked as needing exit placement
                        self.positions.open_position(NewPosition {
                            mint: candidate.mint.clone(),
                            symbol: candidate.symbol.clone(),
                            entry_price,
                            invested_usd: position_size,
                            token_amount,
                            trigger_orders: Vec::new(),
                            token_decimals: candidate.decimals,
                        });
                        self.positions
                            .mark_needs_exit_placement_by_mint(&candidate.mint);
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save positions after needs-exit");
                        }
                        continue;
                    }
                }
            }

            // Open position with trigger orders
            let pos = self.positions.open_position(NewPosition {
                mint: candidate.mint.clone(),
                symbol: candidate.symbol.clone(),
                entry_price,
                invested_usd: position_size,
                token_amount,
                trigger_orders,
                token_decimals: candidate.decimals,
            });

            // Eager save after opening position
            if let Err(e) = self.positions.save() {
                error!(error = %e, "failed to save positions after entry");
            }

            // Record buy trade in risk manager
            let trade = Trade {
                id: swap_result.signature.clone(),
                order_id: risk_order.client_order_id,
                pair: TradePair::new(&candidate.symbol, "USDC"),
                side: OrderSide::Buy,
                price: entry_price,
                quantity: token_amount,
                fee: Decimal::ZERO,
                fee_asset: "USDC".into(),
                timestamp: Utc::now(),
                strategy: "edge".into(),
            };
            self.risk_gate.write().await.record_trade(&trade);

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
                effective_budget = %effective,
                max_positions = dynamic_max,
                open = self.positions.open_count(),
                exit_mode,
                "ENTERED position"
            );
            self.notify(Alert::info(
                "EDGE ENTRY",
                format!(
                    "{} @ ${:.6}, size=${:.2}, score={:.2}",
                    candidate.symbol, entry_price, position_size, candidate.signal_score
                ),
            ))
            .await;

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
        let effective = self.positions.effective_budget();
        let dynamic_max = self.positions.dynamic_max_positions();
        // Check SOL gas balance at startup
        let sol_balance_str =
            if let (Some(client), Some(pubkey)) = (&self.sol_client, &self.wallet_pubkey) {
                match client.balance_sol(pubkey).await {
                    Ok(bal) => {
                        let reserve =
                            Decimal::try_from(self.config.min_sol_reserve).unwrap_or(dec!(0.05));
                        if bal < reserve {
                            warn!(
                                balance = %bal,
                                reserve = %reserve,
                                wallet = %pubkey,
                                "SOL gas balance below reserve at startup"
                            );
                        }
                        format!("{bal:.4}")
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to check SOL balance at startup");
                        "unknown".to_string()
                    }
                }
            } else {
                "n/a (paper)".to_string()
            };

        info!(
            budget = %self.config.seed_budget_usd,
            effective_budget = %effective,
            realized_pnl = %self.positions.realized_pnl(),
            compound = self.config.compound_profits,
            max_positions = dynamic_max,
            min_position_usd = %self.config.min_position_usd,
            max_position_usd = %self.config.max_position_usd,
            sol_balance = %sol_balance_str,
            sol_reserve = self.config.min_sol_reserve,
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
        // Cancel all open trigger orders to prevent untracked on-chain fills.
        if !self.config.paper_mode {
            let open_order_ids: Vec<String> = self
                .positions
                .open_positions()
                .iter()
                .flat_map(|p| p.trigger_orders.iter())
                .filter(|o| o.status == TriggerOrderStatus::Open)
                .map(|o| o.order_id.clone())
                .collect();

            if !open_order_ids.is_empty() {
                info!(
                    count = open_order_ids.len(),
                    "cancelling open trigger orders on shutdown"
                );
                for order_id in &open_order_ids {
                    if let Err(e) = self.trigger.cancel_order(order_id).await {
                        warn!(order_id, error = %e, "failed to cancel trigger on shutdown");
                    }
                }
            }
        }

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
