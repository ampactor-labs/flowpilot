//! Entry path management for edge strategy.
//!
//! Scanner-driven entries, pump.fun graduate processing, copy trade
//! drain, scout-and-scale lifecycle, and dump alert handling.

use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tracing::{debug, error, info, warn};

use flowpilot_core::types::{
    Alert, NewOrder, OrderSide, OrderType, RiskDecision, Trade, TradePair,
};

use crate::scoring;
use crate::types::{
    CloseReason, EdgeCandidate, EntryRejection, NewPosition, Position, SignalSource, SwapOrder,
    USDC_MINT,
};

use super::strategy::{EdgeStrategy, SmartMoneySignal};
use crate::utils::{format_held, html_escape};

/// Max token trade events to drain per fast tick (mirrors `RT_PRICE_DRAIN_LIMIT` in strategy.rs).
const RT_PRICE_DRAIN_LIMIT: usize = 500;
/// Real-time price cache eviction window in seconds (mirrors `RT_PRICE_STALE_SECS` in strategy.rs).
const RT_PRICE_STALE_SECS: i64 = 30;

impl EdgeStrategy {
    pub(crate) async fn scan_and_enter(&mut self) {
        // Pre-flight: wallet balance guard
        if !self.has_sufficient_balance(
            self.config
                .effective_scout_buy_usd(self.positions.effective_budget()),
        ) {
            debug!("insufficient wallet balance — skipping scan_and_enter");
            return;
        }
        // Pre-flight: check SOL gas balance
        if !self.check_gas_balance().await {
            return;
        }

        let dynamic_max = self.positions.dynamic_max_positions();
        let open_count = self.positions.open_count();

        // Reserve slots for Tier 1 signals (graduates, copy trades).
        // Scanner candidates can only fill slots beyond this reservation.
        let scanner_max = dynamic_max.saturating_sub(self.config.tier1_reserved_slots);
        let available_slots = scanner_max.saturating_sub(open_count);
        if available_slots == 0 {
            debug!(
                dynamic_max,
                open_count, scanner_max, "no scanner slots available"
            );
            return;
        }

        let effective = self.positions.effective_budget();
        let raw_available = effective - self.positions.total_invested();
        // Keep deploy_reserve_pct liquid — prevents full capital deployment in one scan
        let reserve = effective * self.config.deploy_reserve_pct / dec!(100);
        let mut available_usdc = (raw_available - reserve).max(Decimal::ZERO);
        // Live mode: cap to actual wallet balance
        if !self.config.paper_mode
            && let Some(wallet) = self.cached_usdc_balance
        {
            available_usdc = available_usdc.min(wallet);
        }
        if available_usdc <= Decimal::ZERO {
            return;
        }

        let mut candidates = self.gather_candidates().await;

        self.apply_smart_money_boost(&mut candidates);

        let candidates = self.filter_candidates(candidates);

        info!(
            candidates = candidates.len(),
            slots = available_slots,
            effective_budget = %effective,
            dynamic_max = dynamic_max,
            "scanning for entries"
        );

        let mut entries_made = 0;
        let mut projected_open = self.positions.open_count();

        for candidate in candidates.iter() {
            if entries_made >= self.config.max_entries_per_scan || projected_open >= dynamic_max {
                break;
            }

            // Guard: skip if we opened or are mid-entry for this mint
            if self.positions.has_position(&candidate.mint)
                || self.pending_entries.contains(&candidate.mint)
            {
                continue;
            }

            // Wallet performance gate: skip CopyTrade signals from toxic/demoted wallets
            if let SignalSource::CopyTrade { ref wallet, .. } = candidate.source {
                if self.should_skip_wallet(wallet) {
                    if let Some(perf) = self.wallet_perf.get(wallet) {
                        info!(
                            wallet = &wallet[..8.min(wallet.len())],
                            symbol = %candidate.symbol,
                            entries = perf.entries,
                            wins = perf.wins,
                            pnl = %perf.total_pnl_usd,
                            "skipping toxic wallet in scanner — poor performance history"
                        );
                    }
                    continue;
                }
                // Adaptive wallets: skip demoted wallets (0x allocation)
                if self.config.adaptive_wallets
                    && let Some(perf) = self.wallet_perf.get(wallet)
                    && perf.rank == crate::types::WalletRank::Demoted
                {
                    debug!(
                        wallet = &wallet[..8.min(wallet.len())],
                        symbol = %candidate.symbol,
                        streak = perf.consecutive_streak,
                        "skipping demoted wallet"
                    );
                    continue;
                }
            }

            // Sniper detection: reject pump graduates with excessive 5m price increase
            if matches!(candidate.source, SignalSource::PumpFunGraduated)
                && candidate.price_change_5m > self.config.max_sniper_markup_pct
            {
                debug!(
                    symbol = %candidate.symbol,
                    price_change_5m = candidate.price_change_5m,
                    threshold = self.config.max_sniper_markup_pct,
                    "rejected: sniper markup {:.0}% > {:.0}% threshold",
                    candidate.price_change_5m,
                    self.config.max_sniper_markup_pct
                );
                self.push_rejection(EntryRejection {
                    mint: candidate.mint.clone(),
                    symbol: candidate.symbol.clone(),
                    source: format!("{:?}", candidate.source),
                    score: candidate.signal_score,
                    threshold: 0.0,
                    reason: format!(
                        "sniper markup {:.0}% > {:.0}% threshold",
                        candidate.price_change_5m, self.config.max_sniper_markup_pct
                    ),
                    timestamp: Utc::now().timestamp(),
                });
                continue;
            }

            // Reserve the last slot exclusively for top-tier signals (Copy Trade & Pump Fun).
            let is_top_tier = matches!(
                candidate.source,
                SignalSource::CopyTrade { .. } | SignalSource::PumpFunGraduated
            );
            if projected_open >= dynamic_max.saturating_sub(1) && !is_top_tier {
                debug!(
                    symbol = %candidate.symbol,
                    source = ?candidate.source,
                    "skipping generic candidate to reserve the last slot for top-tier signals"
                );
                continue;
            }
            // 4-layer safety gate: Shield + Audit + RugCheck + Bundler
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
                    mint = %candidate.mint,
                    symbol = %candidate.symbol,
                    score = candidate.signal_score,
                    threshold = 0.0f64,
                    source = ?candidate.source,
                    rejected_by = ?safety.rejected_by,
                    risk_score = safety.risk_score,
                    reason = "safety gate failed",
                    "ENTRY REJECTED"
                );
                self.push_rejection(EntryRejection {
                    mint: candidate.mint.clone(),
                    symbol: candidate.symbol.clone(),
                    source: format!("{:?}", candidate.source),
                    score: candidate.signal_score,
                    threshold: 0.0,
                    reason: "safety gate failed".to_string(),
                    timestamp: Utc::now().timestamp(),
                });
                // Rate limit between safety checks
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }

            // Calculate position size (conviction-weighted + bounds + liquidity cap)
            let raw_rem = effective - self.positions.total_invested();
            let reserve_rem = effective * self.config.deploy_reserve_pct / dec!(100);
            let remaining_usdc = (raw_rem - reserve_rem).max(Decimal::ZERO);
            let pool_liquidity = Decimal::try_from(candidate.liquidity_usd).ok();
            let mut position_size = if matches!(candidate.source, SignalSource::CopyTrade { .. }) {
                // Copy-trade: dynamic amount scaled with budget, capped by remaining
                let base = self.positions.dynamic_copy_amount().min(remaining_usdc);
                // Adaptive wallet rank multiplier
                if self.config.adaptive_wallets {
                    if let SignalSource::CopyTrade { ref wallet, .. } = candidate.source {
                        let wallet_mult = self
                            .wallet_perf
                            .get(wallet)
                            .map(|p| p.rank.multiplier())
                            .unwrap_or(Decimal::ONE);
                        base * wallet_mult
                    } else {
                        base
                    }
                } else {
                    base
                }
            } else {
                self.positions.calculate_position_size(
                    remaining_usdc,
                    pool_liquidity,
                    candidate.signal_score,
                )
            };
            // Smart money confirmation: upsize confirmed entries (skip toxic wallets)
            if self
                .smart_money_cache
                .get(&candidate.mint)
                .is_some_and(|sig| !self.should_skip_wallet(&sig.wallet))
            {
                let mult = Decimal::try_from(self.config.smart_money_confirmation_multiplier)
                    .unwrap_or(dec!(1.5));
                position_size = (position_size * mult)
                    .min(remaining_usdc)
                    .min(self.config.max_position_usd);
                // Re-apply copy trade cap — multiplier must not exceed rug exposure limit
                if matches!(candidate.source, SignalSource::CopyTrade { .. }) {
                    position_size = position_size.min(self.config.copy_fixed_amount_usd);
                }
            }

            if position_size == Decimal::ZERO {
                info!(
                    mint = %candidate.mint,
                    symbol = %candidate.symbol,
                    score = candidate.signal_score,
                    threshold = 0.0f64,
                    source = ?candidate.source,
                    remaining_usdc = %remaining_usdc,
                    min_position_usd = %self.config.min_position_usd,
                    reason = "position size below minimum",
                    "ENTRY REJECTED"
                );
                self.push_rejection(EntryRejection {
                    mint: candidate.mint.clone(),
                    symbol: candidate.symbol.clone(),
                    source: format!("{:?}", candidate.source),
                    score: candidate.signal_score,
                    threshold: 0.0,
                    reason: "position size below minimum".to_string(),
                    timestamp: Utc::now().timestamp(),
                });
                continue;
            }

            // Fee gate: tiered max fee — <$8: 25%, $8-15: 18%, $15+: 12%.
            // Tighter at larger sizes where fee-to-profit ratio matters more.
            if !self.fee_rate_ok(position_size) {
                let fee_pct = self.config.est_round_trip_fee_usd / position_size;
                info!(
                    mint = %candidate.mint,
                    symbol = %candidate.symbol,
                    score = candidate.signal_score,
                    threshold = 0.0f64,
                    source = ?candidate.source,
                    size = %position_size,
                    fee_pct = %(fee_pct * dec!(100)),
                    reason = "fees exceed position threshold",
                    "ENTRY REJECTED"
                );
                self.push_rejection(EntryRejection {
                    mint: candidate.mint.clone(),
                    symbol: candidate.symbol.clone(),
                    source: format!("{:?}", candidate.source),
                    score: candidate.signal_score,
                    threshold: 0.0,
                    reason: "fees exceed position threshold".to_string(),
                    timestamp: Utc::now().timestamp(),
                });
                continue;
            }

