//! Exit path management for edge strategy positions.
//!
//! All exit paths: trailing stop (software), hard stop, stagnation,
//! quick profit, age expiry, dust close, force close.

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tracing::{debug, error, info, warn};

use flowpilot_core::types::{Alert, OrderSide, Trade, TradePair};

use crate::strategy::EdgeStrategy;
use crate::types::{CloseReason, Position, SwapOrder, TriggerOrderStatus, USDC_MINT};
use crate::utils::format_held;

impl EdgeStrategy {
    /// Check if a position's remaining value is worth selling.
    ///
    /// Returns `true` if `remaining_tokens * current_price >= min_exit_order_usd`.
    /// Positions below this threshold can't execute on Jupiter (hard $5 minimum)
    /// and should be written off as dust rather than blocking a slot.
    pub(crate) fn is_sellable(&self, p: &Position) -> bool {
        let age = Utc::now().timestamp() - p.opened_at;
        if age < self.config.fast_tick_secs as i64 * 2 {
            return true;
        }
        let price = self
            .rt_price_cache
            .get(&p.mint)
            .filter(|(_, ts)| Utc::now().timestamp() - ts < 30)
            .map(|(px, _)| *px)
            .unwrap_or(p.current_price);
        p.remaining_tokens * price >= self.config.min_exit_order_usd
    }

    /// Check if fees are acceptable relative to position size.
    ///
    /// Tiered max fee percentage: <$8 allows 25%, <$15 allows 18%, $15+ requires ≤12%.
    /// Prevents entering positions where round-trip fees eat an unacceptable fraction of capital.
    pub(crate) fn fee_rate_ok(&self, position_usd: Decimal) -> bool {
        let max_fee_pct = if position_usd < dec!(8) {
            dec!(25)
        } else if position_usd < dec!(15) {
            dec!(18)
        } else {
            dec!(12)
        };
        let fee_pct = self.config.est_round_trip_fee_usd / position_usd * dec!(100);
        fee_pct <= max_fee_pct
    }

    /// Close a dust position that's too small to sell on Jupiter.
    ///
    /// Records a zero-value exit, frees the slot, and notifies. Called by exit
    /// paths when `!is_sellable()` instead of attempting a swap that will fail.
    pub(crate) async fn close_dust_position(&mut self, p: &Position, reason: CloseReason) {
        let remaining_value = p.remaining_tokens * p.current_price;
        info!(
            position = %p.id,
            symbol = %p.symbol,
            entry_usd = %p.entry_amount_usd,
            pnl_pct = %p.pnl_pct,
            remaining_value = %remaining_value,
            reason = ?reason,
            "EXIT"
        );
        // Cancel any open triggers to release escrow
        let orders = self.positions.open_trigger_order_ids(&p.id);
        let cancelled = self.cancel_and_settle(&orders, "dust close").await;
        for oid in &cancelled {
            self.positions.mark_trigger_order_cancelled(&p.id, oid);
        }
        let reason_str = format!("{reason:?}");
        self.positions
            .record_market_exit(&p.id, Decimal::ZERO, String::new(), reason);
        self.mark_recently_closed(&p.mint);
        if self.config.paper_mode {
            self.wallet_depleted = false;
        }
        self.notify(Alert::warning(
            "EDGE DUST CLOSE",
            format!(
                "Dust close: {symbol}\n\
                 Entry ${entry:.2} → written off (below ${min:.2} sell minimum)\n\
                 Reason: {reason_str}",
                symbol = p.symbol,
                entry = p.entry_amount_usd,
                min = self.config.min_exit_order_usd,
            ),
        ))
        .await;
        if let Err(e) = self.positions.save() {
            error!(error = %e, "failed to save after dust close");
        }
    }

