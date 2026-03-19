//! Position lifecycle: trigger fill detection, price/trailing-stop updates, circuit breaker.

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tracing::{debug, error, info, warn};

use flowpilot_core::types::{Alert, OrderSide, Trade, TradePair};
use solana_sdk::pubkey::Pubkey;

use crate::types::{CloseReason, SwapOrder, TriggerOrderStatus, USDC_MINT};
use crate::utils::{format_held, html_escape};

use super::{EdgeStrategy, RT_PRICE_FRESH_SECS};

impl EdgeStrategy {
    /// Step 1: Query trigger API once for all open orders, detect fills by absence.
    pub(super) async fn check_trigger_fills(&mut self) {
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

        // Staleness guard: if API returns zero orders but we track many open ones,
        // likely an API error. But if only 1-2 tracked, could be genuine simultaneous fills.
        let tracked_open_count: usize = self
            .positions
            .open_positions()
            .iter()
            .flat_map(|p| p.trigger_orders.iter())
            .filter(|o| o.status == TriggerOrderStatus::Open)
            .count();
        if api_orders.is_empty() && tracked_open_count > 3 {
            warn!(
                tracked = tracked_open_count,
                "trigger API returned zero orders but we track {} — treating as API error",
                tracked_open_count
            );
            return;
        }

        let open_positions: Vec<_> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.symbol.clone(),
                    p.mint.clone(),
                    p.entry_price,
                    p.entry_amount_usd,
                    p.opened_at,
                    p.token_decimals,
                    p.remaining_tokens,
                    p.trigger_orders.clone(),
                )
            })
            .collect();

        for (
            pos_id,
            pos_symbol,
            pos_mint,
            _pos_entry_price,
            pos_entry_usd,
            pos_opened_at,
            pos_decimals,
            pos_remaining_tokens,
            trigger_orders,
        ) in open_positions
        {
            for order in &trigger_orders {
                if order.status != TriggerOrderStatus::Open {
                    continue;
                }

                // If our tracked order is no longer in the open set, it was filled.
                if !open_order_ids.contains(&order.order_id) {
                    // False-positive guard (live mode): verify on-chain balance decreased.
                    // Fail closed: if we can't verify, skip fill detection (wait for next tick).
                    if !self.config.paper_mode {
                        let balance_check: Option<Decimal> = if let (Some(client), Some(pubkey)) =
                            (&self.sol_client, &self.wallet_pubkey)
                        {
                            if let Ok(mint_pk) = pos_mint.parse::<Pubkey>() {
                                match client.token_balance(pubkey, &mint_pk).await {
                                    Ok(raw) => Some(
                                        Decimal::from(raw)
                                            / Decimal::from(10u64.pow(pos_decimals as u32)),
                                    ),
                                    Err(e) => {
                                        debug!(
                                            symbol = %pos_symbol,
                                            order = %order.order_id,
                                            error = %e,
                                            "balance check failed, deferring fill detection"
                                        );
                                        None
                                    }
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        match balance_check {
                            Some(on_chain) if on_chain >= pos_remaining_tokens * dec!(0.95) => {
                                warn!(
                                    symbol = %pos_symbol,
                                    order = %order.order_id,
                                    on_chain = %on_chain,
                                    tracked = %pos_remaining_tokens,
                                    "FALSE_POSITIVE_FILL: balance unchanged, skipping"
                                );
                                continue;
                            }
                            None => {
                                // RPC failed — don't treat as fill, wait for next tick
                                continue;
                            }
                            _ => {} // balance decreased, proceed as genuine fill
                        }
                    }

                    let human_tokens =
                        Decimal::from(order.amount) / Decimal::from(10u64.pow(pos_decimals as u32));
                    // For trailing stops, target_price is the floor (trigger level),
                    // not the fill price. Use position's current_price as a better estimate.
                    let fill_price = if matches!(
                        order.tier,
                        Some(crate::types::ExitTier::TrailingStop) | None
                    ) {
                        self.positions
                            .get_position(&pos_id)
                            .map(|p| p.current_price)
                            .unwrap_or(order.target_price)
                    } else {
                        order.target_price
                    };
                    let usd_received = human_tokens * fill_price;
                    let raw_total_amount: Decimal =
                        trigger_orders.iter().map(|o| Decimal::from(o.amount)).sum();
                    let fill_fraction = if raw_total_amount > Decimal::ZERO {
                        Decimal::from(order.amount) / raw_total_amount
                    } else {
                        Decimal::ONE
                    };
                    let cost_for_fill = pos_entry_usd * fill_fraction;
                    let pnl = usd_received - cost_for_fill;
                    let tier_str = format!(
                        "{:?}",
                        order
                            .tier
                            .as_ref()
                            .unwrap_or(&crate::types::ExitTier::TrailingStop)
                    );
                    let held_str = format_held(pos_opened_at);

                    info!(
                        position = %pos_id,
                        symbol = %pos_symbol,
                        order = %order.order_id,
                        tier = %tier_str,
                        usd = %usd_received,
                        pnl = %pnl,
                        held = %held_str,
                        "EXIT: {} · ${:.2} · {}", pos_symbol, usd_received, tier_str
                    );
                    let pnl_pct = if pos_entry_usd > Decimal::ZERO {
                        (usd_received / pos_entry_usd - Decimal::ONE) * dec!(100)
                    } else {
                        Decimal::ZERO
                    };
                    let (_, _, exit_closed_count, exit_win_rate) = self.positions.summary();
                    let exit_wins = (exit_win_rate * exit_closed_count as f64).round() as usize;
                    let pnl_usd_sign = if pnl >= Decimal::ZERO { "+" } else { "" };
                    self.notify(Alert::info(
                        "EDGE EXIT",
                        format!(
                            "<b>EXIT</b> {symbol}  {pnl_s}${pnl:.2} ({pnl_pct:+.1}%)\n\
                             held {held} \u{b7} {tier}\n\
                             realized: {pnl_s}${pnl:.2} \u{b7} win rate {wr:.0}% ({wins}/{total})",
                            symbol = html_escape(&pos_symbol),
                            pnl_s = pnl_usd_sign,
                            pnl = pnl,
                            pnl_pct = pnl_pct,
                            held = held_str,
                            tier = html_escape(&tier_str),
                            wr = exit_win_rate * 100.0,
                            wins = exit_wins,
                            total = exit_closed_count,
                        ),
                    ))
                    .await;

                    self.positions.record_trigger_fill(
                        &pos_id,
                        &order.order_id,
                        usd_received,
                        format!("trigger-fill-{}", order.order_id),
                    );
                    self.executor.credit_balance(usd_received);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    // Update cached balance with estimated proceeds.
                    // For trailing stops, usd_received is estimated from current_price
                    // (may be imprecise). Next slow tick reconcile will correct it.
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }

                    // If position is now fully closed, cancel remaining escrow orders on-chain
                    if self.positions.is_position_closed(&pos_id) {
                        let remaining_orders = self.positions.open_trigger_order_ids(&pos_id);
                        if !remaining_orders.is_empty() {
                            info!(
                                position = %pos_id,
                                count = remaining_orders.len(),
                                "cancelling remaining escrow orders after full exit"
                            );
                            for oid in &remaining_orders {
                                if let Err(e) = self.trigger.cancel_order(oid).await {
                                    warn!(order = %oid, error = %e, "failed to cancel remaining escrow order");
                                } else {
                                    self.positions.mark_trigger_order_cancelled(&pos_id, oid);
                                }
                            }
                        }
                    }

                    // Track mint for re-entry cooldown after trigger-fill close
                    if self.positions.is_position_closed(&pos_id)
                        && let Some(mint) = self.positions.get_mint(&pos_id)
                    {
                        self.mark_recently_closed(&mint);
                    }

                    // Eager save after trigger fill
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after trigger fill");
                    }

                    // Record sell trade in risk manager
                    let human_amount =
                        Decimal::from(order.amount) / Decimal::from(10u64.pow(pos_decimals as u32));
                    let exit_price = if human_amount > Decimal::ZERO {
                        usd_received / human_amount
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
                    let hold_secs = Utc::now().timestamp() - pos_opened_at;
                    let pnl_usd = usd_received - pos_entry_usd;
                    let (pos_source_tag, pos_signal_score): (String, f64) = self
                        .positions
                        .get_position(&pos_id)
                        .map(|p| {
                            (
                                p.source_tag.clone().unwrap_or_default(),
                                p.signal_score.unwrap_or(0.0),
                            )
                        })
                        .unwrap_or((String::new(), 0.0));
                    self.record_trade(
                        &order.mint,
                        "USDC",
                        "sell",
                        exit_price,
                        Decimal::from(order.amount),
                        Decimal::ZERO,
                        &pos_source_tag,
                        pos_signal_score,
                        hold_secs,
                        "TakeProfit",
                        pnl_usd,
                    );
                }
            }
        }
    }

    /// Step 2: Update prices for all open positions, update trailing stops.
    pub(super) async fn update_prices_and_trailing_stops(&mut self) {
        let open_mints: Vec<(String, String, String, u8)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                )
            })
            .collect();

        // Batch fetch all prices in a single API call, fall back to individual on failure
        let mint_list: Vec<String> = open_mints.iter().map(|(_, m, _, _)| m.clone()).collect();
        let mut price_map = match self.executor.batch_prices(&mint_list).await {
            Ok(map) => map,
            Err(e) => {
                warn!(error = %e, "batch price fetch failed, falling back to individual");
                let mut fallback = std::collections::HashMap::new();
                for mint in &mint_list {
                    if let Ok(p) = self.executor.price(mint).await {
                        fallback.insert(mint.clone(), p);
                    }
                }
                fallback
            }
        };
        // Overlay fresher RT prices from PumpPortal trade stream.
        // Only applied when RT data is < RT_PRICE_FRESH_SECS old — REST is fallback.
        let now_ts = Utc::now().timestamp();
        for (mint, (rt_price, ts)) in &self.rt_price_cache {
            if now_ts - *ts < RT_PRICE_FRESH_SECS
                && let Some(f) = rt_price.to_f64()
            {
                price_map.insert(mint.clone(), f);
            }
        }
        for (mint, price) in &price_map {
            match Decimal::try_from(*price) {
                Ok(price_dec) if price_dec > Decimal::ZERO => {
                    self.positions.update_price(mint, price_dec);
                }
                _ => {}
            }
        }

        for (id, mint, symbol, pos_decimals) in &open_mints {
            if !price_map.contains_key(mint.as_str()) {
                continue; // price fetch failed for this mint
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

                // Check if the stop order USD value meets Jupiter's minimum ($5).
                // If too small, cancel the old on-chain stop and let the software
                // trailing stop fallback handle it (runs every fast tick, any size).
                let stop_usd_value = new_floor * remaining;
                if stop_usd_value < self.config.min_exit_order_usd {
                    info!(
                        %symbol,
                        position = %id,
                        stop_usd = %stop_usd_value,
                        min = %self.config.min_exit_order_usd,
                        "trailing stop update skipped (below Jupiter minimum) — cancelling old, software fallback active"
                    );
                    // Cancel the old on-chain stop so software_trailing_stop_check activates
                    if let Err(e) = self.trigger.cancel_order(&old_order_id).await {
                        warn!(%symbol, position = %id, error = %e, "failed to cancel old trailing stop for software fallback");
                    }
                    self.positions
                        .mark_trigger_order_cancelled(id, &old_order_id);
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
                            %symbol,
                            position = %id,
                            %new_floor,
                            "trailing stop raised"
                        );
                    }
                    Err(e) => {
                        warn!(%symbol, position = %id, error = %e, "failed to update trailing stop — marking old order cancelled so software fallback activates");
                        // Mark old order as Cancelled in local state so software_trailing_stop_check
                        // sees no active on-chain stop and fires the software fallback.
                        self.positions
                            .mark_trigger_order_cancelled(id, &old_order_id);
                    }
                }
            }
        }

        // Software take-profit tiers — partial sells when price crosses TP thresholds.
        // Applies to all positions (Token2022 uses this exclusively; standard tokens
        // use this as fallback when on-chain triggers haven't fired).
        let tp_candidates: Vec<(String, String, String, u8, Decimal, Decimal, Decimal)> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.tp_tiers_fired.len() < 3)
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.pnl_pct,
                    p.remaining_tokens,
                    p.current_price,
                )
            })
            .collect();

        for (id, mint, symbol, decimals, pnl_pct, remaining, current_price) in tp_candidates {
            // Determine which TP thresholds to use
            let is_pump = crate::types::is_token2022(&mint);
            let tiers: [(u8, Decimal, u32); 3] = if is_pump {
                [
                    (
                        1,
                        self.config.pump_take_profit_tier1_pct,
                        self.config.tp_sell_pct_tier1,
                    ),
                    (
                        2,
                        self.config.pump_take_profit_tier2_pct,
                        self.config.tp_sell_pct_tier2,
                    ),
                    (
                        3,
                        self.config.pump_take_profit_tier3_pct,
                        self.config.tp_sell_pct_tier3,
                    ),
                ]
            } else {
                [
                    (
                        1,
                        self.config.take_profit_tier1_pct,
                        self.config.tp_sell_pct_tier1,
                    ),
                    (
                        2,
                        self.config.take_profit_tier2_pct,
                        self.config.tp_sell_pct_tier2,
                    ),
                    (
                        3,
                        self.config.take_profit_tier3_pct,
                        self.config.tp_sell_pct_tier3,
                    ),
                ]
            };

            // Check which tiers have already fired (on-chain or software)
            let fired_tiers: Vec<u8> = self
                .positions
                .get_position(&id)
                .map(|p| p.tp_tiers_fired.clone())
                .unwrap_or_default();

            for (tier_num, threshold_pct, sell_pct) in &tiers {
                if fired_tiers.contains(tier_num) {
                    continue;
                }

                let effective_threshold = *threshold_pct + self.config.tp_fee_buffer_pct;
                if pnl_pct < effective_threshold {
                    break;
                } // tiers are ordered, no point checking higher

                // Compute sell amount
                let sell_tokens = remaining * Decimal::from(*sell_pct) / dec!(100);
                let sell_usd = sell_tokens * current_price;
                if sell_usd < self.config.min_exit_order_usd {
                    debug!(%symbol, tier = tier_num, %sell_usd, "software TP: sell too small, skipping tier");
                    continue;
                }

                let raw_amount = (sell_tokens * Decimal::from(10u64.pow(decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    continue;
                }

                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: crate::types::USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_exit_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        let usd_received = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(%symbol, tier = tier_num, %sell_usd, %usd_received, "SOFTWARE TP{} fired", tier_num);

                        // Record partial exit and mark tier as fired
                        self.positions.record_software_tp(
                            &id,
                            *tier_num,
                            sell_tokens,
                            usd_received,
                            result.signature.clone(),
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

                        // Telegram notification
                        self.notify(Alert::info("EDGE TP", format!(
                            "<b>TP{tier}</b> {sym} +{pnl:.1}%\nsold {pct}% → ${usd:.2}\nsig: {sig}",
                            tier = tier_num, sym = crate::utils::html_escape(&symbol),
                            pnl = pnl_pct, pct = sell_pct, usd = usd_received,
                            sig = &result.signature[..8.min(result.signature.len())]
                        ))).await;

                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after software TP");
                        }
                        break; // one tier per tick
                    }
                    Err(e) => {
                        warn!(%symbol, tier = tier_num, error = %e, "software TP swap failed");
                        break;
                    }
                }
            }
        }

        // Software trailing stop pass — fallback when no on-chain trailing stop exists.
        //
        // Wave analysis (when enabled) can tighten the effective trail or trigger an
        // immediate exit on whale dump detection. We compute the wave ceiling for each
        // open position first, then apply it to the trailing stop check.

        // Build per-mint wave ceilings (async, must happen before the sync filter below)
        #[allow(clippy::type_complexity)]
        let wave_ceilings: std::collections::HashMap<String, Option<Decimal>> =
            if self.config.wave_analysis_enabled {
                let open_mints_for_wave: Vec<(String, String)> = self
                    .positions
                    .open_positions()
                    .iter()
                    .map(|p| (p.id.clone(), p.mint.clone()))
                    .collect();
                let mut map = std::collections::HashMap::new();
                if let Some(ref wave) = self.wave_analyzer {
                    for (id, mint) in &open_mints_for_wave {
                        let ceiling = if let Some(snap) = wave.snapshot(mint).await {
                            // Whale dump → immediate exit (5%+ of pool in one sell)
                            if snap.largest_sell_pct > 5.0 {
                                Some(Decimal::ZERO)
                            } else {
                                let mut trail_ceiling = dec!(100); // effectively no cap
                                // Volume decelerating → gentle tightening (0.7x)
                                // Allows healthy consolidation, catches sustained decline
                                if snap.volume_accel < 0.0 {
                                    trail_ceiling *= dec!(0.7);
                                }
                                // Heavy selling in last 10s → aggressive tightening
                                if snap.sell_ratio_10s > 3.0 {
                                    trail_ceiling *= dec!(0.3);
                                }
                                // Smart money gone from an active stream → tighten
                                // Needs 15+ trades to be meaningful (5 is too noisy)
                                if snap.kol_pct == 0.0 && snap.trade_count > 15 {
                                    trail_ceiling *= dec!(0.5);
                                }
                                // Only apply if significantly tighter than uncapped (100%)
                                if trail_ceiling < dec!(100) {
                                    Some(trail_ceiling)
                                } else {
                                    None
                                }
                            }
                        } else {
                            None // No snapshot → no ceiling (wave is additive)
                        };
                        map.insert(id.clone(), ceiling);
                    }
                }
                map
            } else {
                std::collections::HashMap::new()
            };

        #[allow(clippy::type_complexity)]
        let soft_stop_ids: Vec<(
            String,
            String,
            String,
            u8,
            Decimal,
            Decimal,
            Decimal,
            i64,
        )> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| {
                let ceiling = wave_ceilings.get(&p.id).copied().flatten();
                self.positions
                    .software_trailing_stop_check_with_ceiling(&p.id, ceiling)
            })
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.pnl_pct,
                    p.entry_amount_usd,
                    p.highest_price,
                    p.opened_at,
                )
            })
            .collect();

        for (id, mint, symbol, pos_decimals, pnl_pct, entry_usd, peak_price, opened_at) in
            soft_stop_ids
        {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping software trailing stop — already closed this tick");
                continue;
            }

            // Dust guard: write off positions below Jupiter minimum
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::TrailingStop)
                    .await;
                continue;
            }

            warn!(
                %symbol,
                position = %id,
                %pnl_pct,
                "SOFTWARE trailing stop triggered"
            );

            // Cancel any existing trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self
                .cancel_and_settle(&orders, "software trailing stop")
                .await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
            }

            // Cancel any trigger orders first — tokens may be escrowed and
            // the market sell will fail with "Insufficient funds" if we don't
            // release them from escrow before attempting to sell.
            let open_trigger_ids: Vec<String> = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| {
                    p.trigger_orders
                        .iter()
                        .filter(|o| o.status == crate::types::TriggerOrderStatus::Open)
                        .map(|o| o.order_id.clone())
                        .collect()
                })
                .unwrap_or_default();
            if !open_trigger_ids.is_empty() {
                info!(position = %id, count = open_trigger_ids.len(),
                    "software trailing stop: cancelling trigger orders to release escrow");
                let _ = self
                    .cancel_and_settle(&open_trigger_ids, "sw-trail-stop")
                    .await;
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
                    warn!(position = %id, "computed zero raw_amount for software trailing stop");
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
                            reason = "trailing_stop",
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
                            "EDGE TRAIL STOP",
                            format!(
                                "{symbol} trail stop {pnl_pct:.1}%\n\
                                 ${invested:.2} in → ${out:.2} out ({pnl:+.2})\n\
                                 peak ${peak:.6} | held {held}\n\
                                 sig: {sig}",
                                symbol = symbol,
                                pnl_pct = pnl_pct,
                                invested = entry_usd,
                                out = total_out,
                                pnl = total_pnl,
                                peak = peak_price,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::TrailingStop,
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
                        self.mark_recently_closed(&mint);
                        if pnl_pct < Decimal::ZERO {
                            self.last_loss_exit_at = Some(Utc::now().timestamp());
                            self.session_loss_mints.insert(mint.clone());
                        }

                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after software trailing stop");
                        }

                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-sw-trail-stop-{}", id),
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
                            "TrailingStop",
                            total_pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "software trailing stop sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::TrailingStop)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, retries, "software trailing stop: tokens in escrow, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "software trailing stop sell failed, will retry next tick");
                            }
                        }
                    }
                }
            }
        }
    }

    /// Step 4: Check portfolio circuit breaker.
    pub(super) async fn check_circuit_breaker(&mut self) -> bool {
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
            // Only send Telegram alert once per CB activation
            if !self.cb_alert_sent {
                self.notify(Alert::warning(
                    "EDGE HALTED",
                    format!(
                        "drawdown {:.1}% >= {:.1}% threshold",
                        drawdown_pct, self.config.circuit_breaker_pct
                    ),
                ))
                .await;
                self.cb_alert_sent = true;
            }
            return true;
        }

        // CB cleared — reset alert flag for next activation
        self.cb_alert_sent = false;
        false
    }
}