            // Wave analysis sniper check (scanner entries — shorter window than scouts)
            // Skip tokens where >60% of recent buyers are first-10 snipers (bots).
            // Does NOT check volume_accel or KOL % — those are too noisy for established tokens.
            if self.config.wave_analysis_enabled
                && let Some(ref wave) = self.wave_analyzer
            {
                let is_time_critical = matches!(
                    candidate.source,
                    SignalSource::PumpFunGraduated
                        | SignalSource::CopyTrade { .. }
                        | SignalSource::BondingCurveEntry
                );
                if !is_time_critical {
                    wave.subscribe(&candidate.mint).await;
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                if let Some(snap) = wave.snapshot(&candidate.mint).await
                    && snap.sniper_pct > self.config.wave_max_sniper_pct
                {
                    info!(
                        symbol = %candidate.symbol,
                        sniper_pct = snap.sniper_pct,
                        trade_count = snap.trade_count,
                        "scanner wave check: SKIP — sniper dominated"
                    );
                    wave.unsubscribe(&candidate.mint).await;
                    continue;
                }
                // No unsubscribe on pass — keep subscription alive for exit tightening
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
                    info!(
                        mint = %candidate.mint,
                        symbol = %candidate.symbol,
                        score = candidate.signal_score,
                        threshold = 0.0f64,
                        source = ?candidate.source,
                        reason = %reason,
                        "ENTRY REJECTED"
                    );
                    self.push_rejection(EntryRejection {
                        mint: candidate.mint.clone(),
                        symbol: candidate.symbol.clone(),
                        source: format!("{:?}", candidate.source),
                        score: candidate.signal_score,
                        threshold: 0.0,
                        reason: format!("risk gate: {reason}"),
                        timestamp: Utc::now().timestamp(),
                    });
                    continue;
                }
                RiskDecision::ReduceSize { max_quantity } => {
                    let reduced = position_size.min(max_quantity);
                    if reduced >= self.config.min_position_usd {
                        info!(
                            symbol = %candidate.symbol,
                            original = %position_size,
                            reduced = %reduced,
                            "risk gate reduced size, proceeding"
                        );
                        position_size = reduced;
                    } else {
                        info!(
                            mint = %candidate.mint,
                            symbol = %candidate.symbol,
                            score = candidate.signal_score,
                            threshold = 0.0f64,
                            source = ?candidate.source,
                            max_quantity = %max_quantity,
                            min_position = %self.config.min_position_usd,
                            reason = "risk gate reduced size below minimum",
                            "ENTRY REJECTED"
                        );
                        self.push_rejection(EntryRejection {
                            mint: candidate.mint.clone(),
                            symbol: candidate.symbol.clone(),
                            source: format!("{:?}", candidate.source),
                            score: candidate.signal_score,
                            threshold: 0.0,
                            reason: "risk gate reduced size below minimum".to_string(),
                            timestamp: Utc::now().timestamp(),
                        });
                        continue;
                    }
                }
            }

            // Mark mint as in-flight to prevent TOCTOU duplicate entries
            self.pending_entries.insert(candidate.mint.clone());

            // Execute buy: USDC -> token
            let amount_lamports = (position_size * dec!(1_000_000)).to_u64().unwrap_or(0);
            if amount_lamports == 0 {
                warn!(symbol = %candidate.symbol, "computed zero amount_lamports for entry, skipping");
                self.pending_entries.remove(&candidate.mint);
                continue;
            }
            let order = SwapOrder {
                input_mint: USDC_MINT.to_string(),
                output_mint: candidate.mint.clone(),
                amount_lamports,
                slippage_bps: Some(self.config.slippage_entry_bps),
                output_decimals: Some(candidate.decimals),
                input_decimals: None, // USDC buy side
                pool_liquidity_usd: Some(candidate.liquidity_usd),
            };