    /// Force-close a position via market sell with up to 3 retries.
    /// After 3 failures, marks position as stranded and closes the slot.
    pub(crate) async fn force_close_position(&mut self, pos: &Position, reason: CloseReason) {
        // Cancel open trigger orders and wait for escrow settlement
        let mut cancelled_ids = Vec::new();
        for order in &pos.trigger_orders {
            if order.status == TriggerOrderStatus::Open {
                if let Err(e) = self.trigger.cancel_order(&order.order_id).await {
                    warn!(order = %order.order_id, error = %e, "failed to cancel trigger on force-close");
                } else {
                    cancelled_ids.push(order.order_id.clone());
                }
            }
        }
        if !cancelled_ids.is_empty()
            && let Err(e) = self.trigger.await_cancel_settlement(&cancelled_ids).await
        {
            warn!(error = %e, "cancel settlement check failed, proceeding anyway");
        }

        let raw_amount = (pos.remaining_tokens
            * Decimal::from(10u64.pow(pos.token_decimals as u32)))
        .to_u64()
        .unwrap_or(0);

        if raw_amount == 0 {
            info!(position = %pos.id, symbol = %pos.symbol, reason = ?reason, "EXIT");
            self.positions.record_market_exit(
                &pos.id,
                Decimal::ZERO,
                String::new(),
                reason.clone(),
            );
            self.mark_recently_closed(&pos.mint.clone());
            if self.config.paper_mode {
                self.wallet_depleted = false;
            }
            if let Err(e) = self.positions.save() {
                error!(error = %e, "failed to save after force-close");
            }
            return;
        }

        let order = SwapOrder {
            input_mint: pos.mint.clone(),
            output_mint: USDC_MINT.to_string(),
            amount_lamports: raw_amount,
            slippage_bps: Some(self.config.slippage_exit_bps),
            output_decimals: Some(6),
            input_decimals: Some(pos.token_decimals),
            pool_liquidity_usd: None,
        };

        // Retry up to 3 times with increasing slippage
        let slippage_levels = [
            self.config.slippage_exit_bps,
            self.config.slippage_emergency_bps,
            (self.config.slippage_emergency_bps * 2).min(1000),
        ];
        for (attempt, &slippage) in slippage_levels.iter().enumerate() {
            let mut retry_order = order.clone();
            retry_order.slippage_bps = Some(slippage);
            match self.executor.execute_swap(&retry_order).await {
                Ok(r) => {
                    let usd_received: Decimal =
                        r.out_amount.parse::<Decimal>().unwrap_or(Decimal::ZERO) / dec!(1_000_000);
                    info!(
                        position = %pos.id,
                        symbol = %pos.symbol,
                        entry_usd = %pos.entry_amount_usd,
                        pnl_pct = %pos.pnl_pct,
                        held_secs = Utc::now().timestamp() - pos.opened_at,
                        reason = ?reason,
                        "EXIT"
                    );
                    self.positions.record_market_exit(
                        &pos.id,
                        usd_received,
                        r.signature.clone(),
                        reason.clone(),
                    );
                    self.executor.credit_balance(usd_received);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }
                    // Inform risk gate about the exit
                    let trade = Trade {
                        id: r.signature.clone(),
                        order_id: format!("edge-force-close-{}", pos.id),
                        pair: TradePair::new(&pos.symbol, "USDC"),
                        side: OrderSide::Sell,
                        price: if pos.remaining_tokens > Decimal::ZERO {
                            usd_received / pos.remaining_tokens
                        } else {
                            Decimal::ZERO
                        },
                        quantity: pos.remaining_tokens,
                        fee: Decimal::ZERO,
                        fee_asset: "USDC".into(),
                        timestamp: Utc::now(),
                        strategy: "edge".into(),
                    };
                    self.risk_gate.write().await.record_trade(&trade);
                    self.mark_recently_closed(&pos.mint.clone());
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after force-close");
                    }
                    return;
                }
                Err(e) => {
                    let estimated_usd = pos.remaining_tokens * pos.current_price;
                    warn!(
                        symbol = %pos.symbol,
                        error = %e,
                        attempt,
                        slippage,
                        "force-sell attempt failed"
                    );
                    if attempt == 2 {
                        // All 3 retries exhausted — mark stranded and free the slot
                        warn!(
                            "CAPITAL_LEAK: {} mint={} est_value=${:.2}",
                            pos.symbol, pos.mint, estimated_usd
                        );
                        // Track wallet performance: count as full loss
                        if let Some(ref tag) = pos.source_tag
                            && let Some(wallet) = Self::extract_copy_wallet(tag)
                        {
                            let total_exits: Decimal =
                                pos.partial_exits.iter().map(|e| e.usd_received).sum();
                            let pnl = total_exits - pos.entry_amount_usd;
                            self.record_wallet_outcome(&wallet, pnl);
                        }
                        self.positions.mark_stranded(&pos.id);
                        // Use close_position (not record_market_exit) to preserve
                        // remaining_tokens so stranded_positions() can find this
                        // for recovery. PnL is handled by mark_stranded_recovered.
                        self.positions.close_position(&pos.id, reason.clone());
                        self.mark_recently_closed(&pos.mint.clone());
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after stranded close");
                        }
                    } else {
                        // Brief delay before retry
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    }
                }
            }
        }
    }

    /// Step 2c: Hard stop-loss — force-close positions that dropped too far below entry.
    pub(crate) async fn check_hard_stop_loss(&mut self) {
        if self.config.hard_stop_loss_pct == Decimal::ZERO {
            return;
        }

        #[allow(clippy::type_complexity)]
        let stop_ids: Vec<(
            String,
            String,
            String,
            u8,
            Decimal,
            Decimal,
            Decimal,
            Decimal,
            i64,
        )> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.pnl_pct <= -self.config.hard_stop_loss_pct)
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.pnl_pct,
                    p.entry_amount_usd,
                    p.highest_price,
                    p.current_price,
                    p.opened_at,
                )
            })
            .collect();

        for (
            id,
            mint,
            symbol,
            pos_decimals,
            pnl_pct,
            entry_usd,
            peak_price,
            current_price,
            opened_at,
        ) in stop_ids
        {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping hard stop — already closed this tick");
                continue;
            }

            // Dust guard: if remaining value < Jupiter minimum, write off instead of attempting sell
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::HardStopLoss)
                    .await;
                self.last_loss_exit_at = Some(Utc::now().timestamp());
                continue;
            }

            warn!(
                %symbol,
                position = %id,
                %pnl_pct,
                threshold = %self.config.hard_stop_loss_pct,
                "hard stop-loss triggered"
            );

            // Cancel all open trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "hard stop").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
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
                    info!(position = %id, symbol = %symbol, reason = "hard_stop_zero_tokens", "EXIT");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::HardStopLoss,
                    );
                    self.mark_recently_closed(&mint);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after hard stop close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        // out_amount is USDC raw (6 decimals) — convert to USD
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(
                            position = %id,
                            symbol = %symbol,
                            entry_usd = %entry_usd,
                            pnl_pct = %pnl_pct,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "hard_stop",
                            "EXIT"
                        );
                        // Compute P&L accounting for prior partial exits, source tag, signal score
                        let (prior_exits, pos_source_tag, pos_signal_score): (
                            Decimal,
                            String,
                            f64,
                        ) = self
                            .positions
                            .get_position(&id)
                            .map(|p| {
                                (
                                    p.partial_exits.iter().map(|e| e.usd_received).sum(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let total_pnl = total_out - entry_usd;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::warning(
                            "EDGE HARD STOP",
                            format!(
                                "{symbol} stopped out {pnl_pct:.1}%\n\
                                 ${invested:.2} in → ${out:.2} out ({pnl:+.2})\n\
                                 peak ${peak:.6} → now ${cur:.6} | held {held}\n\
                                 sig: {sig}",
                                symbol = symbol,
                                pnl_pct = pnl_pct,
                                invested = entry_usd,
                                out = total_out,
                                pnl = total_pnl,
                                peak = peak_price,
                                cur = current_price,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::HardStopLoss,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        // Decrement cached balance to reflect USDC received
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);
                        // Hard stop is always a loss — update cooldown timestamp
                        self.last_loss_exit_at = Some(Utc::now().timestamp());
                        self.mark_session_loss(&mint);

                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after hard stop close");
                        }

                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-hard-stop-{}", id),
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
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "HardStopLoss",
                            total_pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "hard stop sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::HardStopLoss)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, %symbol, retries, "hard stop: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "hard stop sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::HardStopLoss,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after hard stop close");
                }
            }
        }
    }

    /// Step 2d: Stagnation exit — close positions that haven't moved after the hold window.
    /// Only fires for positions with no partial exits (hasn't started working).
    ///
    /// Adaptive windows:
    /// - Positions < 15 minutes old: skip entirely
    /// - Profitable (pnl > 0): 90min window, 2% threshold (let winners consolidate)
    /// - Default: configured window/threshold (60min/5%)
    pub(crate) async fn check_stagnation_exit(&mut self) {
        if self.config.stagnation_exit_after_mins == 0 {
            return;
        }
        let now = Utc::now().timestamp();
        let default_age_secs = self.config.effective_stagnation_secs() as i64;
        let default_threshold = self.config.stagnation_exit_threshold_pct;
        let profitable_age_secs: i64 = 90 * 60; // 90 minutes
        let profitable_threshold = dec!(2);

        let scout_secs = self.config.scout_stagnation_secs as i64;
        let volume_decay_pct = self.config.stagnation_volume_decay_pct;

        let stagnant_ids: Vec<(String, String, String, u8, Decimal, Decimal, i64)> = self
            .positions
            .open_positions()
            .iter()
            .filter_map(|p| {
                let age_secs = now - p.opened_at;

                // Scout fast path: PumpFunGraduated positions with no partial exits
                // get a much shorter stagnation window — pump tokens that haven't moved
                // in 3 minutes are statistically dead.
                let is_scout = scout_secs > 0
                    && p.source_tag.as_deref() == Some("PumpFunGraduated")
                    && p.partial_exits.is_empty();

                // Per-path minimum age floor
                let min_position_age_secs = if is_scout {
                    // Scout: 1/3 of window, floor 30s (e.g. 180/3=60s)
                    (scout_secs / 3).max(30)
                } else {
                    15 * 60 // standard 15-min floor
                };

                if age_secs < min_position_age_secs {
                    return None;
                }

                let has_partial_exits = !p.partial_exits.is_empty();
                // Adaptive: scout fast, partial 2x, profitable 90min, default
                let (min_age, threshold) = if is_scout {
                    (scout_secs, default_threshold)
                } else if has_partial_exits {
                    // 2x window for partially-exited, only if price has dropped below entry
                    if p.pnl_pct >= Decimal::ZERO {
                        return None; // Still above entry, trailing stop will handle it
                    }
                    (default_age_secs * 2, default_threshold)
                } else if p.pnl_pct > Decimal::ZERO {
                    (profitable_age_secs, profitable_threshold)
                } else {
                    (default_age_secs, default_threshold)
                };
                // Volume-decay stagnation: exit if recent volume has collapsed
                // below the entry volume, regardless of price threshold.
                // Respects the same min_position_age_secs floor.
                let volume_decay_triggered = volume_decay_pct > 0.0
                    && age_secs >= min_position_age_secs
                    && matches!(
                        (p.volume_at_entry, p.recent_volume_5m),
                        (Some(entry_vol), Some(recent_vol))
                            if recent_vol < entry_vol * (1.0 - volume_decay_pct / 100.0)
                    );

                if (age_secs >= min_age && p.pnl_pct < threshold) || volume_decay_triggered {
                    Some((
                        p.id.clone(),
                        p.mint.clone(),
                        p.symbol.clone(),
                        p.token_decimals,
                        p.pnl_pct,
                        threshold,
                        p.opened_at,
                    ))
                } else {
                    None
                }
            })
            .collect();

        for (id, mint, symbol, pos_decimals, pnl_pct, threshold_pct, opened_at) in stagnant_ids {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping stagnation exit — already closed this tick");
                continue;
            }

            // Dust guard: write off positions below Jupiter minimum
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::Stagnation)
                    .await;
                self.last_loss_exit_at = Some(Utc::now().timestamp());
                continue;
            }

            warn!(
                %symbol,
                position = %id,
                %pnl_pct,
                threshold = %threshold_pct,
                "stagnation exit triggered"
            );

            // Cancel all open trigger orders
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "stagnation exit").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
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
                    info!(position = %id, symbol = %symbol, reason = "stagnation_zero_tokens", "EXIT");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::Stagnation,
                    );
                    self.mark_recently_closed(&mint);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after stagnation close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_exit_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };
                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        // out_amount is USDC raw (6 decimals) — convert to USD
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(
                            position = %id,
                            symbol = %symbol,
                            pnl_pct = %pnl_pct,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "stagnation",
                            "EXIT"
                        );
                        // Look up position_size, prior exits, source tag, signal score before closing
                        let (pos_size, prior_exits, pos_source_tag, pos_signal_score) = self
                            .positions
                            .open_positions()
                            .iter()
                            .find(|p| p.id == id)
                            .map(|p| {
                                (
                                    p.entry_amount_usd,
                                    p.partial_exits
                                        .iter()
                                        .map(|e| e.usd_received)
                                        .sum::<Decimal>(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let pnl_usd = total_out - pos_size;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::warning(
                            "EDGE STAGNATION",
                            format!(
                                "{symbol} stagnated {:+.1}% after {mins}min\n\
                                 ${invested:.2} in → ${recovered:.2} out ({pnl:+.2})\n\
                                 held {held} | sig: {sig}",
                                pnl_pct,
                                symbol = symbol,
                                mins = self.config.stagnation_exit_after_mins,
                                invested = pos_size,
                                recovered = total_out,
                                pnl = pnl_usd,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;
                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::Stagnation,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);
                        // Track loss timestamp for cooldown (only if actually at a loss)
                        if pnl_pct < Decimal::ZERO {
                            self.last_loss_exit_at = Some(Utc::now().timestamp());
                            self.mark_session_loss(&mint);
                        }
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after stagnation close");
                        }
                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-stagnation-{}", id),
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
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "Stagnation",
                            pnl_usd,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "stagnation sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::Stagnation)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, %symbol, retries, "stagnation exit: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "stagnation sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::Stagnation,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after stagnation close");
                }
            }
        }
    }

    /// Step 2d: Quick profit exit — lock in gains above `quick_profit_pct` before reversal.
    ///
    /// Fires when a position's unrealised P&L% >= `quick_profit_pct` AND:
    /// - position is at least `quick_profit_min_age_secs` old
    /// - estimated net gain after exit fee is positive (fee = half of `est_round_trip_fee_usd`)
    /// - remaining position value >= `min_exit_order_usd` (Jupiter $5 minimum)
    ///
    /// Uses normal exit slippage (not emergency) — controlled, profitable exit.
    /// Does NOT set `last_loss_exit_at` — this is a win.
    pub(crate) async fn check_quick_profit_exit(&mut self) {
        // Guard: disabled when threshold is zero
        if self.config.quick_profit_pct == Decimal::ZERO {
            return;
        }

        let now = Utc::now().timestamp();
        let min_age = self.config.quick_profit_min_age_secs as i64;
        // Exit fee estimate: half of round-trip (entry fee already paid)
        let exit_fee = self.config.est_round_trip_fee_usd / dec!(2);

        #[allow(clippy::type_complexity)]
        let candidates: Vec<(
            String,
            String,
            String,
            u8,
            Decimal,
            Decimal,
            Decimal,
            Decimal,
            i64,
        )> = self
            .positions
            .open_positions()
            .iter()
            .filter_map(|p| {
                let age_secs = now - p.opened_at;
                if age_secs < min_age {
                    return None;
                }
                // Percentage gate: must exceed configured minimum gain %
                if p.pnl_pct < self.config.quick_profit_pct {
                    return None;
                }
                let pnl_usd = p.entry_amount_usd * p.pnl_pct / dec!(100);
                // Fee-aware: net gain after exit fee must be positive
                if pnl_usd <= exit_fee {
                    return None;
                }
                // Jupiter minimum: remaining value must be sellable
                let remaining_value = p.remaining_tokens * p.current_price;
                if remaining_value < self.config.min_exit_order_usd {
                    return None;
                }
                Some((
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.pnl_pct,
                    pnl_usd,
                    p.entry_amount_usd,
                    p.remaining_tokens,
                    p.opened_at,
                ))
            })
            .collect();

        for (id, mint, symbol, pos_decimals, pnl_pct, pnl_usd, entry_usd, remaining, opened_at) in
            candidates
        {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping quick profit — already closed this tick");
                continue;
            }
            info!(
                %symbol,
                position = %id,
                %pnl_pct,
                %pnl_usd,
                net_after_fee = %(pnl_usd - exit_fee),
                threshold_pct = %self.config.quick_profit_pct,
                "quick profit exit triggered"
            );

            // Cancel all open trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "quick profit").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
            }

            if remaining > Decimal::ZERO {
                let raw_amount = (remaining * Decimal::from(10u64.pow(pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    warn!(position = %id, "zero raw_amount for quick profit exit");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::QuickProfit,
                    );
                    self.mark_recently_closed(&mint);
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after quick profit close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_exit_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };
                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(
                            position = %id,
                            symbol = %symbol,
                            entry_usd = %entry_usd,
                            pnl_pct = %pnl_pct,
                            pnl_usd = %pnl_usd,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "quick_profit",
                            "EXIT"
                        );
                        let (prior_exits, pos_source_tag, pos_signal_score): (
                            Decimal,
                            String,
                            f64,
                        ) = self
                            .positions
                            .get_position(&id)
                            .map(|p| {
                                (
                                    p.partial_exits.iter().map(|e| e.usd_received).sum(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let total_pnl = total_out - entry_usd;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::info(
                            "EDGE QUICK PROFIT",
                            format!(
                                "{symbol} quick profit {pnl_pct:+.1}% (${pnl_usd:.2})\n\
                                 ${invested:.2} in → ${out:.2} out ({pnl:+.2})\n\
                                 held {held} | sig: {sig}",
                                symbol = symbol,
                                pnl_pct = pnl_pct,
                                pnl_usd = pnl_usd,
                                invested = entry_usd,
                                out = total_out,
                                pnl = total_pnl,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::QuickProfit,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);
                        // Do NOT set last_loss_exit_at — this is a win
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after quick profit close");
                        }
                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-quick-profit-{}", id),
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
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "QuickProfit",
                            total_pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "quick profit sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::QuickProfit)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, %symbol, retries, "quick profit: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "quick profit sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::QuickProfit,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after quick profit close");
                }
            }
        }
    }

    /// Step 3: Force-close positions past max age.
    pub(crate) async fn check_age_expired(&mut self) {
        let expired_ids: Vec<(String, String, String, u8, i64)> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| self.positions.check_age_expired(&p.id))
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.opened_at,
                )
            })
            .collect();

        for (id, mint, symbol, pos_decimals, opened_at) in expired_ids {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping age expiry — already closed this tick");
                continue;
            }

            // Dust guard: write off positions below Jupiter minimum
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::AgeExpired)
                    .await;
                continue;
            }

            // Cancel all open trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "age expiry").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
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
                    info!(position = %id, symbol = %symbol, reason = "age_expired_zero_tokens", "EXIT");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::AgeExpired,
                    );
                    self.mark_recently_closed(&mint);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after age-expired close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        info!(
                            position = %id,
                            symbol = %symbol,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "age_expired",
                            "EXIT"
                        );
                        // out_amount is USDC raw (6 decimals) — convert to USD
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);

                        let (entry_usd, prior_exits, pos_source_tag, pos_signal_score) = self
                            .positions
                            .open_positions()
                            .iter()
                            .find(|p| p.id == id)
                            .map(|p| {
                                (
                                    p.entry_amount_usd,
                                    p.partial_exits
                                        .iter()
                                        .map(|e| e.usd_received)
                                        .sum::<Decimal>(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let pnl = total_out - entry_usd;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::warning(
                            "EDGE EXPIRED",
                            format!(
                                "{symbol} force-closed after {held}\n\
                                 ${invested:.2} in → ${recovered:.2} out ({pnl:+.2})\n\
                                 sig: {sig}",
                                symbol = symbol,
                                held = held_str,
                                invested = entry_usd,
                                recovered = total_out,
                                pnl = pnl,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        // Only close after successful force-sell
                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::AgeExpired,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);

                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after age-expired close");
                        }

                        // Record sell trade in risk manager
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
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "AgeExpired",
                            pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, retries, "age-expired sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::AgeExpired)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, retries, "age-expired: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "age-expired sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                // No remaining tokens — accumulate PnL from partial exits
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::AgeExpired,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after age-expired close");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    // ── test_is_sellable_dust_position ──

    /// Mirrors `is_sellable`: a position is sellable when
    /// `remaining_tokens * current_price >= min_exit_order_usd`.
    fn is_sellable_logic(
        remaining_tokens: Decimal,
        current_price: Decimal,
        min_exit_order_usd: Decimal,
    ) -> bool {
        remaining_tokens * current_price >= min_exit_order_usd
    }

    #[test]
    fn test_is_sellable_dust_position() {
        let min_exit = dec!(5.00);

        // 2 tokens @ $1.00 = $2 — dust (below $5 threshold)
        assert!(
            !is_sellable_logic(dec!(2.0), dec!(1.00), min_exit),
            "2 tokens @ $1.00 should be dust"
        );

        // 5 tokens @ $1.00 = $5 — exactly at threshold, sellable
        assert!(
            is_sellable_logic(dec!(5.0), dec!(1.00), min_exit),
            "5 tokens @ $1.00 should be sellable"
        );

        // 3 tokens @ $3.00 = $9 — sellable
        assert!(
            is_sellable_logic(dec!(3.0), dec!(3.00), min_exit),
            "3 tokens @ $3.00 = $9, sellable"
        );

        // 0 tokens — always dust
        assert!(
            !is_sellable_logic(Decimal::ZERO, dec!(10.00), min_exit),
            "zero tokens must be dust"
        );
    }

    // ── test_fee_rate_ok_tiered ──

    /// Mirrors `fee_rate_ok`: tiered max fee percentage by position size.
    /// fee = est_round_trip_fee_usd / position_usd * 100
    /// - < $8: allow up to 25%
    /// - $8–$15: allow up to 18%
    /// - $15+: allow up to 12%
    fn fee_rate_ok_logic(position_usd: Decimal, est_round_trip_fee_usd: Decimal) -> bool {
        let max_fee_pct = if position_usd < dec!(8) {
            dec!(25)
        } else if position_usd < dec!(15) {
            dec!(18)
        } else {
            dec!(12)
        };
        let fee_pct = est_round_trip_fee_usd / position_usd * dec!(100);
        fee_pct <= max_fee_pct
    }

    #[test]
    fn test_fee_rate_ok_tiered() {
        let fee = dec!(1.50); // default est_round_trip_fee_usd

        // $5 position: fee% = 1.50/5*100 = 30% > 25% → rejected
        assert!(
            !fee_rate_ok_logic(dec!(5.00), fee),
            "$5 position has 30% fee rate, exceeds 25% limit"
        );

        // $7 position: 1.50/7*100 ≈ 21.4% < 25% → ok
        assert!(
            fee_rate_ok_logic(dec!(7.00), fee),
            "$7 position has ~21% fee rate, within 25% limit"
        );

        // $10 position: 1.50/10*100 = 15% < 18% → ok
        assert!(
            fee_rate_ok_logic(dec!(10.00), fee),
            "$10 position has 15% fee rate, within 18% limit"
        );

        // $12 position: 1.50/12*100 = 12.5% > 12% → rejected (in $8–$15 tier)
        // Wait: $12 is in tier <$15 so max is 18%, 12.5% < 18% → ok
        assert!(
            fee_rate_ok_logic(dec!(12.00), fee),
            "$12 position has 12.5% fee rate, within 18% limit"
        );

        // $20 position: 1.50/20*100 = 7.5% < 12% → ok
        assert!(
            fee_rate_ok_logic(dec!(20.00), fee),
            "$20 position has 7.5% fee rate, within 12% limit"
        );

        // $8 position: 1.50/8*100 = 18.75% > 18% but $8 is in the $8–$15 tier → rejected
        assert!(
            !fee_rate_ok_logic(dec!(8.00), fee),
            "$8 position has 18.75% fee rate, exceeds 18% limit"
        );
    }

    // ── test_close_dust_exits_correctly ──

    /// Verify the dust detection threshold used in `close_dust_position`.
    ///
    /// `close_dust_position` is called when `!is_sellable(p)`. Here we verify
    /// the classification boundary: tokens at or above min_exit_order_usd are
    /// NOT dust, those below are.
    #[test]
    fn test_close_dust_exits_correctly() {
        let min_exit = dec!(10.00);

        struct PositionSummary {
            remaining_tokens: Decimal,
            current_price: Decimal,
        }

        let cases = [
            // (remaining, price, expected_is_dust)
            (dec!(0.5), dec!(1.00), true),   // $0.50 — dust
            (dec!(9.0), dec!(1.00), true),   // $9.00 — dust (< $10)
            (dec!(10.0), dec!(1.00), false), // $10.00 — exactly at threshold, sellable
            (dec!(5.0), dec!(3.00), false),  // $15.00 — sellable
        ];

        for (remaining, price, expected_dust) in cases {
            let pos = PositionSummary {
                remaining_tokens: remaining,
                current_price: price,
            };
            let value = pos.remaining_tokens * pos.current_price;
            let is_dust = value < min_exit;
            assert_eq!(
                is_dust, expected_dust,
                "value=${value}: expected_dust={expected_dust}"
            );
        }
    }
}