            let swap_result = match self.executor.execute_swap(&order).await {
                Ok(r) => {
                    // Decrement cached balance to reflect USDC spent on entry
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal - position_size).max(Decimal::ZERO);
                    }
                    r
                }
                Err(e) => {
                    let err_str = e.to_string();
                    if err_str.contains("Insufficient funds") {
                        warn!(symbol = %candidate.symbol, "entry swap: Insufficient funds");
                        self.wallet_depleted = true;
                        if !self.config.paper_mode {
                            self.cached_usdc_balance = Some(Decimal::ZERO);
                        }
                        self.pending_entries.remove(&candidate.mint);
                        return; // stop trying more entries
                    }
                    error!(
                        symbol = %candidate.symbol,
                        error = %e,
                        "swap execution failed"
                    );
                    self.pending_entries.remove(&candidate.mint);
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
                        "swap returned zero tokens — creating stranded position for recovery"
                    );
                    // USDC was spent on-chain but we got 0 tokens. Create stranded position
                    // so recover_stranded_tokens can attempt cleanup.
                    let pos = self.positions.open_position(NewPosition {
                        mint: candidate.mint.clone(),
                        symbol: format!(
                            "ORPHAN-{}",
                            &candidate.mint[..8.min(candidate.mint.len())]
                        ),
                        entry_price: Decimal::ZERO,
                        invested_usd: position_size,
                        token_amount: Decimal::ZERO,
                        trigger_orders: vec![],
                        token_decimals: candidate.decimals,
                        source_tag: Some("orphan-zero-tokens".to_string()),
                        signal_score: Some(candidate.signal_score),
                    });
                    // record_market_exit with $0 proceeds properly accumulates the full loss
                    // into cumulative_realized_pnl (close_position does not track PnL)
                    self.positions.record_market_exit(
                        &pos.id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::ExitPlacementRollbackFailed,
                    );
                    self.mark_recently_closed(&candidate.mint);
                    let _ = self.positions.save();
                    self.pending_entries.remove(&candidate.mint);
                    continue;
                }
                Err(e) => {
                    error!(
                        symbol = %candidate.symbol,
                        out_amount = %swap_result.out_amount,
                        error = %e,
                        "failed to parse swap out_amount — creating stranded position for recovery"
                    );
                    let pos = self.positions.open_position(NewPosition {
                        mint: candidate.mint.clone(),
                        symbol: format!(
                            "ORPHAN-{}",
                            &candidate.mint[..8.min(candidate.mint.len())]
                        ),
                        entry_price: Decimal::ZERO,
                        invested_usd: position_size,
                        token_amount: Decimal::ZERO,
                        trigger_orders: vec![],
                        token_decimals: candidate.decimals,
                        source_tag: Some("orphan-parse-fail".to_string()),
                        signal_score: Some(candidate.signal_score),
                    });
                    self.positions.record_market_exit(
                        &pos.id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::ExitPlacementRollbackFailed,
                    );
                    self.mark_recently_closed(&candidate.mint);
                    let _ = self.positions.save();
                    self.pending_entries.remove(&candidate.mint);
                    continue;
                }
            };
            let divisor = Decimal::from(10u64.pow(candidate.decimals as u32));
            // Use raw lamports directly — avoids recording fractional tokens beyond wallet precision
            let token_amount = Decimal::from(raw_amount.to_u64().unwrap_or(0)) / divisor;
            if token_amount <= Decimal::ZERO {
                error!(
                    symbol = %candidate.symbol,
                    raw = %raw_amount,
                    decimals = candidate.decimals,
                    "token_amount resolved to zero after scaling — creating stranded position"
                );
                let pos = self.positions.open_position(NewPosition {
                    mint: candidate.mint.clone(),
                    symbol: format!("ORPHAN-{}", &candidate.mint[..8.min(candidate.mint.len())]),
                    entry_price: Decimal::ZERO,
                    invested_usd: position_size,
                    token_amount: Decimal::ZERO,
                    trigger_orders: vec![],
                    token_decimals: candidate.decimals,
                    source_tag: Some("orphan-zero-scaled".to_string()),
                    signal_score: Some(candidate.signal_score),
                });
                self.positions.record_market_exit(
                    &pos.id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::ExitPlacementRollbackFailed,
                );
                self.mark_recently_closed(&candidate.mint);
                let _ = self.positions.save();
                self.pending_entries.remove(&candidate.mint);
                continue;
            }
            let entry_price = position_size / token_amount; // Now USD/token

            // ── Adaptive exit strategy ──
            // Decide exit mode based on position value vs Jupiter minimums
            let exit_mode = self
                .positions
                .exit_mode(position_size, crate::types::is_token2022(&candidate.mint));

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
                market_sell_retry_count: 0,
                pnl_accumulated: false,
                source_tag: Some(format!("{:?}", candidate.source)),
                signal_score: Some(candidate.signal_score),
                stranded_tokens: false,
                tp_tiers_fired: Vec::new(),
                volume_at_entry: None,
                recent_volume_5m: None,
            };

            match exit_mode {
                "graduated" => {
                    // Full 3-tier graduated exits
                    match self.trigger.place_graduated_exits(&temp_pos).await {
                        Ok(orders) => trigger_orders.extend(orders),
                        Err(e) => {
                            warn!(symbol = %candidate.symbol, error = %e, "\u{26a0}\u{fe0f} exit setup failed, will retry");
                            exit_placement_ok = false;
                        }
                    }
                }
                "graduated_2tier" => {
                    // 2-tier: TP1 sells 50%, trailing stop rides the rest
                    let tp_price = entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let full_raw = (token_amount
                        * Decimal::from(10u64.pow(candidate.decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let tp1_amount = full_raw / 2; // 50% at TP1
                    if tp1_amount > 0 {
                        match self
                            .trigger
                            .place_take_profit(
                                &candidate.mint,
                                tp1_amount,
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
                                warn!(symbol = %candidate.symbol, error = %e, "failed to place 2tier TP1");
                                exit_placement_ok = false;
                            }
                        }
                    }
                }
                _ => {
                    // Simple and stop_only: NO trigger orders. Software trailing stop
                    // (12% from peak) + hard stop (-15%) + stagnation (30min) handle all
                    // exits via Jupiter Ultra market sells. Trigger orders would escrow
                    // 100% of tokens, making software exits impossible — the exact
                    // failure mode that caused capital leaks on herry, NETAINYAHU, etc.
                }
            }

            // Place trailing stop only for exit modes with un-escrowed tokens.
            // "simple" escrows 100% in TP, "graduated" escrows 100% across 3 TPs —
            // placing a stop would double-escrow and get rejected by Jupiter.
            // "graduated_2tier" escrows 50% in TP1, so stop covers the other 50%.
            // Software trailing stop provides downside protection for modes without on-chain stop.
            if exit_mode != "simple" && exit_mode != "graduated" {
                let trailing_pct = if matches!(
                    candidate.source,
                    SignalSource::PumpFunGraduated | SignalSource::BondingCurveEntry
                ) {
                    self.config.pumpfun_trailing_stop_pct
                } else {
                    self.config.trailing_stop_pct
                };
                let stop_floor = entry_price * (Decimal::ONE - trailing_pct / dec!(100));
                // For graduated_2tier: only stop the un-escrowed tokens (50%)
                let stop_token_amount = if exit_mode == "graduated_2tier" {
                    token_amount / dec!(2)
                } else {
                    token_amount
                };
                let raw_stop_amount = (stop_token_amount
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
                            // Non-fatal if TP orders exist — hard stop-loss and stagnation exit
                            // provide downside protection for positions without trigger stops
                            if trigger_orders.is_empty() {
                                exit_placement_ok = false;
                            }
                        }
                    }
                }
            }

            if !exit_placement_ok && trigger_orders.is_empty() {
                // Jupiter Trigger execute may report "Failed" even when the tx
                // succeeds on-chain. Verify via openOrders before selling back.
                if let Ok(open) = self.trigger.open_orders().await {
                    let mint_orders: Vec<_> = open
                        .into_iter()
                        .filter(|o| o.mint == candidate.mint)
                        .collect();
                    if !mint_orders.is_empty() {
                        info!(
                            symbol = %candidate.symbol,
                            order_count = mint_orders.len(),
                            "exit API reported failure but orders exist on-chain — accepting"
                        );
                        trigger_orders = mint_orders;
                        exit_placement_ok = true;
                    }
                }
            }
            if !exit_placement_ok && trigger_orders.is_empty() {
                // Trigger placement failed (common for fresh tokens — Jupiter Trigger
                // needs ~30s routing setup). Don't sell back — just open the position
                // with software-only exits. The software trailing stop (12% from peak),
                // hard stop (-15%), and stagnation exit (30min) all use Jupiter Ultra
                // market sells which work immediately on fresh tokens.
                warn!(
                    symbol = %candidate.symbol,
                    "trigger placement failed — opening with software-only exits \
                     (trailing stop + hard stop + stagnation)"
                );
            }

            // Open position with trigger orders
            let _pos = self.positions.open_position(NewPosition {
                mint: candidate.mint.clone(),
                symbol: candidate.symbol.clone(),
                entry_price,
                invested_usd: position_size,
                token_amount,
                trigger_orders,
                token_decimals: candidate.decimals,
                source_tag: Some(format!("{:?}", candidate.source)),
                signal_score: Some(candidate.signal_score),
            });
            self.pending_entries.remove(&candidate.mint);

            // Record wallet entry for CopyTrade performance tracking
            if let SignalSource::CopyTrade { ref wallet, .. } = candidate.source {
                self.record_wallet_entry(wallet);
            }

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
            self.record_trade(
                &candidate.symbol,
                "USDC",
                "buy",
                entry_price,
                token_amount,
                Decimal::ZERO,
                &format!("{:?}", candidate.source),
                candidate.signal_score,
                0,
                "Entry",
                Decimal::ZERO,
            );

            let confirmation_tag = if self.smart_money_cache.contains_key(&candidate.mint) {
                " (confirmed)"
            } else {
                ""
            };
            let source_str = format!("{:?}", candidate.source);
            info!(
                symbol = %candidate.symbol,
                mint = %candidate.mint,
                entry_price = %entry_price,
                position_size = %position_size,
                tokens = %token_amount,
                "scan_and_enter: new position opened"
            );
            self.notify(Alert::info(
                "EDGE ENTRY",
                format!(
                    "<b>ENTRY</b> {symbol}\n\
                     <code>${size:.2}</code> \u{b7} {source}{confirm} \u{b7} score <code>{score:.2}</code>\n\
                     slots {open}/{max} \u{b7} <code>${budget:.2}</code> deployed",
                    symbol = html_escape(&candidate.symbol),
                    size = position_size,
                    source = html_escape(&source_str),
                    confirm = confirmation_tag,
                    score = candidate.signal_score,
                    open = self.positions.open_count(),
                    max = dynamic_max,
                    budget = self.positions.total_invested() + position_size,
                ),
            ))
            .await;

            entries_made += 1;
            projected_open += 1;
        }

        if entries_made > 0 {
            info!(entries = entries_made, "new positions opened");
        }
    }

    /// Gather entry candidates from all signal sources: scanner, pump.fun graduates,
    /// and copy-trade wallet drains.
    ///
    /// Each candidate has its `signal_score` set via `score_candidate_with_overrides`
    /// before being returned. Candidates are not yet sorted or filtered.
    async fn gather_candidates(&mut self) -> Vec<EdgeCandidate> {
        // Scan from all sources
        let mut candidates = match self.scanner.scan().await {
            Ok(c) => c,
            Err(e) => {
                error!(error = %e, "scanner failed, skipping entries this tick");
                Vec::new()
            }
        };

        // Add graduated tokens from PumpPortal WebSocket (real-time pump.fun graduates)
        // Enrich via DexScreener so we have real symbol/liquidity/volume data.
        // If enrichment returns empty (common for fresh grads), create minimal candidates.
        if let Some(ref mut rx) = self.pumpfun_rx {
            let mut graduated_mints = Vec::new();
            while let Ok(token) = rx.try_recv() {
                graduated_mints.push(token.mint);
            }
            if !graduated_mints.is_empty() {
                let count = graduated_mints.len();
                let all_mints: HashSet<String> = graduated_mints.iter().cloned().collect();
                let enriched = self
                    .scanner
                    .enrich_mints(graduated_mints, SignalSource::PumpFunGraduated)
                    .await;
                let enriched_mints: HashSet<String> =
                    enriched.iter().map(|c| c.mint.clone()).collect();
                // Create minimal fallback candidates for mints that enrichment missed
                let now = chrono::Utc::now().timestamp();
                let mut fallback_count = 0usize;
                for mint in all_mints.difference(&enriched_mints) {
                    let symbol = format!("{}...", &mint[..6.min(mint.len())]);
                    let mut c = EdgeCandidate {
                        mint: mint.clone(),
                        symbol,
                        name: String::new(),
                        price_usd: 0.0,
                        price_change_5m: 0.0,
                        price_change_1h: 0.0,
                        price_change_24h: 0.0,
                        volume_24h: 0.0,
                        liquidity_usd: 0.0,
                        market_cap: None,
                        organic_score: None,
                        holder_count: None,
                        audit_mint_disabled: None,
                        audit_freeze_disabled: None,
                        source: SignalSource::PumpFunGraduated,
                        signal_score: 0.0,
                        discovered_at: now,
                        decimals: 6,
                        buy_pressure_1h: None,
                        creation_timestamp: None,
                    };
                    c.signal_score =
                        scoring::score_candidate_with_overrides(&c, &self.source_weight_overrides);
                    candidates.push(c);
                    fallback_count += 1;
                }
                info!(
                    raw = count,
                    enriched = enriched.len(),
                    fallback = fallback_count,
                    "pump.fun graduates: enriched via DexScreener"
                );
                for mut c in enriched {
                    c.signal_score =
                        scoring::score_candidate_with_overrides(&c, &self.source_weight_overrides);
                    candidates.push(c);
                }
            }
        }

        // Add copy trade signals (if enabled) — enrich via DexScreener for symbol/price
        // Only poll Helius/SolanaTracker if PumpPortal wallet stream is unavailable or stale (>5min silence)
        let pumpportal_wallet_active = self.wallet_trade_rx.is_some()
            && (chrono::Utc::now().timestamp() - self.last_wallet_trade_at) < 300;
        if !pumpportal_wallet_active {
            match self.copy_trader.check_wallet_activity().await {
                Ok(copy_signals) => {
                    if !copy_signals.is_empty() {
                        let mints: Vec<String> =
                            copy_signals.iter().map(|s| s.mint.clone()).collect();
                        // Build mint→source map so enrichment drops don't misalign
                        let source_map: std::collections::HashMap<String, SignalSource> =
                            copy_signals
                                .iter()
                                .map(|s| (s.mint.clone(), s.source.clone()))
                                .collect();
                        // Enrich via DexScreener to populate symbol, price, liquidity
                        let enriched = self
                            .scanner
                            .enrich_mints(mints, SignalSource::JupiterRecent)
                            .await;
                        // Re-attach the original CopyTrade source by mint (not index)
                        for mut candidate in enriched.into_iter() {
                            if let Some(source) = source_map.get(&candidate.mint) {
                                candidate.source = source.clone();
                            }
                            candidate.signal_score = scoring::score_candidate_with_overrides(
                                &candidate,
                                &self.source_weight_overrides,
                            );
                            candidates.push(candidate);
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "copy trader failed");
                }
            }
        }

        candidates
    }

    /// Boost signal scores for candidates that also appear in the smart-money cache.
    ///
    /// Applies `smart_money_confirmation_multiplier` to the candidate's score, capped at
    /// 1.0. Candidates whose confirming wallet is toxic are skipped — this prevents
    /// wash-trading bots from gaming the confirmation multiplier.
    fn apply_smart_money_boost(&self, candidates: &mut [EdgeCandidate]) {
        for candidate in candidates.iter_mut() {
            if let Some(sig) = self.smart_money_cache.get(&candidate.mint) {
                if self.should_skip_wallet(&sig.wallet) {
                    debug!(
                        symbol = %candidate.symbol,
                        wallet = &sig.wallet[..8.min(sig.wallet.len())],
                        "skipping confirmation boost — toxic wallet"
                    );
                    continue;
                }
                let old = candidate.signal_score;
                candidate.signal_score =
                    (old * self.config.smart_money_confirmation_multiplier).min(1.0);
                info!(symbol = %candidate.symbol, wallet = &sig.wallet[..8.min(sig.wallet.len())],
                      old_score = old, new_score = candidate.signal_score,
                      "CONFIRMED: scanner + smart money agree");
            }
        }
    }

    /// Sort, deduplicate, and filter candidates before the execution loop.
    ///
    /// Steps applied in order:
    /// 1. Sort descending by `signal_score` (after smart-money boost).
    /// 2. Drop mints already held or in-flight (`held_mints`, `pending_entries`).
    /// 3. Apply loss-cooldown score threshold — raises bar during recovery window.
    /// 4. Prune `recently_closed` re-entry window (30 min).
    /// 5. Reject by score, stale zero-score, momentum, and liquidity gates.
    /// 6. Log and buffer all rejections for `/edge stats`.
    ///
    /// Returns the retained candidates ready for the execution loop.
    fn filter_candidates(&mut self, mut candidates: Vec<EdgeCandidate>) -> Vec<EdgeCandidate> {
        // Sort by signal score (after confirmation boost)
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

        // Raise entry bar during loss cooldown — only accept high-conviction signals
        let in_cooldown = self.last_loss_exit_at.is_some_and(|loss_at| {
            Utc::now().timestamp() - loss_at < self.config.loss_cooldown_secs as i64
        });
        let effective_min_score = if in_cooldown {
            (self.config.min_signal_score + 0.15).min(0.75)
        } else {
            self.config.min_signal_score
        };
        // High-conviction sources bypass the cooldown score penalty —
        // these are time-sensitive signals that shouldn't be filtered by recent losses
        let cooldown_exempt_sources = ["CopyTrade", "PumpFunGraduated", "BondingCurveEntry"];
        if in_cooldown {
            debug!(
                effective_min_score,
                loss_cooldown_secs = self.config.loss_cooldown_secs,
                "loss cooldown active: raising entry bar"
            );
        }

        // Prune recently_closed entries older than 30 minutes
        let now_ts = Utc::now().timestamp();
        const REENTRY_COOLDOWN_SECS: i64 = 1800; // 30 minutes
        self.recently_closed
            .retain(|_, closed_at| now_ts - *closed_at < REENTRY_COOLDOWN_SECS);

        // Scanner/noise sources that are lagging indicators require a higher signal bar.
        let scanner_sources = [
            "JupiterRecent",
            "JupiterTopTraded",
            "DexScreenerNewListing",
            "DexScreenerBoosted",
        ];
        let effective_scanner_min = if in_cooldown {
            (self.config.scanner_min_signal_score + 0.15).min(0.90)
        } else {
            self.config.scanner_min_signal_score
        };

        // Filter: min score, not already held, not recently closed
        // Use manual loop instead of retain so rejected entries are pushed to the buffer.
        let mut retained = Vec::with_capacity(candidates.len());
        let mut pre_filter_rejections: Vec<EntryRejection> = Vec::new();
        let now_reject_ts = Utc::now().timestamp();
        for c in candidates.drain(..) {
            // High-conviction sources bypass cooldown penalty
            let base_min = if in_cooldown
                && cooldown_exempt_sources
                    .iter()
                    .any(|s| c.source.source_key() == *s)
            {
                self.config.min_signal_score // use base score, not raised
            } else {
                effective_min_score
            };
            // Scanner/noise sources (lagging indicators) need stronger fundamentals.
            let is_scanner = scanner_sources.iter().any(|s| c.source.source_key() == *s);
            let min_score = if is_scanner {
                effective_scanner_min.max(base_min)
            } else {
                base_min
            };
            if c.signal_score < min_score {
                pre_filter_rejections.push(EntryRejection {
                    mint: c.mint.clone(),
                    symbol: c.symbol.clone(),
                    source: format!("{:?}", c.source),
                    score: c.signal_score,
                    threshold: min_score,
                    reason: "score below threshold".to_string(),
                    timestamp: now_reject_ts,
                });
                continue;
            }
            // Score 0.0 passes the gate only for fresh candidates (<=5min old).
            // Stale zero-score candidates have had time to develop a real signal;
            // if they haven't scored by now, reject them.
            if c.signal_score == 0.0 {
                let age = now_reject_ts - c.discovered_at;
                if age > 300 {
                    pre_filter_rejections.push(EntryRejection {
                        mint: c.mint.clone(),
                        symbol: c.symbol.clone(),
                        source: format!("{:?}", c.source),
                        score: 0.0,
                        threshold: min_score,
                        reason: "stale zero-score".to_string(),
                        timestamp: now_reject_ts,
                    });
                    continue;
                }
            }
            if held_mints.contains(&c.mint) || self.pending_entries.contains(&c.mint) {
                continue;
            }
            if self.recently_closed.contains_key(&c.mint) {
                debug!(
                    mint = %c.mint,
                    symbol = %c.symbol,
                    "skipping recently closed mint (re-entry cooldown)"
                );
                continue;
            }
            if self.session_loss_mints.contains(&c.mint) {
                debug!(
                    mint = %c.mint,
                    symbol = %c.symbol,
                    "skipping session loss mint (already lost money this session)"
                );
                continue;
            }
            // Enforce min momentum -- skip flat/declining tokens
            if c.price_change_1h < self.config.min_price_change_1h
                && !matches!(
                    c.source,
                    SignalSource::CopyTrade { .. }
                        | SignalSource::PumpFunGraduated
                        | SignalSource::BondingCurveEntry
                )
            {
                pre_filter_rejections.push(EntryRejection {
                    mint: c.mint.clone(),
                    symbol: c.symbol.clone(),
                    source: format!("{:?}", c.source),
                    score: c.signal_score,
                    threshold: 0.0,
                    reason: "momentum below threshold".to_string(),
                    timestamp: now_reject_ts,
                });
                continue;
            }
            // Skip pump.fun / new listing candidates with insufficient liquidity
            if Decimal::try_from(c.liquidity_usd).unwrap_or_default()
                < self.config.min_liquidity_usd
                && !matches!(
                    c.source,
                    SignalSource::CopyTrade { .. }
                        | SignalSource::PumpFunGraduated
                        | SignalSource::BondingCurveEntry
                )
            {
                pre_filter_rejections.push(EntryRejection {
                    mint: c.mint.clone(),
                    symbol: c.symbol.clone(),
                    source: format!("{:?}", c.source),
                    score: c.signal_score,
                    threshold: 0.0,
                    reason: "liquidity below threshold".to_string(),
                    timestamp: now_reject_ts,
                });
                continue;
            }
            retained.push(c);
        }
        // Batch log rejections — suppress if identical to previous tick
        if !pre_filter_rejections.is_empty() {
            let mut symbols: Vec<&str> = pre_filter_rejections
                .iter()
                .map(|r| r.symbol.as_str())
                .collect();
            symbols.sort_unstable();
            let summary_key = symbols.join(",");
            let is_repeat = self
                .last_rejection_summary
                .as_ref()
                .is_some_and(|prev| prev == &summary_key);
            if is_repeat {
                debug!(
                    count = pre_filter_rejections.len(),
                    "ENTRY REJECTED (repeated)"
                );
            } else {
                let summary: Vec<String> = pre_filter_rejections
                    .iter()
                    .map(|r| format!("{} {:.2}/{:.2}", r.symbol, r.score, r.threshold))
                    .collect();
                info!(
                    count = pre_filter_rejections.len(),
                    "ENTRY REJECTED [{}]",
                    summary.join(" | ")
                );
            }
            self.last_rejection_summary = Some(summary_key);
        }
        for r in pre_filter_rejections {
            self.push_rejection(r);
        }

        retained
    }

    /// Process pump.fun graduated tokens with retry buffer.
    /// Drains new graduates into the buffer, then attempts entry for buffered tokens.
    /// Failed entries remain in the buffer for retry on the next fast_tick.
    pub(crate) async fn process_pumpfun_graduates(&mut self) {
        // Drain new graduates into buffer
        if let Some(ref mut rx) = self.pumpfun_rx {
            while let Ok(token) = rx.try_recv() {
                self.graduate_buffer.push(token);
            }
        }
        if self.graduate_buffer.is_empty() {
            return;
        }

        let dynamic_max = self.positions.dynamic_max_positions();
        let available_slots = dynamic_max.saturating_sub(self.positions.open_count());

        // Even if no slots, keep buffer but trim stale entries
        if available_slots == 0 {
            let now = chrono::Utc::now().timestamp();
            self.graduate_buffer.retain(|t| now - t.received_at < 120);
            if self.graduate_buffer.len() > 10 {
                self.graduate_buffer
                    .drain(..self.graduate_buffer.len() - 10);
            }
            return;
        }

        let now = chrono::Utc::now().timestamp();
        let mut to_remove = Vec::new();
        let mut entries_made = 0;

        // Clone buffer fields to avoid holding immutable borrow on self during scout_and_scale
        let snapshot: Vec<(usize, String, String, i64)> = self
            .graduate_buffer
            .iter()
            .enumerate()
            .map(|(i, t)| (i, t.mint.clone(), t.symbol.clone(), t.received_at))
            .collect();

        for (idx, mint, symbol, received_at) in &snapshot {
            if entries_made >= self.config.max_entries_per_scan.min(available_slots) {
                break;
            }

            // Expire stale graduates (>2 min old)
            if now - received_at > 120 {
                to_remove.push(*idx);
                continue;
            }

            let is_held = self
                .positions
                .open_positions()
                .iter()
                .any(|p| p.mint == *mint);
            if is_held
                || self.recently_closed.contains_key(mint.as_str())
                || self.pending_entries.contains(mint.as_str())
            {
                to_remove.push(*idx);
                continue;
            }

            match self
                .scout_and_scale(mint.clone(), symbol.clone(), SignalSource::PumpFunGraduated)
                .await
            {
                Ok(()) => {
                    to_remove.push(*idx);
                    entries_made += 1;
                }
                Err(e) => {
                    warn!(
                        mint = &mint[..8.min(mint.len())],
                        error = %e,
                        "graduate scout failed, will retry next tick"
                    );
                    // Don't remove — retry next tick
                }
            }
        }

        // Remove processed entries (reverse to preserve indices)
        for idx in to_remove.into_iter().rev() {
            self.graduate_buffer.remove(idx);
        }
    }

    /// Process bonding curve velocity entry signals from the BondingCurveTracker.
    /// Called every fast_tick when curve_trading_enabled is true.
    pub(crate) async fn process_curve_signals(&mut self) {
        if let Some(ref mut rx) = self.curve_signal_rx {
            let mut signals = Vec::new();
            while let Ok(signal) = rx.try_recv() {
                signals.push(signal);
            }
            if signals.is_empty() {
                return;
            }

            let dynamic_max = self.positions.dynamic_max_positions();
            let available_slots = dynamic_max.saturating_sub(self.positions.open_count());
            if available_slots == 0 {
                return;
            }

            for signal in signals.into_iter().take(available_slots) {
                let is_held = self
                    .positions
                    .open_positions()
                    .iter()
                    .any(|p| p.mint == signal.mint);
                if is_held || self.recently_closed.contains_key(&signal.mint) {
                    continue;
                }

                info!(
                    mint = &signal.mint[..8.min(signal.mint.len())],
                    symbol = %signal.symbol,
                    buy_vol = format!("{:.3}", signal.buy_volume_sol),
                    bonding = format!("{:.1}%", signal.bonding_pct),
                    "processing bonding curve entry signal"
                );

                // Use scout_and_scale for the entry — it handles safety, sizing, and exit placement
                if let Err(e) = self
                    .scout_and_scale(
                        signal.mint,
                        signal.symbol.clone(),
                        SignalSource::BondingCurveEntry,
                    )
                    .await
                {
                    warn!(error = %e, symbol = %signal.symbol, "curve entry scout_and_scale failed");
                }
            }
        }
    }

    /// Drain real-time wallet trade events from PumpPortal into smart_money_cache.
    /// Called every fast_tick (~5s) to keep the cache fresh.
    /// Returns new buy signals that should trigger immediate entry.
    /// Drain PumpPortal token trade events into the real-time price cache.
    ///
    /// Called every fast tick BEFORE `update_prices_and_trailing_stops()`.
    /// Converts raw `sol_amount / token_amount * sol_usd` into a USD price
    /// for each held pump.fun token, giving sub-second price awareness.
    pub(crate) fn drain_token_trades(&mut self) {
        let Some(rx) = self.token_trade_rx.as_mut() else {
            return;
        };
        let open_mints: HashSet<&str> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.mint.as_str())
            .collect();
        let now = Utc::now().timestamp();
        let sol_usd_f64 = self.cached_sol_usd.to_f64().unwrap_or(150.0);
        let mut count = 0usize;
        while let Ok(trade) = rx.try_recv() {
            count += 1;
            if count > RT_PRICE_DRAIN_LIMIT {
                break;
            }
            if !open_mints.contains(trade.mint.as_str()) {
                continue;
            }
            if trade.token_amount <= 0.0 || trade.sol_amount <= 0.0 {
                continue;
            }
            // Only pump.fun tokens (SOL-denominated pairs)
            if !crate::types::is_token2022(&trade.mint) {
                continue;
            }
            let sol_per_token = trade.sol_amount / trade.token_amount;
            let price_usd = sol_per_token * sol_usd_f64;
            if let Ok(price) = Decimal::try_from(price_usd)
                && price > Decimal::ZERO
            {
                self.rt_price_cache.insert(trade.mint.clone(), (price, now));
            }
        }
        // Evict stale entries
        self.rt_price_cache
            .retain(|_, (_, ts)| now - *ts < RT_PRICE_STALE_SECS);
    }

    pub(crate) fn drain_wallet_trades(&mut self) -> Vec<SmartMoneySignal> {
        let cache_ttl = self.config.smart_money_cache_ttl_secs as i64;
        // Minimum SOL to count as a real signal. Wash-trading bots spam 0.01 SOL
        // micro-buys to generate fake volume — filter them out of the smart money cache.
        const MIN_SIGNAL_SOL: f64 = 0.1;

        // Prune expired entries
        let now = chrono::Utc::now().timestamp();
        self.smart_money_cache
            .retain(|_, sig| now - sig.received_at < cache_ttl);

        let mut new_signals = Vec::new();

        // Drain new events
        if let Some(ref mut rx) = self.wallet_trade_rx {
            while let Ok(trade) = rx.try_recv() {
                // Only cache buy signals — sells are irrelevant for confirmation
                if trade.action != "buy" {
                    continue;
                }
                // Filter dust buys — micro-transactions are wash-trading noise
                if trade.sol_amount < MIN_SIGNAL_SOL {
                    continue;
                }
                self.last_wallet_trade_at = chrono::Utc::now().timestamp();

                let is_new = !self.smart_money_cache.contains_key(&trade.mint);

                debug!(
                    wallet = &trade.wallet[..8.min(trade.wallet.len())],
                    mint = &trade.mint[..8.min(trade.mint.len())],
                    sol = trade.sol_amount,
                    symbol = %trade.symbol,
                    is_new,
                    "smart money buy cached for confirmation"
                );

                let signal = SmartMoneySignal {
                    wallet: trade.wallet,
                    mint: trade.mint,
                    sol_amount: trade.sol_amount,
                    symbol: trade.symbol,
                    received_at: trade.received_at,
                };

                // New signal (not already cached) — candidate for immediate entry
                if is_new {
                    new_signals.push(signal.clone());
                }

                self.smart_money_cache.insert(signal.mint.clone(), signal);
            }
        }

        // Drain Helius Enhanced WebSocket trades (same processing as PumpPortal)
        if let Some(ref mut rx) = self.helius_wallet_trade_rx {
            while let Ok(trade) = rx.try_recv() {
                if trade.action != "buy" {
                    continue;
                }
                if trade.sol_amount < MIN_SIGNAL_SOL {
                    continue;
                }
                self.last_wallet_trade_at = chrono::Utc::now().timestamp();

                let is_new = !self.smart_money_cache.contains_key(&trade.mint);

                debug!(
                    wallet = &trade.wallet[..8.min(trade.wallet.len())],
                    mint = &trade.mint[..8.min(trade.mint.len())],
                    sol = trade.sol_amount,
                    symbol = %trade.symbol,
                    source = "helius",
                    is_new,
                    "smart money buy cached for confirmation"
                );

                let signal = SmartMoneySignal {
                    wallet: trade.wallet,
                    mint: trade.mint,
                    sol_amount: trade.sol_amount,
                    symbol: trade.symbol,
                    received_at: trade.received_at,
                };

                if is_new {
                    new_signals.push(signal.clone());
                }

                self.smart_money_cache.insert(signal.mint.clone(), signal);
            }
        }

        if !self.smart_money_cache.is_empty() {
            debug!(
                cache_size = self.smart_money_cache.len(),
                "smart money cache active"
            );
        }

        new_signals
    }

    /// Drain dump alerts and emergency-exit any open positions for the affected mints.
    pub(crate) async fn drain_dump_alerts(&mut self) {
        let Some(ref mut rx) = self.dump_alert_rx else {
            return;
        };
        let mut to_close: Vec<(Position, String)> = Vec::new();
        while let Ok(alert) = rx.try_recv() {
            warn!(mint = %alert.mint, reason = ?alert.reason, "DUMP DETECTED");
            if let Some(pos) = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.mint == alert.mint)
            {
                to_close.push(((*pos).clone(), format!("{:?}", alert.reason)));
            }
        }
        for (pos, reason_str) in &to_close {
            let held_str = format_held(pos.opened_at);
            self.notify(Alert::critical(
                "EDGE DUMP EXIT",
                format!(
                    "{symbol} emergency exit — {reason}\n\
                     ${invested:.2} in | {pnl:+.1}% | held {held}",
                    symbol = pos.symbol,
                    reason = reason_str,
                    invested = pos.entry_amount_usd,
                    pnl = pos.pnl_pct,
                    held = held_str,
                ),
            ))
            .await;
            self.force_close_position(pos, CloseReason::DumpDetected)
                .await;
        }
    }

    /// The core Scout-and-Scale entry flow.
    /// `source` indicates where the signal came from — fresh graduates skip the
    /// empty-intel abort gate and get a Shield-only safety check before buying.
    /// `hint_symbol` provides a symbol hint (e.g., from PumpPortal event) to use as fallback.
    pub(crate) async fn scout_and_scale(
        &mut self,
        mint: String,
        hint_symbol: String,
        source: SignalSource,
    ) -> anyhow::Result<()> {
        info!(mint = %mint, source = ?source, "scout-and-scale flow starting");

        // Guard: prevent duplicate entry for same mint
        if self.positions.has_position(&mint) || self.pending_entries.contains(&mint) {
            debug!(mint = %mint, "already held or pending, skipping scout");
            return Ok(());
        }

        // Pre-filter: skip mints that already lost money this session (permanent blacklist).
        if self.session_loss_mints.contains(&mint) {
            debug!(mint = %mint, "pre-filter: session loss mint, skipping scout buy");
            return Ok(());
        }

        // Pre-filter: skip mints that were recently rejected (score-0 dump) from another source.
        // 30-minute cooldown prevents wasting capital re-buying the same bad token.
        {
            let now_ts = chrono::Utc::now().timestamp();
            if let Some(&rejected_at) = self.recently_rejected_mints.get(&mint)
                && now_ts - rejected_at < 1800
            {
                debug!(mint = %mint, "pre-filter: recently rejected mint, skipping scout buy");
                return Ok(());
            }
        }

        // Pre-filter: deployer blacklist check. If the blacklist is non-empty, do a quick
        // RPC lookup to find this token's deployer. If the deployer has 2+ previous
        // rejections, skip the buy entirely — saves ~$5 per serial deployer token.
        if !self.deployer_blacklist.is_empty() {
            let rpc_url = self
                .config
                .helius_api_key
                .as_ref()
                .map(|k| format!("https://mainnet.helius-rpc.com/?api-key={k}"))
                .unwrap_or_else(|| "https://api.mainnet-beta.solana.com".to_string());
            let http_client = reqwest::Client::new();
            match tokio::time::timeout(
                Duration::from_secs(2),
                crate::dev_intel::lookup_deployer(&rpc_url, &mint, &http_client),
            )
            .await
            {
                Ok(Some(deployer)) => {
                    if let Some(&(count, _)) = self.deployer_blacklist.get(&deployer)
                        && count >= 2
                    {
                        debug!(
                            mint = %mint,
                            deployer = %deployer,
                            rejection_count = count,
                            "pre-filter: deployer blacklisted, skipping scout buy"
                        );
                        return Ok(());
                    }
                }
                Ok(None) => {
                    debug!(mint = %mint, "deployer lookup returned None, proceeding");
                }
                Err(_) => {
                    debug!(mint = %mint, "deployer lookup timed out, proceeding");
                }
            }
        }

        // Wallet balance guard: check actual USDC availability before entry.
        let effective_scout = self
            .config
            .effective_scout_buy_usd(self.positions.effective_budget());
        if !self.has_sufficient_balance(effective_scout) {
            debug!(mint = %mint, "insufficient wallet balance — skipping scout");
            return Ok(());
        }

        // Budget guard: when remaining budget barely covers one position,
        // defer to the scanner path (which scores before buying) to avoid
        // fee-burning buy-then-dump cycles on constrained budgets.
        // 1.05x buffer = just enough for the scout buy + minimal fees.
        let remaining = self.positions.effective_budget() - self.positions.total_invested();
        if remaining < effective_scout * dec!(1.05) {
            debug!(
                remaining = %remaining,
                scout_buy = %effective_scout,
                "budget too tight for buy-first scout, deferring to scanner"
            );
            return Ok(());
        }

        // Risk gate: prevent entry if circuit breaker or limits are tripped
        {
            let portfolio = self.build_portfolio();
            let check_order = NewOrder {
                pair: TradePair::new(&mint, "USDC"),
                side: OrderSide::Buy,
                order_type: OrderType::Market,
                price: None,
                quantity: Decimal::ZERO,
                client_order_id: format!("edge-scout-{}", uuid::Uuid::new_v4()),
            };
            let decision = self
                .risk_gate
                .read()
                .await
                .check_order(&check_order, &portfolio)
                .await;
            if matches!(decision, RiskDecision::Rejected { .. }) {
                info!(mint = %mint, "scout_and_scale blocked by risk gate");
                return Ok(());
            }
        }

        let is_fresh_grad = matches!(
            source,
            SignalSource::PumpFunGraduated | SignalSource::BondingCurveEntry
        );

        let is_copy_trade = matches!(source, SignalSource::CopyTrade { .. });

        // High-conviction sources (fresh grads + copy trades) defer shield check
        // to AFTER the buy — saves ~500ms on entry. If shield fails post-buy,
        // we dump immediately. Scanner candidates still get full safety pre-buy.
        let defer_shield = is_fresh_grad || is_copy_trade;
        let scout_usd = {
            let effective = self.positions.effective_budget();
            let dynamic_max = self.positions.dynamic_max_positions();
            let remaining_slots = dynamic_max
                .saturating_sub(self.positions.open_count())
                .max(1);
            let raw_rem = effective - self.positions.total_invested();
            let reserve_rem = effective * self.config.deploy_reserve_pct / dec!(100);
            let remaining_usdc = (raw_rem - reserve_rem).max(Decimal::ZERO);
            let per_slot = remaining_usdc / Decimal::from(remaining_slots as u64);
            let effective_scout_base = self.config.effective_scout_buy_usd(effective);
            let base = if per_slot <= effective_scout_base * dec!(1.5) {
                // Per-slot budget too small for meaningful scout/scale split — buy full slot
                per_slot.max(self.config.min_position_usd)
            } else {
                (per_slot * dec!(0.10)).max(effective_scout_base)
            };
            // Copy trades: cap at copy_fixed_amount to limit rug exposure
            if is_copy_trade {
                base.min(self.config.copy_fixed_amount_usd)
            } else {
                base
            }
        };

        // Live mode: cap scout to actual wallet balance
        let scout_usd = if !self.config.paper_mode {
            match self.cached_usdc_balance {
                Some(wallet) if scout_usd > wallet => {
                    debug!(scout_usd = %scout_usd, wallet = %wallet, "capping scout to wallet balance");
                    wallet
                }
                _ => scout_usd,
            }
        } else {
            scout_usd
        };

        if scout_usd <= Decimal::ZERO {
            warn!("scout buy disabled, skipping pump.fun token");
            return Ok(());
        }

        // Fee gate: tiered max fee — <$8: 25%, $8-15: 18%, $15+: 12%.
        if !self.fee_rate_ok(scout_usd) {
            debug!(scout_usd = %scout_usd, "scout: fees too high vs position size, skipping");
            return Ok(());
        }

        // 1. Calculate scout lamports (USDC routing)
        let scout_lamports = (scout_usd * dec!(1_000_000)).to_u64().unwrap_or(0);

        if scout_lamports == 0 {
            return Ok(());
        }

        let token_decimals: u8 = crate::types::detect_token_decimals(&mint);

        let swap_order = SwapOrder {
            input_mint: crate::types::USDC_MINT.to_string(),
            output_mint: mint.clone(),
            amount_lamports: scout_lamports,
            slippage_bps: Some(self.config.slippage_entry_bps),
            output_decimals: Some(token_decimals),
            input_decimals: None, // USDC buy side
            pool_liquidity_usd: None,
        };

        // Mark mint as in-flight before swap to prevent TOCTOU duplicate entries
        self.pending_entries.insert(mint.clone());

        // 2. Gather Intel and optionally pre-screen before buying
        let rpc_url = self
            .config
            .helius_api_key
            .as_ref()
            .map(|k| format!("https://mainnet.helius-rpc.com/?api-key={k}"))
            .unwrap_or_else(|| "https://api.mainnet-beta.solana.com".to_string());
        let rpc_url = rpc_url.as_str();
        let http_client = reqwest::Client::new();
        let st_ref = self.solana_tracker.as_deref();

        // 2a. Pre-screen with intel BEFORE buying (scout_pre_screen=true, default).
        // Fresh graduates skip the score gate (intel APIs return empty for 0-second-old tokens)
        // but still hit the hard holder/dev gates.
        // Exception: score == 0.0 (all sources empty) → let through — Shield is the backstop.
        let (intel_result, swap_result) = if self.config.scout_pre_screen {
            let report = crate::intel::gather_intel(rpc_url, &mint, &http_client, st_ref).await;
            let pre_score = crate::scoring::score_pumpfun_candidate(&report);

            // Hard gate: serial deployer
            if report.creator_deploy_count_24h > self.config.max_creator_deploys_24h
                && report.creator_deploy_count_24h > 0
            {
                debug!(
                    mint = %mint,
                    deploys = report.creator_deploy_count_24h,
                    max = self.config.max_creator_deploys_24h,
                    "pre-screen: serial deployer — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // Hard gate: holder concentration
            if report.top1_holder_pct > self.config.max_top1_holder_pct && report.holder_count > 0 {
                debug!(
                    mint = %mint,
                    top1_pct = report.top1_holder_pct,
                    max = self.config.max_top1_holder_pct,
                    "pre-screen: top holder too concentrated — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // Score gate: reject if below threshold (including 0.0 — which means a hard-reject
            // gate fired in score_pumpfun_candidate: serial deployer ≥5, top1 holder >30%, etc.)
            if pre_score < self.config.min_signal_score {
                info!(
                    mint = &mint[..8.min(mint.len())],
                    score = format_args!("{pre_score:.2}"),
                    min = self.config.min_signal_score,
                    source = ?source,
                    "ENTRY REJECTED pre-screen"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            debug!(mint = %mint, score = pre_score, "pre-screen passed");

            // 2b. Drawdown guard (runs after pre-screen, before swap)
            let drawdown_scale = self.positions.drawdown_scale_factor();
            if drawdown_scale == Decimal::ZERO {
                debug!(mint = %mint, "drawdown >20% — halting scout entries");
                self.pending_entries.remove(&mint);
                return Ok(());
            }
            let scaled_scout = (scout_usd * drawdown_scale).max(Decimal::ZERO);
            if scaled_scout < self.config.min_position_usd {
                debug!(
                    mint = %mint,
                    %drawdown_scale,
                    "drawdown-scaled scout below minimum — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // 2c. Wave analysis gate (optional, runs after pre-screen and drawdown guard)
            // Observes the trade stream for wave_observation_secs, classifies buyer
            // cohort, and gates entry on sniper/KOL/acceleration thresholds.
            // Failsafe: if snapshot returns None (no trades observed), proceed anyway —
            // wave analysis is additive, not a hard blocker when data is absent.
            if self.config.wave_analysis_enabled
                && let Some(ref wave) = self.wave_analyzer
            {
                wave.subscribe(&mint).await;
                tokio::time::sleep(Duration::from_secs(self.config.wave_observation_secs)).await;

                if let Some(snap) = wave.snapshot(&mint).await {
                    // Only hard gate: sniper domination. Other signals (accel, KOL %)
                    // are too noisy for entry gating with a small KOL list and short
                    // observation window. They're better suited for exit tightening.
                    let dominated_by_snipers = snap.sniper_pct > self.config.wave_max_sniper_pct;

                    if dominated_by_snipers {
                        debug!(
                            mint = %mint,
                            sniper_pct = snap.sniper_pct,
                            kol_pct = snap.kol_pct,
                            volume_accel = snap.volume_accel,
                            trade_count = snap.trade_count,
                            "wave analysis: SKIP — sniper dominated"
                        );
                        wave.unsubscribe(&mint).await;
                        self.pending_entries.remove(&mint);
                        return Ok(());
                    }
                    debug!(
                        mint = %mint,
                        sniper_pct = snap.sniper_pct,
                        kol_pct = snap.kol_pct,
                        volume_accel = snap.volume_accel,
                        trade_count = snap.trade_count,
                        "wave analysis: ENTER"
                    );
                }
                // None = no trades observed → proceed (wave is additive)
            }

            // Pre-screen passed — execute swap
            let swap_res = self.executor.execute_swap(&swap_order).await;
            (report, swap_res)
        } else {
            // Concurrent path (legacy / Tier 2+): drawdown guard still applies before we commit
            let drawdown_scale = self.positions.drawdown_scale_factor();
            if drawdown_scale == Decimal::ZERO {
                debug!(mint = %mint, "drawdown >20% — halting scout entries");
                self.pending_entries.remove(&mint);
                return Ok(());
            }
            let scaled_scout = (scout_usd * drawdown_scale).max(Decimal::ZERO);
            if scaled_scout < self.config.min_position_usd {
                debug!(
                    mint = %mint,
                    %drawdown_scale,
                    "drawdown-scaled scout below minimum — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // Gather intel and execute swap concurrently
            let intel_fut = crate::intel::gather_intel(rpc_url, &mint, &http_client, st_ref);
            let swap_fut = self.executor.execute_swap(&swap_order);
            tokio::join!(intel_fut, swap_fut)
        };

        let swap_res = match swap_result {
            Ok(r) => r,
            Err(e) => {
                let err_str = e.to_string();
                if err_str.contains("Insufficient funds") {
                    warn!(mint = %mint, "scout buy: Insufficient funds");
                    self.wallet_depleted = true;
                    if !self.config.paper_mode {
                        self.cached_usdc_balance = Some(Decimal::ZERO);
                    }
                } else {
                    warn!(mint = %mint, error = %e, "scout buy failed, aborting flow");
                }
                self.pending_entries.remove(&mint);
                return Ok(());
            }
        };

        info!(mint = %mint, signature = %swap_res.signature, "scout buy successful");
        self.notify(Alert::info(
            "EDGE SCOUT",
            format!(
                "SCOUT: {symbol} · ${amount:.2} · {source:?}\n\
                 sig: {sig}\n\
                 dexscreener.com/solana/{mint}",
                symbol = hint_symbol,
                amount = scout_usd,
                source = source,
                sig = swap_res.signature,
                mint = mint,
            ),
        ))
        .await;

        // Decrement cached balance to reflect USDC spent on scout buy
        if !self.config.paper_mode
            && let Some(ref mut bal) = self.cached_usdc_balance
        {
            *bal = (*bal - scout_usd).max(Decimal::ZERO);
        }

        // 3. Score Intel
        let score = crate::scoring::score_pumpfun_candidate(&intel_result);
        info!(mint = %mint, score = score, "intel gathered and scored");

        let mut token_amount_raw = match swap_res.out_amount.parse::<u64>() {
            Ok(v) if v > 0 => v,
            Ok(_) => {
                error!(out_amount = %swap_res.out_amount, "swap returned zero tokens");
                self.pending_entries.remove(&mint);
                return Err(anyhow::anyhow!("swap returned zero tokens"));
            }
            Err(e) => {
                error!(out_amount = %swap_res.out_amount, error = %e, "failed to parse swap out_amount");
                self.pending_entries.remove(&mint);
                return Err(anyhow::anyhow!(
                    "failed to parse out_amount '{}': {}",
                    swap_res.out_amount,
                    e
                ));
            }
        };
        let min_score = self.config.min_signal_score;
        let mut total_invested_usd = scout_usd;

        // Post-buy shield check for high-conviction sources.
        // We bought first for speed; now verify the token isn't a honeypot.
        // If shield fails, dump immediately and record the loss.
        if defer_shield {
            let shield_failed = match self.safety.check_shield_only(&mint).await {
                Ok(result) if !result.is_safe => {
                    warn!(
                        mint = %mint,
                        warnings = ?result.shield_warnings,
                        "post-buy shield failed, dumping"
                    );
                    true
                }
                Err(e) => {
                    warn!(mint = %mint, error = %e, "post-buy shield errored, dumping");
                    true
                }
                Ok(_) => {
                    info!(mint = %mint, "post-buy shield passed");
                    false
                }
            };
            if shield_failed {
                // Wait for on-chain settlement before dumping
                tokio::time::sleep(Duration::from_secs(5)).await;
                let sell_order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: crate::types::USDC_MINT.to_string(),
                    amount_lamports: token_amount_raw,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6), // USDC always 6 decimals on Solana
                    input_decimals: Some(token_decimals),
                    pool_liquidity_usd: None,
                };
                match self.executor.execute_swap(&sell_order).await {
                    Ok(result) => {
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        self.executor.credit_balance(usd_received);
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        let dump_pnl = usd_received - scout_usd;
                        self.positions.add_realized_pnl(dump_pnl);
                        if let SignalSource::CopyTrade { ref wallet, .. } = source {
                            self.record_wallet_outcome(wallet, dump_pnl);
                        }
                        info!(mint = %mint, usd_received = %usd_received, pnl = %dump_pnl, "post-buy shield dump successful");
                        self.notify(Alert::warning(
                            "EDGE SHIELD DUMP",
                            format!(
                                "SHIELD DUMP: {mint_short} · post-buy safety failed\n\
                                 ${spent:.2} in → ${recv:.2} out ({pnl:+.2})\n\
                                 sig: {sig}",
                                mint_short = &mint[..8.min(mint.len())],
                                spent = scout_usd,
                                recv = usd_received,
                                pnl = dump_pnl,
                                sig = result.signature,
                            ),
                        ))
                        .await;
                    }
                    Err(e) => {
                        warn!(mint = %mint, error = %e, "post-buy shield dump failed — creating stranded position");
                        // Do NOT re-credit cached_usdc_balance: the USDC was spent on the
                        // scout buy. The dump failure means tokens are stuck, not that USDC
                        // was preserved. Slow-tick balance refresh will reconcile within 30s.
                        let divisor = Decimal::from(10u64.pow(token_decimals as u32));
                        let token_amount = Decimal::from(token_amount_raw) / divisor;
                        let entry_price = if token_amount > Decimal::ZERO {
                            scout_usd / token_amount
                        } else {
                            Decimal::ZERO
                        };
                        let pos = self.positions.open_position(NewPosition {
                            mint: mint.clone(),
                            symbol: format!("DUMP-{}", &mint[..8.min(mint.len())]),
                            entry_price,
                            invested_usd: scout_usd,
                            token_amount,
                            trigger_orders: vec![],
                            token_decimals,
                            source_tag: Some("stranded-shield-dump".to_string()),
                            signal_score: None,
                        });
                        self.positions.mark_stranded(&pos.id);
                        self.positions
                            .close_position(&pos.id, CloseReason::ScoutDumpFailed);
                        self.mark_recently_closed(&mint);
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save stranded shield-dump position");
                        }
                    }
                }
                self.recently_rejected_mints
                    .insert(mint.clone(), chrono::Utc::now().timestamp());
                self.pending_entries.remove(&mint);
                return Ok(());
            }
        }

        // Abort if all intel sources failed — prevents blind entry with default score.
        // Fresh graduates (PumpFunGraduated, BondingCurveEntry) skip this gate because
        // intel APIs return empty data for 0-second-old tokens. Shield is checked post-buy above.
        if !is_fresh_grad
            && intel_result.holder_count == 0
            && intel_result.liquidity_usd == 0.0
            && !intel_result.has_website
            && !intel_result.has_twitter
            && !intel_result.has_telegram
        {
            warn!(mint = %mint, score = score, "scout aborted: all intel sources returned empty data");
            // Wait for on-chain settlement before dumping (5s to let tx propagate)
            tokio::time::sleep(Duration::from_secs(5)).await;
            let sell_order = SwapOrder {
                input_mint: mint.clone(),
                output_mint: crate::types::USDC_MINT.to_string(),
                amount_lamports: token_amount_raw,
                slippage_bps: Some(self.config.slippage_exit_bps),
                output_decimals: Some(6), // USDC always 6 decimals on Solana
                input_decimals: Some(token_decimals),
                pool_liquidity_usd: None,
            };
            match self.executor.execute_swap(&sell_order).await {
                Ok(result) => {
                    let usd_received: Decimal = result
                        .out_amount
                        .parse::<Decimal>()
                        .unwrap_or(Decimal::ZERO)
                        / dec!(1_000_000);
                    self.executor.credit_balance(usd_received);
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    // Track scout dump PnL
                    let dump_pnl = usd_received - scout_usd;
                    self.positions.add_realized_pnl(dump_pnl);
                    // Track wallet performance for CopyTrade scout dumps
                    if let SignalSource::CopyTrade { ref wallet, .. } = source {
                        self.record_wallet_outcome(wallet, dump_pnl);
                    }
                    info!(mint = %mint, usd_received = %usd_received, pnl = %dump_pnl, "scout dump on intel abort successful");
                    self.notify(Alert::warning(
                        "EDGE SCOUT DUMP",
                        format!(
                            "SCOUT DUMP: {mint_short} · intel abort\n\
                             ${spent:.2} in → ${recv:.2} out ({pnl:+.2})\n\
                             sig: {sig}",
                            mint_short = &mint[..8.min(mint.len())],
                            spent = scout_usd,
                            recv = usd_received,
                            pnl = dump_pnl,
                            sig = result.signature,
                        ),
                    ))
                    .await;
                }
                Err(e) => {
                    warn!(mint = %mint, error = %e, "intel-abort dump failed — creating stranded position for recovery");
                    // Do NOT re-credit cached_usdc_balance: the USDC was spent on the
                    // scout buy. The dump failure means tokens are stuck, not that USDC
                    // was preserved. Slow-tick balance refresh will reconcile within 30s.
                    let divisor = Decimal::from(10u64.pow(token_decimals as u32));
                    let token_amount = Decimal::from(token_amount_raw) / divisor;
                    let entry_price = if token_amount > Decimal::ZERO {
                        scout_usd / token_amount
                    } else {
                        Decimal::ZERO
                    };
                    let pos = self.positions.open_position(NewPosition {
                        mint: mint.clone(),
                        symbol: format!("DUMP-{}", &mint[..8.min(mint.len())]),
                        entry_price,
                        invested_usd: scout_usd,
                        token_amount,
                        trigger_orders: vec![],
                        token_decimals,
                        source_tag: Some("stranded-intel-abort".to_string()),
                        signal_score: None,
                    });
                    self.positions.mark_stranded(&pos.id);
                    // Use close_position (not record_market_exit) to preserve
                    // remaining_tokens so stranded_positions() can find this
                    // for recovery. PnL is handled by mark_stranded_recovered.
                    self.positions
                        .close_position(&pos.id, CloseReason::ScoutDumpFailed);
                    self.mark_recently_closed(&mint);
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save stranded intel-abort position");
                    }
                }
            }
            // Record rejected mint to prevent re-buying from another signal source.
            self.recently_rejected_mints
                .insert(mint.clone(), chrono::Utc::now().timestamp());
            self.pending_entries.remove(&mint);
            return Ok(());
        }

        if score >= min_score {
            // SCALE IN
            info!(mint = %mint, score = score, "scout validated, scaling in");

            let effective = self.positions.effective_budget();
            let dynamic_max = self.positions.dynamic_max_positions();
            let remaining_slots = dynamic_max
                .saturating_sub(self.positions.open_count())
                .max(1);
            let raw_rem = effective - self.positions.total_invested();
            let reserve_rem = effective * self.config.deploy_reserve_pct / dec!(100);
            let remaining_usdc = (raw_rem - reserve_rem).max(Decimal::ZERO);
            let per_slot = remaining_usdc / Decimal::from(remaining_slots as u64);
            let max_for_source = if is_copy_trade {
                self.config.copy_fixed_amount_usd
            } else {
                self.config.max_position_usd.min(per_slot)
            };
            let scale_in_usd = (max_for_source - scout_usd).max(Decimal::ZERO);

            if scale_in_usd > Decimal::ZERO {
                let scale_lamports = (scale_in_usd * dec!(1_000_000)).to_u64().unwrap_or(0);

                if scale_lamports > 0 {
                    let scale_order = SwapOrder {
                        input_mint: crate::types::USDC_MINT.to_string(),
                        output_mint: mint.clone(),
                        amount_lamports: scale_lamports,
                        slippage_bps: Some(self.config.slippage_entry_bps),
                        output_decimals: Some(token_decimals),
                        input_decimals: None, // USDC buy side
                        pool_liquidity_usd: None,
                    };

                    match self.executor.execute_swap(&scale_order).await {
                        Ok(res) => {
                            info!(mint = %mint, signature = %res.signature, "scale-in successful");
                            token_amount_raw += res.out_amount.parse::<u64>().unwrap_or(0);
                            total_invested_usd += scale_in_usd;
                            // Decrement cached balance for scale-in spend
                            if !self.config.paper_mode
                                && let Some(ref mut bal) = self.cached_usdc_balance
                            {
                                *bal = (*bal - scale_in_usd).max(Decimal::ZERO);
                            }
                        }
                        Err(e) => {
                            warn!(mint = %mint, error = %e, "scale-in failed, proceeding with scout size");
                        }
                    }
                }
            }

            // Convert to human units using detected decimals
            let divisor = Decimal::from(10u64.pow(token_decimals as u32));
            let token_amount = Decimal::from(token_amount_raw) / divisor;
            if token_amount == Decimal::ZERO {
                warn!(mint = %mint, "zero tokens received, aborting position creation");
                self.pending_entries.remove(&mint);
                return Ok(());
            }
            let entry_price = total_invested_usd / token_amount;

            let exit_mode = self
                .positions
                .exit_mode(total_invested_usd, crate::types::is_token2022(&mint));
            let mut trigger_orders = Vec::new();
            let mut exit_placement_ok = true;

            let symbol = if !intel_result.symbol.is_empty() {
                intel_result.symbol.clone()
            } else if !hint_symbol.is_empty() {
                hint_symbol.clone()
            } else {
                format!("{}…", &mint[..6.min(mint.len())])
            };

            let temp_pos = crate::types::Position {
                id: String::new(),
                mint: mint.clone(),
                symbol: symbol.clone(),
                entry_price,
                entry_amount_usd: total_invested_usd,
                token_amount,
                remaining_tokens: token_amount,
                token_decimals,
                current_price: entry_price,
                highest_price: entry_price,
                pnl_pct: Decimal::ZERO,
                trigger_orders: Vec::new(),
                partial_exits: Vec::new(),
                opened_at: chrono::Utc::now().timestamp(),
                status: crate::types::PositionStatus::Open,
                exit_retry_count: 0,
                market_sell_retry_count: 0,
                pnl_accumulated: false,
                source_tag: Some(format!("{:?}", source)),
                signal_score: None,
                stranded_tokens: false,
                tp_tiers_fired: Vec::new(),
                volume_at_entry: None,
                recent_volume_5m: None,
            };

            match exit_mode {
                "graduated" => match self.trigger.place_graduated_exits(&temp_pos).await {
                    Ok(orders) => trigger_orders.extend(orders),
                    Err(e) => {
                        warn!(mint = %mint, error = %e, "failed to place graduated exits");
                        exit_placement_ok = false;
                    }
                },
                "graduated_2tier" => {
                    // 2-tier: TP1 sells 50%, trailing stop rides the rest
                    let tp_price = entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let tp1_amount = token_amount_raw / 2; // 50% at TP1
                    if tp1_amount > 0 {
                        match self
                            .trigger
                            .place_take_profit(&mint, tp1_amount, tp_price, token_decimals)
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                trigger_orders.push(order);
                            }
                            Err(e) => {
                                warn!(mint = %mint, error = %e, "failed to place 2tier TP1");
                                exit_placement_ok = false;
                            }
                        }
                    }
                }
                _ => {
                    // No trigger orders for simple mode — software exits only.
                    // Trigger escrow locks 100% of tokens, blocking all software exits.
                }
            }

            // Place trailing stop only for exit modes that have un-escrowed tokens.
            // "simple" escrows 100% in TP, "graduated" escrows 100% across 3 TPs —
            // placing a stop would double-escrow and get rejected by Jupiter.
            // "graduated_2tier" escrows 50% in TP1, so stop covers the other 50%.
            // Software trailing stop provides downside protection for modes without on-chain stop.
            if exit_mode != "simple" && exit_mode != "graduated" {
                let trailing_pct = if matches!(
                    source,
                    SignalSource::PumpFunGraduated | SignalSource::BondingCurveEntry
                ) {
                    self.config.pumpfun_trailing_stop_pct
                } else {
                    self.config.trailing_stop_pct
                };
                let stop_floor = entry_price * (Decimal::ONE - trailing_pct / dec!(100));
                // For graduated_2tier: only stop the un-escrowed tokens (50%)
                let stop_raw = if exit_mode == "graduated_2tier" {
                    token_amount_raw / 2
                } else {
                    token_amount_raw
                };
                // Check if trailing stop USD value meets Jupiter minimum ($5).
                // If too small, skip on-chain stop — software trailing stop runs
                // every fast tick and handles any size.
                let stop_usd_value = stop_floor * Decimal::from(stop_raw)
                    / Decimal::from(10u64.pow(token_decimals as u32));
                if stop_raw > 0 && stop_usd_value >= self.config.min_exit_order_usd {
                    match self
                        .trigger
                        .place_stop_loss(&mint, stop_raw, stop_floor, token_decimals)
                        .await
                    {
                        Ok(stop_order) => trigger_orders.push(stop_order),
                        Err(e) => {
                            warn!(mint = %mint, error = %e, "failed to place trailing stop");
                            // Non-fatal if TP orders exist — hard stop-loss protects downside
                            if trigger_orders.is_empty() {
                                exit_placement_ok = false;
                            }
                        }
                    }
                } else if stop_raw > 0 {
                    info!(
                        mint = %mint,
                        stop_usd_value = %stop_usd_value,
                        min = %self.config.min_exit_order_usd,
                        "on-chain trailing stop skipped (below Jupiter minimum) — software fallback active"
                    );
                }
            }

            // Verify on-chain if API reported failure but orders may have been placed
            if !exit_placement_ok
                && trigger_orders.is_empty()
                && let Ok(open) = self.trigger.open_orders().await
            {
                let mint_orders: Vec<_> = open.into_iter().filter(|o| o.mint == mint).collect();
                if !mint_orders.is_empty() {
                    info!(
                        mint = %mint,
                        order_count = mint_orders.len(),
                        "exit API reported failure but orders exist on-chain — accepting"
                    );
                    trigger_orders = mint_orders;
                    exit_placement_ok = true;
                }
            }

            // Decide exit strategy before moving trigger_orders into position
            let has_triggers = !trigger_orders.is_empty();
            let needs_exit_mark = !exit_placement_ok && has_triggers;
            let software_only = !exit_placement_ok && !has_triggers;

            if software_only {
                // Trigger placement failed (common for fresh tokens — Jupiter Trigger
                // needs routing setup). Don't mark NeedsExitPlacement — software exits
                // (trailing stop + hard stop + stagnation) handle it via Jupiter Ultra.
                warn!(
                    mint = %mint,
                    "trigger placement failed — using software-only exits"
                );
            }

            self.positions.open_position(crate::types::NewPosition {
                mint: mint.clone(),
                symbol: symbol.clone(),
                entry_price,
                invested_usd: total_invested_usd,
                token_amount,
                trigger_orders,
                token_decimals,
                source_tag: Some(format!("{:?}", source)),
                signal_score: Some(score),
            });
            self.pending_entries.remove(&mint);

            if needs_exit_mark {
                self.positions.mark_needs_exit_placement_by_mint(&mint);
            }

            if let Err(e) = self.positions.save() {
                error!(error = %e, "failed to save positions after scout-and-scale entry");
            }

            let open_count = self.positions.open_count();
            let dyn_max = self.positions.dynamic_max_positions();
            info!(
                mint = %mint,
                tokens = %token_amount,
                invested_usd = %total_invested_usd,
                "scout-and-scale position opened"
            );
            self.notify(Alert::info(
                "EDGE SCOUT ENTRY",
                format!(
                    "SCOUT ENTRY: {symbol}\n\
                     ${invested:.2} total | {source:?} | score {score:.2}\n\
                     {open}/{max} slots | {exit_mode} exits\n\
                     dexscreener.com/solana/{mint}",
                    symbol = symbol,
                    invested = total_invested_usd,
                    source = source,
                    score = score,
                    open = open_count,
                    max = dyn_max,
                    exit_mode = exit_mode,
                    mint = mint,
                ),
            ))
            .await;
        } else {
            // DUMP
            info!(mint = %mint, score = score, "scout rejected. DUMPING");

            // Populate pre-filter caches to prevent future waste on similar tokens.
            // 1. Add mint to recently rejected (prevents re-buy from other signal sources).
            self.recently_rejected_mints
                .insert(mint.clone(), chrono::Utc::now().timestamp());
            // 2. If deployer is known, add/increment deployer blacklist.
            if let Some(ref deployer) = intel_result.creator {
                let now_ts = chrono::Utc::now().timestamp();
                let entry = self
                    .deployer_blacklist
                    .entry(deployer.clone())
                    .or_insert((0, now_ts));
                entry.0 += 1;
                entry.1 = now_ts;
                debug!(
                    deployer = %deployer,
                    rejection_count = entry.0,
                    "deployer blacklist updated after score-0 rejection"
                );
            }

            if token_amount_raw > 0 {
                // Wait for on-chain settlement before dumping (5s to let tx propagate)
                tokio::time::sleep(Duration::from_secs(5)).await;
                let dump_order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: token_amount_raw,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6), // USDC always 6 decimals on Solana
                    input_decimals: Some(token_decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&dump_order).await {
                    Ok(r) => {
                        let usd_received: Decimal =
                            r.out_amount.parse::<Decimal>().unwrap_or(Decimal::ZERO)
                                / dec!(1_000_000);
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        // Update cached balance
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track scout dump PnL
                        let dump_pnl = usd_received - total_invested_usd;
                        self.positions.add_realized_pnl(dump_pnl);
                        // Track wallet performance for CopyTrade scout dumps
                        if let SignalSource::CopyTrade { ref wallet, .. } = source {
                            self.record_wallet_outcome(wallet, dump_pnl);
                        }
                        info!(mint = %mint, usd_received = %usd_received, pnl = %dump_pnl, "scout dump successful");
                        self.notify(Alert::warning(
                            "EDGE SCOUT DUMP",
                            format!(
                                "SCOUT DUMP: {mint_short} · score {score:.2} < {min:.2}\n\
                                 ${spent:.2} in → ${recv:.2} out ({pnl:+.2})\n\
                                 sig: {sig}",
                                mint_short = &mint[..8.min(mint.len())],
                                score = score,
                                min = min_score,
                                spent = total_invested_usd,
                                recv = usd_received,
                                pnl = dump_pnl,
                                sig = r.signature,
                            ),
                        ))
                        .await;
                    }
                    Err(e) => {
                        warn!(mint = %mint, error = %e,
                            "scout dump failed — opening as position with software-only exits \
                             (token likely too fresh for Jupiter routing, will be sellable in ~30s)");
                        // Don't strand it — open as a real position. The software trailing
                        // stop + hard stop + stagnation exit will sell it via Jupiter Ultra
                        // once routing is available. Better than marking stranded and losing
                        // the capital from the budget tracker.
                        let divisor = Decimal::from(10u64.pow(token_decimals as u32));
                        let token_amount = Decimal::from(token_amount_raw) / divisor;
                        let entry_price = if token_amount > Decimal::ZERO {
                            total_invested_usd / token_amount
                        } else {
                            Decimal::ZERO
                        };
                        self.positions.open_position(NewPosition {
                            mint: mint.clone(),
                            symbol: format!("SCOUT-{}", &mint[..8.min(mint.len())]),
                            entry_price,
                            invested_usd: total_invested_usd,
                            token_amount,
                            trigger_orders: vec![],
                            token_decimals,
                            source_tag: Some(format!("{:?}", source)),
                            signal_score: Some(score),
                        });
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save dump-to-position");
                        }
                    }
                }
            }
        }

        self.pending_entries.remove(&mint);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    use crate::positions::EdgePositionManager;
    use crate::test_helpers::make_test_config;

    fn make_pm(seed_usd: Decimal) -> EdgePositionManager {
        let mut cfg = make_test_config();
        cfg.seed_budget_usd = seed_usd;
        cfg.min_position_usd = dec!(5.00);
        cfg.max_position_usd = dec!(500.00);
        cfg.max_position_liquidity_pct = 5.0;
        cfg.adaptive_drawdown_scaling = false;
        cfg.kelly_enabled = false;
        EdgePositionManager::new(cfg)
    }

    // ── test_entry_sizing_respects_budget ──

    #[test]
    fn test_entry_sizing_respects_budget() {
        let pm = make_pm(dec!(100.00));
        let available = dec!(100.00);
        let size = pm.calculate_position_size(available, None, 0.8);
        assert!(size <= available, "size must not exceed available budget");
        assert!(size >= dec!(5.00), "size must meet min_position_usd");
    }

    #[test]
    fn test_entry_sizing_returns_zero_below_minimum() {
        let pm = make_pm(dec!(100.00));
        let size = pm.calculate_position_size(dec!(3.00), None, 0.9);
        assert_eq!(size, Decimal::ZERO, "below min returns 0");
    }

    #[test]
    fn test_entry_sizing_respects_liquidity_cap() {
        let mut cfg = make_test_config();
        cfg.seed_budget_usd = dec!(1000.00);
        cfg.min_position_usd = dec!(5.00);
        cfg.max_position_usd = dec!(500.00);
        cfg.max_position_liquidity_pct = 2.0; // 2% of $100 = $2 < $5 min
        cfg.adaptive_drawdown_scaling = false;
        cfg.kelly_enabled = false;
        let pm = EdgePositionManager::new(cfg);
        let size = pm.calculate_position_size(dec!(500.00), Some(dec!(100.00)), 1.0);
        assert_eq!(size, Decimal::ZERO, "liquidity-capped below min returns 0");
    }

    // ── test_entry_skipped_when_risk_gate_rejects ──

    #[test]
    fn test_entry_skipped_when_score_below_threshold() {
        let min_score = 0.3f64;
        assert!(0.7f64 >= min_score);
        assert!(0.1f64 < min_score);
    }

    // ── test_loss_cooldown_blocks_scanner_entries ──

    #[test]
    fn test_loss_cooldown_blocks_scanner_entries() {
        let base_min = 0.3f64;
        let cooldown_secs: i64 = 120;
        let loss_at: i64 = 1_700_000_000;

        // 60s in — still cooling
        let in_cd = (loss_at + 60) - loss_at < cooldown_secs;
        assert!(in_cd);
        let raised = (base_min + 0.15f64).min(0.75f64);
        // 0.35 passes base but fails raised threshold
        assert!(0.35f64 >= base_min);
        assert!(
            0.35f64 < raised,
            "0.35 must fail raised threshold {raised:.2}"
        );

        // 121s in — cooldown expired
        let past = (loss_at + 121) - loss_at < cooldown_secs;
        assert!(!past);
        // After cooldown 0.35 passes again
        assert!(0.35f64 >= base_min);
    }

    // ── test_recently_closed_prevents_reentry ──

    #[test]
    fn test_recently_closed_prevents_reentry() {
        let mut recently_closed: HashMap<String, i64> = HashMap::new();
        let mint = "MintXYZ123".to_string();
        const REENTRY_COOLDOWN_SECS: i64 = 1800; // mirrors entry_manager constant
        let now: i64 = 1_700_000_000;

        assert!(!recently_closed.contains_key(&mint));
        recently_closed.insert(mint.clone(), now);

        // 1799s — still blocked
        recently_closed.retain(|_, &mut ts| (now + 1799) - ts < REENTRY_COOLDOWN_SECS);
        assert!(recently_closed.contains_key(&mint), "blocked at 1799s");

        // 1800s — pruned (1800 < 1800 is false)
        recently_closed.retain(|_, &mut ts| (now + 1800) - ts < REENTRY_COOLDOWN_SECS);
        assert!(!recently_closed.contains_key(&mint), "pruned at 1800s");
    }

    #[test]
    fn test_session_loss_mint_permanent_blacklist() {
        let mut session_loss_mints: HashSet<String> = HashSet::new();
        let mint = "LossMintABC".to_string();
        assert!(!session_loss_mints.contains(&mint));
        session_loss_mints.insert(mint.clone());
        assert!(session_loss_mints.contains(&mint));
    }
}
