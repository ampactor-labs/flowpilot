//! Position tracking with trigger order lifecycle management.
//!
//! Manages edge trading positions with graduated exit tiers, partial exit
//! tracking, and JSON persistence for crash recovery.

use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use tracing::{debug, info, warn};

use crate::config::EdgeConfig;
use crate::types::{
    CloseReason, ExitTier, NewPosition, PartialExit, Position, PositionStatus, TriggerOrder,
    TriggerOrderStatus,
};

/// JSON file structure with positions + cumulative P&L for crash recovery.
#[derive(Debug, Serialize, Deserialize)]
struct PositionFileData {
    /// Cumulative realized P&L from all closed positions (survives pruning).
    #[serde(default)]
    cumulative_realized_pnl: Decimal,
    /// Active + recently closed positions.
    positions: Vec<Position>,
    /// Recently closed mints with timestamps — survives restart for re-entry cooldown.
    #[serde(default)]
    recently_closed: HashMap<String, i64>,
}

/// Manages the lifecycle of edge trading positions.
pub struct EdgePositionManager {
    positions: Vec<Position>,
    config: EdgeConfig,
    /// Accumulated realized P&L from all closed positions (including pruned).
    cumulative_realized_pnl: Decimal,
    /// Recently closed mints — externally managed, persisted through save/load.
    recently_closed: HashMap<String, i64>,
    /// Live wallet budget: wallet_usdc + total_invested. Updated every slow tick.
    /// None = not yet queried (paper mode or first tick).
    wallet_budget: Option<Decimal>,
    /// Auto-scaled target position size (from `EdgeConfig::auto_scale_positions`).
    effective_target_usd: Decimal,
    /// Auto-scaled max positions (from `EdgeConfig::auto_scale_positions`).
    effective_max_positions: usize,
    /// Session high-water mark for realized P&L (for drawdown scaling).
    session_pnl_high: Decimal,
}

impl EdgePositionManager {
    /// Create a new position manager.
    pub fn new(config: EdgeConfig) -> Self {
        let (target, slots) = config.auto_scale_positions(config.seed_budget_usd);
        Self {
            positions: Vec::new(),
            effective_target_usd: target,
            effective_max_positions: slots,
            config,
            cumulative_realized_pnl: Decimal::ZERO,
            recently_closed: HashMap::new(),
            wallet_budget: None,
            session_pnl_high: Decimal::ZERO,
        }
    }

    /// Update hot-reloadable config fields from the strategy's reloaded config.
    /// Only updates fields that the position manager actually uses at runtime.
    pub fn update_config(&mut self, new_config: &EdgeConfig) {
        self.config.max_position_age_hours = new_config.max_position_age_hours;
        self.config.take_profit_tier1_pct = new_config.take_profit_tier1_pct;
        self.config.take_profit_tier2_pct = new_config.take_profit_tier2_pct;
        self.config.take_profit_tier3_pct = new_config.take_profit_tier3_pct;
        self.config.trailing_stop_pct = new_config.trailing_stop_pct;
        self.config.pumpfun_trailing_stop_pct = new_config.pumpfun_trailing_stop_pct;
        self.config.hard_stop_loss_pct = new_config.hard_stop_loss_pct;
        self.config.stagnation_exit_after_mins = new_config.stagnation_exit_after_mins;
        self.config.stagnation_exit_threshold_pct = new_config.stagnation_exit_threshold_pct;
        self.config.min_exit_order_usd = new_config.min_exit_order_usd;
        self.config.adaptive_drawdown_scaling = new_config.adaptive_drawdown_scaling;
        self.config.kelly_enabled = new_config.kelly_enabled;
        self.config.kelly_min_trades = new_config.kelly_min_trades;
    }

    /// Reconcile budget from actual wallet balance. Sets wallet_budget as ground truth.
    /// Also caps seed_budget_usd for backward compatibility and re-runs auto-scaling.
    pub fn reconcile_seed_budget(&mut self, actual_usdc: Decimal) {
        let invested = self.total_invested();
        let wallet_budget = actual_usdc + invested;
        self.wallet_budget = Some(wallet_budget);

        // Also cap config seed if it's above reality (backward compat)
        if self.config.seed_budget_usd > wallet_budget {
            let old = self.config.seed_budget_usd;
            self.config.seed_budget_usd = wallet_budget;
            warn!(
                old_budget = %old,
                new_budget = %wallet_budget,
                wallet_usdc = %actual_usdc,
                invested = %invested,
                "budget reconciled: wallet has less USDC than configured seed"
            );
        }

        // Re-run auto-scaling with actual wallet budget
        let (effective_target, effective_slots) = self.config.auto_scale_positions(wallet_budget);
        self.effective_target_usd = effective_target;
        self.effective_max_positions = effective_slots;
        info!(
            budget = %wallet_budget,
            target_position = %effective_target,
            max_slots = effective_slots,
            "auto-scaled position sizing"
        );
    }

    /// Reconcile tracked positions against actual on-chain token balances.
    /// `balances` maps mint -> on-chain raw token balance.
    /// Closes phantom positions (tracked but zero on-chain) and credits budget.
    pub fn reconcile_token_balances(&mut self, balances: &HashMap<String, u64>) {
        let mut reconciled = Vec::new();
        let mut mismatches: Vec<(String, Decimal)> = Vec::new();
        for pos in &self.positions {
            if matches!(pos.status, PositionStatus::Closed(_)) {
                continue;
            }
            if pos.remaining_tokens <= Decimal::ZERO {
                continue;
            }
            if let Some(&onchain_balance) = balances.get(&pos.mint) {
                if onchain_balance == 0 {
                    // Don't phantom-close positions < 2 min old — ATA may not have
                    // propagated to RPC yet, especially for fresh pump.fun tokens.
                    let age_secs = chrono::Utc::now().timestamp() - pos.opened_at;
                    if age_secs < 120 {
                        debug!(
                            symbol = %pos.symbol,
                            age_secs,
                            "skipping phantom close — position too young, ATA may be propagating"
                        );
                        continue;
                    }
                    warn!(
                        symbol = %pos.symbol,
                        mint = %pos.mint,
                        tracked_tokens = %pos.remaining_tokens,
                        "RECONCILED_PHANTOM: tracked tokens but 0 on-chain"
                    );
                    reconciled.push((pos.id.clone(), pos.entry_amount_usd));
                } else {
                    let onchain_decimal = Decimal::from(onchain_balance)
                        / Decimal::from(10u64.pow(pos.token_decimals as u32));
                    let ratio = if pos.remaining_tokens > Decimal::ZERO {
                        onchain_decimal / pos.remaining_tokens
                    } else {
                        Decimal::ONE
                    };
                    if ratio < dec!(0.5) {
                        warn!(
                            symbol = %pos.symbol,
                            mint = %pos.mint,
                            tracked = %pos.remaining_tokens,
                            onchain = %onchain_decimal,
                            "BALANCE_MISMATCH: adjusting tracked to on-chain balance"
                        );
                        // Adjust tracked tokens to match on-chain reality.
                        // Without this, sell orders try to sell more tokens than
                        // we hold, causing "Insufficient funds" failures.
                        mismatches.push((pos.id.clone(), onchain_decimal));
                    }
                }
            }
        }
        for (id, _entry_usd) in reconciled {
            // Phantom = tokens were sold on-chain but we missed the exit event.
            // Record as market exit with $0 proceeds (conservative: logs as 100% loss).
            // The actual USDC is already in the wallet — cached_usdc_balance will
            // pick it up at next slow-tick query.
            self.record_market_exit(
                &id,
                Decimal::ZERO,
                "reconcile-phantom".to_string(),
                CloseReason::ManualClose,
            );
        }
        // Adjust remaining_tokens for mismatched positions so sell orders
        // use the actual on-chain balance rather than the stale tracked amount.
        for (id, onchain_tokens) in mismatches {
            if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
                pos.remaining_tokens = onchain_tokens;
            }
        }
    }

    /// Get a reference to recently_closed for external use.
    pub fn recently_closed(&self) -> &HashMap<String, i64> {
        &self.recently_closed
    }

    /// Set the recently_closed map (called from strategy to sync state).
    pub fn set_recently_closed(&mut self, map: HashMap<String, i64>) {
        self.recently_closed = map;
    }

    /// Open a new position with trigger order references.
    pub fn open_position(&mut self, entry: NewPosition) -> Position {
        let position = Position {
            id: uuid::Uuid::new_v4().to_string(),
            mint: entry.mint,
            symbol: entry.symbol,
            entry_price: entry.entry_price,
            entry_amount_usd: entry.invested_usd,
            token_amount: entry.token_amount,
            remaining_tokens: entry.token_amount,
            token_decimals: entry.token_decimals,
            current_price: entry.entry_price,
            highest_price: entry.entry_price,
            pnl_pct: dec!(0),
            trigger_orders: entry.trigger_orders,
            partial_exits: Vec::new(),
            opened_at: chrono::Utc::now().timestamp(),
            status: PositionStatus::Open,
            exit_retry_count: 0,
            market_sell_retry_count: 0,
            pnl_accumulated: false,
            source_tag: entry.source_tag,
            signal_score: entry.signal_score,
            stranded_tokens: false,
        };
        self.positions.push(position.clone());
        position
    }

    /// Update the current price for a position.
    pub fn update_price(&mut self, mint: &str, current_price: Decimal) {
        for pos in &mut self.positions {
            let is_open = matches!(
                pos.status,
                PositionStatus::Open
                    | PositionStatus::PartiallyExited
                    | PositionStatus::NeedsExitPlacement
            );
            if pos.mint != mint || !is_open {
                continue;
            }
            pos.current_price = current_price;
            if current_price > pos.highest_price {
                pos.highest_price = current_price;
            }
            if pos.entry_price > Decimal::ZERO {
                pos.pnl_pct = (current_price - pos.entry_price) / pos.entry_price * dec!(100);
            }
        }
    }

    /// Compute the dynamic trailing stop percentage for a position.
    ///
    /// For pump.fun tokens: time-decay trail (wider early, tightens with age).
    /// For standard tokens: PnL-tiered trail.
    /// Velocity override: if price dropped >8% from highest in profit, tighten aggressively.
    ///
    /// # Parameters
    ///
    /// - `wave_ceiling`: optional upper bound on the trail percentage computed by the
    ///   wave analysis signal channel. When `Some(c)`, the returned trail is
    ///   `min(time_decay_or_tier_trail, c)` — wave can only tighten, never loosen.
    ///   Pass `None` to skip wave adjustment (default for all non-fast-tick callers).
    fn compute_dynamic_trail(
        &self,
        pnl_pct: Decimal,
        current_price: Decimal,
        highest_price: Decimal,
        is_pumpfun: bool,
        opened_at: i64,
        wave_ceiling: Option<Decimal>,
    ) -> Decimal {
        /// Helper to apply the wave ceiling one-way ratchet.
        #[inline]
        fn apply_ceiling(trail: Decimal, wave_ceiling: Option<Decimal>) -> Decimal {
            match wave_ceiling {
                Some(ceiling) => trail.min(ceiling),
                None => trail,
            }
        }

        // Velocity override: sharp reversal from peak.
        // Only tighten to 3% when already in solid profit (>50% PnL).
        // For early-profit positions (0-50%), use a wider 8% trail to avoid
        // getting shaken out by normal pump volatility.
        // Threshold at 8% — pump tokens have 5-10% intra-minute swings normally.
        if highest_price > Decimal::ZERO {
            let drop_pct = (highest_price - current_price) / highest_price * dec!(100);
            if drop_pct > dec!(8) {
                if pnl_pct > dec!(50) {
                    return apply_ceiling(dec!(3), wave_ceiling);
                } else if pnl_pct > Decimal::ZERO {
                    return apply_ceiling(dec!(8), wave_ceiling);
                }
                // Negative PnL: don't override — let the normal tiers handle it
            }
        }

        // Pump.fun tokens: time-decay trailing stop.
        // Wider early (post-graduation volatility), tightens as momentum settles.
        if is_pumpfun {
            let age_secs = chrono::Utc::now().timestamp() - opened_at;
            let age_mins = age_secs / 60;
            let pumpfun_trail = if age_mins < 2 {
                dec!(25) // 0-2 min: absorb post-graduation volatility
            } else if age_mins < 5 {
                dec!(18) // 2-5 min: volatility settling
            } else if age_mins < 10 {
                dec!(12) // 5-10 min: momentum established or dying
            } else {
                dec!(8) // 10+ min: protect gains aggressively
            };
            return apply_ceiling(pumpfun_trail, wave_ceiling);
        }

        let trail = if pnl_pct > dec!(100) {
            dec!(3)
        } else if pnl_pct > dec!(50) {
            dec!(4)
        } else if pnl_pct > dec!(20) {
            dec!(5)
        } else if pnl_pct > Decimal::ZERO {
            dec!(12)
        } else {
            dec!(15)
        };
        // Wave ceiling is a one-way ratchet: can only tighten the trail, never loosen.
        match wave_ceiling {
            Some(ceiling) => trail.min(ceiling),
            None => trail,
        }
    }

    /// Check if a position should update its trailing stop (new high made).
    /// Returns Some(new_floor_price) if the trailing stop should be raised.
    ///
    /// Uses a dynamic trailing percentage that tightens as profit grows:
    /// - <0% PnL: 15% (underwater — near hard stop territory)
    /// - 0-20% PnL: 12% (give early positions room to breathe)
    /// - 20-50% PnL: 5% (lock in early gains)
    /// - 50-100% PnL: 4% (protect strong moves)
    /// - >100% PnL: 3% (tight lock on moonshots)
    /// - Velocity override: if price dropped >5% from highest, tighten to 3%
    pub fn should_update_trailing_stop(&self, id: &str) -> Option<(Decimal, String)> {
        let pos = self.positions.iter().find(|p| p.id == id)?;
        if !self.is_open(&pos.status) {
            return None;
        }

        // Find the current trailing stop order
        let stop_order = pos.trigger_orders.iter().find(|o| {
            o.tier == Some(ExitTier::TrailingStop) && o.status == TriggerOrderStatus::Open
        })?;

        let current_floor = stop_order.target_price;

        let is_pumpfun = pos
            .source_tag
            .as_deref()
            .is_some_and(|s| s == "PumpFunGraduated" || s == "BondingCurveEntry");
        let dynamic_trail = self.compute_dynamic_trail(
            pos.pnl_pct,
            pos.current_price,
            pos.highest_price,
            is_pumpfun,
            pos.opened_at,
            None, // wave ceiling not applied to on-chain trailing stop updates
        );

        let mut new_floor = pos.highest_price * (Decimal::ONE - dynamic_trail / dec!(100));

        // Profit lock: once a position hits +20%, never let it become a loser.
        // Hard floor at entry price (breakeven) after crossing the threshold.
        if pos.pnl_pct > dec!(20) && pos.entry_price > Decimal::ZERO {
            new_floor = new_floor.max(pos.entry_price);
        }

        // Only update if new floor is higher than current floor
        if new_floor > current_floor {
            Some((new_floor, stop_order.order_id.clone()))
        } else {
            None
        }
    }

    /// Check if a position's software trailing stop should fire.
    ///
    /// Returns `true` when `current_price < highest_price * (1 - trail_pct)` AND
    /// there is no working on-chain TrailingStop trigger order (the on-chain order
    /// is the preferred mechanism; this is the fallback).
    ///
    /// Uses the same dynamic tier logic as `should_update_trailing_stop`.
    pub fn software_trailing_stop_check(&self, id: &str) -> bool {
        let Some(pos) = self.positions.iter().find(|p| p.id == id) else {
            return false;
        };
        if !self.is_open(&pos.status) {
            return false;
        }

        // Skip if an on-chain trailing stop order exists and is open
        let has_onchain_stop = pos.trigger_orders.iter().any(|o| {
            o.tier == Some(ExitTier::TrailingStop) && o.status == TriggerOrderStatus::Open
        });
        if has_onchain_stop {
            return false;
        }

        // Need a valid highest_price to trail from
        if pos.highest_price <= Decimal::ZERO || pos.current_price <= Decimal::ZERO {
            return false;
        }

        // Minimum age guard: don't fire on the first tick after entry.
        // Brief slippage/sandwich events can cause a single-tick price dip
        // that would trigger an immediate stop (18% round-trip fee loss).
        let age_secs = chrono::Utc::now().timestamp() - pos.opened_at;
        if age_secs < 60 {
            return false;
        }

        let is_pumpfun = pos
            .source_tag
            .as_deref()
            .is_some_and(|s| s == "PumpFunGraduated" || s == "BondingCurveEntry");

        let dynamic_trail = self.compute_dynamic_trail(
            pos.pnl_pct,
            pos.current_price,
            pos.highest_price,
            is_pumpfun,
            pos.opened_at,
            None, // wave ceiling applied externally in strategy.rs fast_tick
        );

        let mut floor = pos.highest_price * (Decimal::ONE - dynamic_trail / dec!(100));

        // Profit lock: once +20%, hard floor at entry price (breakeven).
        if pos.pnl_pct > dec!(20) && pos.entry_price > Decimal::ZERO {
            floor = floor.max(pos.entry_price);
        }

        pos.current_price < floor
    }

    /// Check if a position's software trailing stop should fire, incorporating a
    /// wave analysis ceiling on the trail percentage.
    ///
    /// Identical to `software_trailing_stop_check` except the trail is additionally
    /// capped by `wave_ceiling` before the floor is computed. Use this when the
    /// wave analyzer has produced a tightened ceiling for this position's mint.
    ///
    /// - `wave_ceiling = Some(Decimal::ZERO)` → immediate exit (whale dump).
    /// - `wave_ceiling = Some(d)` where d > 0 → trail min'd with d.
    /// - `wave_ceiling = None` → identical to `software_trailing_stop_check`.
    pub fn software_trailing_stop_check_with_ceiling(
        &self,
        id: &str,
        wave_ceiling: Option<Decimal>,
    ) -> bool {
        let Some(pos) = self.positions.iter().find(|p| p.id == id) else {
            return false;
        };
        if !self.is_open(&pos.status) {
            return false;
        }

        // Skip if an on-chain trailing stop order exists and is open
        let has_onchain_stop = pos.trigger_orders.iter().any(|o| {
            o.tier == Some(ExitTier::TrailingStop) && o.status == TriggerOrderStatus::Open
        });
        if has_onchain_stop {
            return false;
        }

        // Need a valid highest_price to trail from
        if pos.highest_price <= Decimal::ZERO || pos.current_price <= Decimal::ZERO {
            return false;
        }

        // Immediate exit when wave ceiling is zero (whale dump detected)
        if wave_ceiling == Some(Decimal::ZERO) {
            return true;
        }

        // Minimum age guard: don't fire on the first tick after entry.
        let age_secs = chrono::Utc::now().timestamp() - pos.opened_at;
        if age_secs < 60 {
            return false;
        }

        let is_pumpfun = pos
            .source_tag
            .as_deref()
            .is_some_and(|s| s == "PumpFunGraduated" || s == "BondingCurveEntry");

        let dynamic_trail = self.compute_dynamic_trail(
            pos.pnl_pct,
            pos.current_price,
            pos.highest_price,
            is_pumpfun,
            pos.opened_at,
            wave_ceiling,
        );

        let mut floor = pos.highest_price * (Decimal::ONE - dynamic_trail / dec!(100));

        // Profit lock: once +20%, hard floor at entry price (breakeven).
        if pos.pnl_pct > dec!(20) && pos.entry_price > Decimal::ZERO {
            floor = floor.max(pos.entry_price);
        }

        pos.current_price < floor
    }

    /// Check if a position has exceeded the max age limit.
    pub fn check_age_expired(&self, id: &str) -> bool {
        let Some(pos) = self.positions.iter().find(|p| p.id == id) else {
            return false;
        };
        if !self.is_open(&pos.status) {
            return false;
        }
        let now = chrono::Utc::now().timestamp();
        let max_age_secs = (self.config.max_position_age_hours * 3600) as i64;
        now - pos.opened_at > max_age_secs
    }

    /// Record a trigger order fill (partial exit).
    pub fn record_trigger_fill(
        &mut self,
        position_id: &str,
        order_id: &str,
        usd_received: Decimal,
        signature: String,
    ) {
        let Some(pos) = self.positions.iter_mut().find(|p| p.id == position_id) else {
            return;
        };

        // Update the trigger order status
        let mut tier = None;
        let mut amount_sold = Decimal::ZERO;
        if let Some(order) = pos
            .trigger_orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
        {
            order.status = TriggerOrderStatus::Filled;
            tier = order.tier.clone();
            let divisor = Decimal::from(10u64.pow(pos.token_decimals as u32));
            amount_sold = Decimal::from(order.amount) / divisor;
        }

        // Record partial exit — default to TrailingStop if tier unknown
        // (orders from on-chain verification via open_orders() have tier: None)
        let tier = tier.unwrap_or(ExitTier::TrailingStop);
        {
            // Guard: skip zero-amount fills (orders from on-chain verification with amount=0)
            if amount_sold <= Decimal::ZERO {
                warn!(
                    position = %pos.id,
                    symbol = %pos.symbol,
                    order = %order_id,
                    "trigger fill skipped — zero amount (on-chain verification order with no amount data)"
                );
                return;
            }

            // Guard: skip if position already fully exited
            if pos.remaining_tokens <= Decimal::ZERO {
                warn!(
                    position = %pos.id,
                    symbol = %pos.symbol,
                    order = %order_id,
                    "trigger fill skipped — no remaining tokens (position already closed)"
                );
                return;
            }

            // Clamp to remaining (handles rounding edge cases)
            if amount_sold > pos.remaining_tokens {
                amount_sold = pos.remaining_tokens;
            }

            pos.remaining_tokens -= amount_sold;
            pos.partial_exits.push(PartialExit {
                tier: tier.clone(),
                amount_sold,
                usd_received,
                signature,
                timestamp: chrono::Utc::now().timestamp(),
            });

            info!(
                position = %pos.id,
                symbol = %pos.symbol,
                exit_tier = ?tier,
                tokens_sold = %amount_sold,
                usd = %usd_received,
                remaining = %pos.remaining_tokens,
                "partial exit recorded"
            );

            // Check if all tokens are sold
            if pos.remaining_tokens <= Decimal::ZERO {
                pos.status = PositionStatus::Closed(CloseReason::TakeProfit);
                // Cancel any remaining open trigger orders (e.g. trailing stop after TP fills all)
                for o in &mut pos.trigger_orders {
                    if o.status == TriggerOrderStatus::Open {
                        o.status = TriggerOrderStatus::Cancelled;
                    }
                }
                // Accumulate PnL into cumulative total so it survives pruning
                let exit_proceeds: Decimal = pos.partial_exits.iter().map(|e| e.usd_received).sum();
                let pnl = exit_proceeds - pos.entry_amount_usd;
                self.cumulative_realized_pnl += pnl;
                if self.cumulative_realized_pnl > self.session_pnl_high {
                    self.session_pnl_high = self.cumulative_realized_pnl;
                }
                pos.pnl_accumulated = true;
            } else {
                pos.status = PositionStatus::PartiallyExited;
            }
        }
    }

    /// Update a trailing stop order reference in a position.
    pub fn update_trailing_stop_order(
        &mut self,
        position_id: &str,
        old_order_id: &str,
        new_order: TriggerOrder,
    ) {
        let Some(pos) = self.positions.iter_mut().find(|p| p.id == position_id) else {
            return;
        };

        // Mark old order as cancelled
        if let Some(old) = pos
            .trigger_orders
            .iter_mut()
            .find(|o| o.order_id == old_order_id)
        {
            old.status = TriggerOrderStatus::Cancelled;
        }

        // Add new order
        pos.trigger_orders.push(new_order);

        debug!(
            position = %pos.id,
            "updated trailing stop order"
        );
    }

    /// Record a market sell exit (hard stop, stagnation, age expire, software trail, force-close).
    /// Records a PartialExit so realized_pnl() is accurate, then closes the position.
    pub fn record_market_exit(
        &mut self,
        id: &str,
        usd_received: Decimal,
        signature: String,
        reason: CloseReason,
    ) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            let amount_sold = pos.remaining_tokens;
            if amount_sold > Decimal::ZERO {
                pos.partial_exits.push(PartialExit {
                    tier: ExitTier::MarketSell,
                    amount_sold,
                    usd_received,
                    signature,
                    timestamp: chrono::Utc::now().timestamp(),
                });
                pos.remaining_tokens = Decimal::ZERO;
            }
            // Accumulate PnL into cumulative total (guard against double-count)
            if !pos.pnl_accumulated {
                let exit_proceeds: Decimal = pos.partial_exits.iter().map(|e| e.usd_received).sum();
                let pnl = exit_proceeds - pos.entry_amount_usd;
                self.cumulative_realized_pnl += pnl;
                if self.cumulative_realized_pnl > self.session_pnl_high {
                    self.session_pnl_high = self.cumulative_realized_pnl;
                }
                pos.pnl_accumulated = true;
            }
            pos.status = PositionStatus::Closed(reason);
        }
    }

    /// Mark a specific trigger order as cancelled in local state.
    /// Used when an on-chain cancel succeeds but replacement placement fails,
    /// so the software trailing stop fallback can activate.
    pub fn mark_trigger_order_cancelled(&mut self, position_id: &str, order_id: &str) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == position_id)
            && let Some(order) = pos
                .trigger_orders
                .iter_mut()
                .find(|o| o.order_id == order_id)
        {
            order.status = TriggerOrderStatus::Cancelled;
        }
    }

    /// Close a position with the given reason.
    pub fn close_position(&mut self, id: &str, reason: CloseReason) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.status = PositionStatus::Closed(reason);
        }
    }

    /// Mark a position as having stranded tokens (sell failed after all retries).
    pub fn mark_stranded(&mut self, id: &str) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.stranded_tokens = true;
        }
    }

    /// Return positions that are closed but still have stranded tokens on-chain.
    pub fn stranded_positions(&self) -> Vec<&Position> {
        self.positions
            .iter()
            .filter(|p| {
                matches!(p.status, PositionStatus::Closed(_))
                    && p.stranded_tokens
                    && p.remaining_tokens > Decimal::ZERO
            })
            .collect()
    }

    /// Mark stranded tokens as recovered (sold or confirmed gone on-chain).
    /// Records the recovery proceeds so PnL isn't permanently counted as 100% loss.
    pub fn mark_stranded_recovered(&mut self, id: &str, usd_received: Decimal, signature: String) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            let recovered_tokens = pos.remaining_tokens;
            pos.stranded_tokens = false;
            pos.remaining_tokens = Decimal::ZERO;
            pos.partial_exits.push(crate::types::PartialExit {
                tier: crate::types::ExitTier::MarketSell,
                amount_sold: recovered_tokens,
                usd_received,
                signature,
                timestamp: chrono::Utc::now().timestamp(),
            });
            // Record PnL for this recovery:
            // - If pnl_accumulated (rare: only if record_market_exit was called with $0 before
            //   stranding), credit back the recovery amount.
            // - If NOT accumulated (normal stranded path: mark_stranded + close_position),
            //   calculate full PnL from all exit proceeds.
            if pos.pnl_accumulated {
                self.cumulative_realized_pnl += usd_received;
            } else {
                let exit_proceeds: Decimal = pos.partial_exits.iter().map(|e| e.usd_received).sum();
                let pnl = exit_proceeds - pos.entry_amount_usd;
                self.cumulative_realized_pnl += pnl;
                pos.pnl_accumulated = true;
            }
            if self.cumulative_realized_pnl > self.session_pnl_high {
                self.session_pnl_high = self.cumulative_realized_pnl;
            }
        }
    }

    /// Check if a position is closed (by ID).
    pub fn is_position_closed(&self, id: &str) -> bool {
        self.positions
            .iter()
            .find(|p| p.id == id)
            .map(|p| matches!(p.status, PositionStatus::Closed(_)))
            .unwrap_or(false)
    }

    /// Get the mint address for a position by ID.
    pub fn get_mint(&self, id: &str) -> Option<String> {
        self.positions
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.mint.clone())
    }

    /// Get a reference to a position by ID.
    pub fn get_position(&self, id: &str) -> Option<&Position> {
        self.positions.iter().find(|p| p.id == id)
    }

    /// Get a mutable reference to a position by ID.
    pub fn get_position_mut(&mut self, id: &str) -> Option<&mut Position> {
        self.positions.iter_mut().find(|p| p.id == id)
    }

    /// Mark the most recent Open position for a mint as NeedsExitPlacement.
    pub fn mark_needs_exit_placement_by_mint(&mut self, mint: &str) {
        if let Some(pos) = self
            .positions
            .iter_mut()
            .rev()
            .find(|p| p.mint == mint && p.status == PositionStatus::Open)
        {
            pos.status = PositionStatus::NeedsExitPlacement;
        }
    }

    /// Increment the exit retry counter for a position and return the new count.
    pub fn increment_exit_retry(&mut self, id: &str) -> u32 {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.exit_retry_count += 1;
            pos.exit_retry_count
        } else {
            0
        }
    }

    /// Increment market sell retry count (separate from exit placement retries).
    /// Used by hard stop, stagnation exit, and software trailing stop.
    pub fn increment_market_sell_retry(&mut self, id: &str) -> u32 {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.market_sell_retry_count += 1;
            pos.market_sell_retry_count
        } else {
            0
        }
    }

    /// Get clones of positions that need exit placement retries.
    pub fn positions_needing_exits(&self) -> Vec<Position> {
        self.positions
            .iter()
            .filter(|p| p.status == PositionStatus::NeedsExitPlacement)
            .cloned()
            .collect()
    }

    /// Attach trigger orders to a position by ID.
    pub fn attach_trigger_orders(&mut self, id: &str, orders: Vec<TriggerOrder>) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.trigger_orders = orders;
        }
    }

    /// Set position status by ID.
    pub fn set_status(&mut self, id: &str, status: PositionStatus) {
        if let Some(pos) = self.positions.iter_mut().find(|p| p.id == id) {
            pos.status = status;
        }
    }

    /// Get all open positions (Open or PartiallyExited).
    pub fn open_positions(&self) -> Vec<&Position> {
        self.positions
            .iter()
            .filter(|p| self.is_open(&p.status))
            .collect()
    }

    /// All positions (open + closed), for wallet performance scanning.
    pub fn all_positions(&self) -> &[Position] {
        &self.positions
    }

    /// Count of open positions.
    pub fn open_count(&self) -> usize {
        self.open_positions().len()
    }

    /// Check if we already hold a position in this mint.
    pub fn has_position(&self, mint: &str) -> bool {
        self.positions
            .iter()
            .any(|p| p.mint == mint && self.is_open(&p.status))
    }

    /// Check if a specific position (by ID) is still open.
    pub fn is_position_open(&self, id: &str) -> bool {
        self.positions
            .iter()
            .any(|p| p.id == id && self.is_open(&p.status))
    }

    /// Get all open trigger order IDs for a position.
    pub fn open_trigger_order_ids(&self, position_id: &str) -> Vec<String> {
        self.positions
            .iter()
            .find(|p| p.id == position_id)
            .map(|p| {
                p.trigger_orders
                    .iter()
                    .filter(|o| o.status == TriggerOrderStatus::Open)
                    .map(|o| o.order_id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Total USD currently invested in open positions.
    ///
    /// Subtracts partial exit proceeds so that money recovered from TP fills is
    /// immediately available for new entries, not locked until full close.
    pub fn total_invested(&self) -> Decimal {
        self.open_positions()
            .iter()
            .map(|p| {
                let exits: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
                (p.entry_amount_usd - exits).max(Decimal::ZERO)
            })
            .sum()
    }

    /// Add a realized PnL amount directly (e.g., scout dump profit/loss).
    /// Used when a position is never formally opened but capital was deployed and recovered.
    pub fn add_realized_pnl(&mut self, amount: Decimal) {
        self.cumulative_realized_pnl += amount;
        if self.cumulative_realized_pnl > self.session_pnl_high {
            self.session_pnl_high = self.cumulative_realized_pnl;
        }
    }

    /// Realized P&L from all closed positions (partial exits minus entry costs).
    pub fn realized_pnl(&self) -> Decimal {
        let exit_proceeds: Decimal = self
            .positions
            .iter()
            .filter(|p| matches!(p.status, PositionStatus::Closed(_)) && !p.pnl_accumulated)
            .flat_map(|p| &p.partial_exits)
            .map(|e| e.usd_received)
            .sum();

        let entry_costs: Decimal = self
            .positions
            .iter()
            .filter(|p| matches!(p.status, PositionStatus::Closed(_)) && !p.pnl_accumulated)
            .map(|p| p.entry_amount_usd)
            .sum();

        self.cumulative_realized_pnl + exit_proceeds - entry_costs
    }

    /// Effective budget: wallet-derived in live mode, config-derived in paper.
    ///
    /// Live mode (wallet_budget is Some): wallet_budget already reflects all wins/losses
    /// through the actual USDC balance, so we use it directly. Adding realized_pnl would
    /// double-count.
    ///
    /// Paper mode (wallet_budget is None): use seed + compounding via realized_pnl.
    pub fn effective_budget(&self) -> Decimal {
        let ceiling =
            self.config.max_position_usd * Decimal::from(self.config.max_positions_cap as u64);

        if let Some(wb) = self.wallet_budget {
            // Live mode: wallet IS ground truth. No compounding math needed.
            wb.min(ceiling)
        } else {
            // Paper mode: seed + realized PnL compounding
            if self.config.compound_profits {
                let pnl = self.realized_pnl();
                let raw = (self.config.seed_budget_usd + pnl).max(Decimal::ZERO);
                raw.min(ceiling)
            } else {
                self.config.seed_budget_usd
            }
        }
    }

    /// Dynamic max positions: deployable budget / target per position.
    ///
    /// When `target_position_usd > 0` in config (explicit dynamic sizing), uses config
    /// target with budget-based slot calculation. When zero, uses auto-scaled effective
    /// values from `auto_scale_positions()`. Falls back to legacy `max_positions`.
    pub fn dynamic_max_positions(&self) -> usize {
        if self.config.target_position_usd > Decimal::ZERO {
            // Explicit target in config — use budget-based calculation with config value
            let budget = self.effective_budget();
            let reserve = budget * self.config.deploy_reserve_pct / dec!(100);
            let deployable = (budget - reserve).max(Decimal::ZERO);

            let raw = rust_decimal::prelude::ToPrimitive::to_f64(
                &(deployable / self.config.target_position_usd),
            )
            .unwrap_or(0.0) as usize;
            raw.clamp(self.config.min_positions, self.config.max_positions_cap)
        } else if self.effective_target_usd > Decimal::ZERO {
            // No explicit target — auto-scale provides sizing, capped at legacy max
            self.effective_max_positions.min(self.config.max_positions)
        } else {
            self.config.max_positions
        }
    }

    /// Target position USD — config value when explicitly set, otherwise auto-scaled.
    fn target_position_usd_scaled(&self) -> Decimal {
        if self.config.target_position_usd > Decimal::ZERO {
            self.config.target_position_usd
        } else if self.effective_target_usd > Decimal::ZERO {
            self.effective_target_usd.min(self.config.max_position_usd)
        } else {
            self.config.target_position_usd
        }
    }

    /// Dynamic copy trade amount: max of config floor or 75% of scaled target position.
    pub fn dynamic_copy_amount(&self) -> Decimal {
        let proportional = self.target_position_usd_scaled() * dec!(0.75);
        self.config.copy_fixed_amount_usd.max(proportional)
    }

    /// Validate that budget configuration is viable. Returns warnings (empty = OK).
    pub fn validate_budget_config(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let effective = self.effective_budget();
        let reserve = effective * self.config.deploy_reserve_pct / dec!(100);
        let deployable = effective - reserve;
        let max_pos = self.dynamic_max_positions();

        if deployable < self.config.min_position_usd {
            warnings.push(format!(
                "CRITICAL: deployable ${:.2} < min_position ${:.2} — no entries possible",
                deployable, self.config.min_position_usd
            ));
        }

        if max_pos > 0 {
            let per_slot = deployable / Decimal::from(max_pos as u64);
            let fee_pct = if per_slot > Decimal::ZERO {
                self.config.est_round_trip_fee_usd / per_slot
            } else {
                Decimal::ONE
            };
            if fee_pct > dec!(0.30) {
                warnings.push(format!(
                    "WARNING: fees are {:.0}% of position size (${:.2}/slot)",
                    fee_pct * dec!(100),
                    per_slot
                ));
            }
        }

        warnings
    }

    /// Progressive position size reduction during session drawdowns.
    /// Returns multiplier: 1.0 (0-5%), 0.8 (5-10%), 0.6 (10-15%), 0.4 (15-20%), 0.0 (>20%).
    pub fn drawdown_scale_factor(&self) -> Decimal {
        if !self.config.adaptive_drawdown_scaling {
            return Decimal::ONE;
        }
        let budget = self.effective_budget();
        if budget <= Decimal::ZERO {
            return Decimal::ONE;
        }
        let drawdown = self.session_pnl_high - self.cumulative_realized_pnl;
        if drawdown <= Decimal::ZERO {
            return Decimal::ONE;
        }
        let drawdown_pct = drawdown / budget * dec!(100);
        let scale = if drawdown_pct <= dec!(5) {
            Decimal::ONE
        } else if drawdown_pct <= dec!(10) {
            dec!(0.8)
        } else if drawdown_pct <= dec!(15) {
            dec!(0.6)
        } else if drawdown_pct <= dec!(20) {
            dec!(0.4)
        } else {
            Decimal::ZERO
        };
        debug!(
            drawdown_pct = %drawdown_pct,
            scale = %scale,
            session_high = %self.session_pnl_high,
            current_pnl = %self.cumulative_realized_pnl,
            "drawdown scaling"
        );
        scale
    }

    /// Half-Kelly criterion from rolling closed trade history.
    /// Returns multiplier clamped to [0.5, 2.0]. Returns 1.0 if insufficient data.
    pub fn kelly_multiplier(&self) -> Decimal {
        if !self.config.kelly_enabled {
            return Decimal::ONE;
        }
        let closed: Vec<&Position> = self
            .positions
            .iter()
            .filter(|p| matches!(p.status, PositionStatus::Closed(_)))
            .collect();
        if (closed.len() as u32) < self.config.kelly_min_trades {
            return Decimal::ONE;
        }
        let mut wins = 0u32;
        let mut total_win_pct = Decimal::ZERO;
        let mut total_loss_pct = Decimal::ZERO;
        let mut loss_count = 0u32;
        for p in &closed {
            if p.entry_amount_usd <= Decimal::ZERO {
                continue;
            }
            let exit_proceeds: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
            let pnl_pct = (exit_proceeds - p.entry_amount_usd) / p.entry_amount_usd * dec!(100);
            if pnl_pct > Decimal::ZERO {
                wins += 1;
                total_win_pct += pnl_pct;
            } else {
                loss_count += 1;
                total_loss_pct += pnl_pct.abs();
            }
        }
        let total = wins + loss_count;
        if total == 0 || loss_count == 0 || wins == 0 {
            return Decimal::ONE;
        }
        let win_rate = Decimal::from(wins) / Decimal::from(total);
        let avg_win = total_win_pct / Decimal::from(wins);
        let avg_loss = total_loss_pct / Decimal::from(loss_count);
        if avg_loss == Decimal::ZERO {
            return Decimal::ONE;
        }
        let win_loss_ratio = avg_win / avg_loss;
        // Kelly = (W * R - L) / R where W=win_rate, R=win/loss ratio, L=loss_rate
        let kelly = (win_rate * win_loss_ratio - (Decimal::ONE - win_rate)) / win_loss_ratio;
        let half_kelly = kelly / dec!(2);
        let clamped = half_kelly.max(dec!(0.5)).min(dec!(2.0));
        debug!(
            kelly_factor = %clamped,
            win_rate = %win_rate,
            avg_win_pct = %avg_win,
            avg_loss_pct = %avg_loss,
            trades = total,
            "kelly sizing"
        );
        clamped
    }

    /// Calculate position size for a new entry with conviction weighting, bounds, and liquidity cap.
    /// Returns 0 if size would be below minimum (skip this entry).
    pub fn calculate_position_size(
        &self,
        available_usdc: Decimal,
        pool_liquidity_usd: Option<Decimal>,
        signal_score: f64,
    ) -> Decimal {
        let max_positions = self.dynamic_max_positions();
        let remaining_slots = max_positions.saturating_sub(self.open_count());
        if remaining_slots == 0 || available_usdc <= Decimal::ZERO {
            return Decimal::ZERO;
        }

        let base_size = available_usdc / Decimal::from(remaining_slots as u64);

        // Conviction multiplier: 0.75x at score=0.3, 1.0x at score=0.65, 1.25x at score=1.0+
        // Narrowed from [0.5, 1.5] to [0.75, 1.25] to reduce outsized bets on extreme scores.
        let conviction = (0.75 + (signal_score - 0.3) / 1.4).clamp(0.75, 1.25);
        let mut size = base_size * Decimal::try_from(conviction).unwrap_or(Decimal::ONE);
        size = size.max(self.config.min_position_usd); // prevent sub-$5 Jupiter rejections

        // Adaptive drawdown scaling
        let drawdown_scale = self.drawdown_scale_factor();
        if drawdown_scale == Decimal::ZERO {
            return Decimal::ZERO;
        }
        size *= drawdown_scale;

        // Kelly criterion sizing
        let kelly = self.kelly_multiplier();
        size *= kelly;

        // Slot preservation: if we have more slots to fill, don't spend so much that we
        // starve the remaining slots below the minimum position size.
        if remaining_slots > 1 {
            let next_slots = Decimal::from((remaining_slots - 1) as u64);
            let next_min_total = next_slots * self.config.min_position_usd;
            let max_allowable = (available_usdc - next_min_total).max(Decimal::ZERO);
            if size > max_allowable {
                size = max_allowable;
            }
        }

        // Cap at max_position_usd
        if size > self.config.max_position_usd {
            size = self.config.max_position_usd;
        }

        // Cap at max_position_liquidity_pct of pool
        if let Some(liquidity) = pool_liquidity_usd {
            let liquidity_cap = liquidity
                * Decimal::try_from(self.config.max_position_liquidity_pct).unwrap_or(dec!(2.0))
                / dec!(100);
            if size > liquidity_cap {
                size = liquidity_cap;
            }
        }

        // Below minimum → skip
        if size < self.config.min_position_usd {
            return Decimal::ZERO;
        }

        size
    }

    /// Determine exit mode for a given position size.
    ///
    /// Returns:
    /// - `"graduated"` (3 tiers: TP1=33%, TP2=50%, TP3=100%) for large positions
    /// - `"graduated_2tier"` (TP1=50%, trailing stop rides rest) for medium positions
    /// - `"simple"` (1 TP + stop) for tiny positions below Jupiter minimum
    ///
    /// Thresholds account for TP price appreciation: the smallest sell fraction
    /// at TP1 (+50%) must still exceed `min_exit_order_usd`.
    pub fn exit_mode(&self, position_size: Decimal, token2022: bool) -> &'static str {
        // Token2022 tokens (pump.fun): software-only exits. Trigger orders escrow tokens
        // out of the wallet, making software trailing stop/hard stop unable to sell.
        if token2022 {
            return "simple";
        }

        // TP1 trigger price multiplier (default +50% = 1.5x)
        let tp1_mult = Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100);
        // 3-tier: smallest sell is 33% at TP1 price
        let min_for_3tier = self.config.min_exit_order_usd / (dec!(0.33) * tp1_mult);
        // 2-tier: smallest sell is 50% at TP1 price
        let min_for_2tier = self.config.min_exit_order_usd / (dec!(0.50) * tp1_mult);

        if position_size >= min_for_3tier {
            "graduated"
        } else if position_size >= min_for_2tier {
            "graduated_2tier"
        } else {
            "simple"
        }
    }

    /// Estimate portfolio value based on current prices.
    pub fn estimate_portfolio_value(&self) -> Decimal {
        self.open_positions()
            .iter()
            .map(|p| p.remaining_tokens * p.current_price)
            .sum()
    }

    /// Persist positions to JSON file with 30-day pruning.
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = Path::new(&self.config.data_dir);
        std::fs::create_dir_all(dir)?;
        let path = dir.join("edge_positions.json");

        // Prune: keep open positions + closed within last 30 days
        let cutoff = Utc::now() - Duration::days(30);
        let cutoff_ts = cutoff.timestamp();

        // Accumulate P&L from positions about to be pruned
        let mut pnl_from_pruned = self.cumulative_realized_pnl;
        let to_persist: Vec<&Position> = self
            .positions
            .iter()
            .filter(|p| {
                if self.is_open(&p.status) {
                    return true; // always keep open
                }
                // Never prune stranded positions — tokens still on-chain
                if p.stranded_tokens {
                    return true;
                }
                // Closed: keep if within 30 days, otherwise accumulate P&L
                if p.opened_at > cutoff_ts {
                    true
                } else {
                    // About to be pruned — accumulate its P&L only if not already done
                    if !p.pnl_accumulated {
                        let exit_value: Decimal =
                            p.partial_exits.iter().map(|e| e.usd_received).sum();
                        pnl_from_pruned += exit_value - p.entry_amount_usd;
                    }
                    false
                }
            })
            .collect();

        // Filter recently_closed to entries within last 30 minutes
        let now = chrono::Utc::now().timestamp();
        let recent: HashMap<String, i64> = self
            .recently_closed
            .iter()
            .filter(|(_, ts)| now - **ts < 1800)
            .map(|(k, v)| (k.clone(), *v))
            .collect();

        let file_data = PositionFileData {
            cumulative_realized_pnl: pnl_from_pruned,
            positions: to_persist.into_iter().cloned().collect(),
            recently_closed: recent,
        };
        let json = serde_json::to_string_pretty(&file_data)?;
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, &json)?;
        std::fs::rename(&tmp_path, &path)?;
        debug!(
            path = %path.display(),
            count = file_data.positions.len(),
            cumulative_pnl = %pnl_from_pruned,
            "positions saved"
        );
        Ok(())
    }

    /// Load positions from JSON file. Supports both new format (PositionFileData)
    /// and legacy format (bare `Vec<Position>`).
    pub fn load(&mut self) -> anyhow::Result<()> {
        let path = Path::new(&self.config.data_dir).join("edge_positions.json");
        let tmp_path = path.with_extension("json.tmp");

        // Crash recovery: if a .tmp file exists, the previous save was interrupted.
        // Only trust .tmp if it's valid JSON (crash during write = partial file).
        if tmp_path.exists() {
            let tmp_data = std::fs::read_to_string(&tmp_path).unwrap_or_default();
            let tmp_valid = serde_json::from_str::<PositionFileData>(&tmp_data).is_ok()
                || serde_json::from_str::<Vec<Position>>(&tmp_data).is_ok();

            if tmp_valid {
                std::fs::rename(&tmp_path, &path)?;
                tracing::warn!("recovered state from interrupted save (.tmp file)");
            } else {
                tracing::warn!("corrupt .tmp state file found, discarding");
                let _ = std::fs::remove_file(&tmp_path);
            }
        }

        if path.exists() {
            let data = std::fs::read_to_string(&path)?;
            // Try new format first, fall back to legacy bare array
            if let Ok(file_data) = serde_json::from_str::<PositionFileData>(&data) {
                self.positions = file_data.positions;
                self.cumulative_realized_pnl = file_data.cumulative_realized_pnl;
                self.recently_closed = file_data.recently_closed;
                // Prune entries older than 30 minutes on load
                let now = chrono::Utc::now().timestamp();
                self.recently_closed.retain(|_, ts| now - *ts < 1800);
            } else {
                self.positions = serde_json::from_str(&data)?;
                self.cumulative_realized_pnl = Decimal::ZERO;
            }
            info!(
                count = self.positions.len(),
                cumulative_pnl = %self.cumulative_realized_pnl,
                path = %path.display(),
                "positions loaded"
            );
        } else {
            info!(path = %path.display(), "no positions file, starting fresh");
        }
        Ok(())
    }

    /// Summary: (total_pnl, open_count, closed_count, win_rate).
    pub fn summary(&self) -> (Decimal, usize, usize, f64) {
        let open_count = self.open_count();

        let closed: Vec<&Position> = self
            .positions
            .iter()
            .filter(|p| matches!(p.status, PositionStatus::Closed(_)))
            .collect();
        let closed_count = closed.len();

        // Total realized P&L: only count partial exits for CLOSED positions
        // (open positions with partial exits haven't fully resolved yet)
        let total_pnl: Decimal = self.cumulative_realized_pnl
            + self
                .positions
                .iter()
                .filter(|p| matches!(p.status, PositionStatus::Closed(_)) && !p.pnl_accumulated)
                .map(|p| {
                    let exit_value: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
                    exit_value - p.entry_amount_usd
                })
                .sum::<Decimal>();

        let win_rate = if closed_count > 0 {
            let winners = closed
                .iter()
                .filter(|p| {
                    let exit_value: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
                    exit_value > p.entry_amount_usd
                })
                .count();
            winners as f64 / closed_count as f64
        } else {
            0.0
        };

        (total_pnl, open_count, closed_count, win_rate)
    }

    fn is_open(&self, status: &PositionStatus) -> bool {
        matches!(
            status,
            PositionStatus::Open
                | PositionStatus::PartiallyExited
                | PositionStatus::NeedsExitPlacement
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EdgeConfig;
    use rust_decimal_macros::dec;
    use tempfile::TempDir;

    fn make_config(max_positions: usize, tmp_dir: &TempDir) -> EdgeConfig {
        EdgeConfig {
            enabled: true,
            scan_interval_secs: 300,
            fast_tick_secs: 15,
            telegram_summary_interval_ticks: 20,
            max_positions,
            seed_budget_usd: dec!(100.00),
            compound_profits: true,
            min_position_usd: dec!(5.00),
            max_position_usd: dec!(500.00),
            wallet_discovery_enabled: false,
            wallet_discovery_top_n: 10,
            wallet_discovery_refresh_hours: 4,
            max_position_liquidity_pct: 2.0,
            target_position_usd: Decimal::ZERO,
            min_positions: 2,
            max_positions_cap: 20,
            min_exit_order_usd: dec!(5.00),
            min_signal_score: 0.3,
            scanner_min_signal_score: 0.70,
            min_liquidity_usd: 10_000.0,
            min_volume_24h: 5_000.0,
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15.0),
            pumpfun_trailing_stop_pct: dec!(20.0),
            take_profit_tier1_pct: dec!(30.0),
            take_profit_tier2_pct: dec!(80.0),
            take_profit_tier3_pct: dec!(200.0),
            pump_take_profit_tier1_pct: dec!(50),
            pump_take_profit_tier2_pct: dec!(150),
            pump_take_profit_tier3_pct: dec!(400),
            tp_fee_buffer_pct: dec!(3),
            max_position_age_hours: 48,
            hard_stop_loss_pct: dec!(20.0),
            daily_summary_hour_utc: 0,
            circuit_breaker_pct: dec!(20.0),
            slippage_entry_bps: 100,
            slippage_exit_bps: 200,
            slippage_emergency_bps: 500,
            trigger_slippage_bps: 200,
            trigger_order_expiry_hours: 24,
            shield_block_severity: "warn".to_string(),
            copy_trade_enabled: false,
            copy_wallets: vec![],
            copy_fixed_amount_usd: dec!(10.0),
            min_token_age_hours: 1.0,
            min_sol_reserve: dec!(0.01),
            gas_topup_enabled: false,
            est_sol_per_trade: dec!(0.005),
            gas_topup_runway_trades: 5,
            paper_mode: true,
            jupiter_api_key: None,
            helius_api_key: None,
            data_dir: tmp_dir.path().to_str().unwrap().to_string(),
            jito_enabled: true,
            jito_tip_lamports: 100_000,
            jito_max_retries: 3,
            scout_buy_usd: dec!(2.0),
            dev_intel_enabled: true,
            holder_intel_enabled: true,
            max_creator_deploys_24h: 5,
            max_top1_holder_pct: 30.0,
            stagnation_exit_after_mins: 120,
            stagnation_exit_threshold_pct: dec!(5.0),
            deploy_reserve_pct: dec!(10),
            max_entries_per_scan: 2,
            loss_cooldown_secs: 120,
            est_round_trip_fee_usd: dec!(1.50),
            smart_money_confirmation_multiplier: 1.5,
            smart_money_cache_ttl_secs: 600,
            wallet_discovery_timeframe: 7,
            wallet_min_win_rate: 0.50,
            solana_tracker_api_key: None,
            moralis_api_key: None,
            curve_trading_enabled: false,
            curve_scout_buy_sol: dec!(0.005),
            curve_scale_in_sol: dec!(0.03),
            curve_min_velocity_sol_5m: 0.5,
            curve_min_unique_buyers: 3,
            curve_max_tracked_tokens: 50,
            curve_tracking_window_secs: 300,
            curve_min_bonding_pct: 30.0,
            curve_max_bonding_pct: 70.0,
            dump_detect_enabled: true,
            dump_sell_threshold_pct: 5.0,
            dump_pattern_window_secs: 60,
            max_bundler_pct: 30.0,
            copy_trade_poll_interval_secs: 60,
            copy_trade_max_wallets_per_cycle: 5,
            adaptive_drawdown_scaling: true,
            kelly_enabled: false,
            kelly_min_trades: 10,
            adaptive_wallets: false,
            adaptive_wallet_min_entries: 3,
            adaptive_source_weights: false,
            adaptive_source_min_trades: 20,
            scout_pre_screen: true,
            wave_analysis_enabled: false,
            wave_observation_secs: 5,
            wave_min_kol_pct: 15.0,
            wave_max_sniper_pct: 60.0,
            scanner_micro_mode: false,
            scanner_max_mcap_usd: 500_000.0,
            scanner_max_age_hours: 2.0,
            tier1_reserved_slots: 3,
            quick_profit_pct: dec!(15.0),
            quick_profit_min_age_secs: 120,
            scout_stagnation_secs: 180,
            helius_ws_enabled: false,
        }
    }

    fn new_pos(
        mint: &str,
        symbol: &str,
        entry_price: Decimal,
        invested_usd: Decimal,
        token_amount: Decimal,
        trigger_orders: Vec<TriggerOrder>,
        token_decimals: u8,
    ) -> NewPosition {
        NewPosition {
            mint: mint.to_string(),
            symbol: symbol.to_string(),
            entry_price,
            invested_usd,
            token_amount,
            trigger_orders,
            token_decimals,
            source_tag: None,
            signal_score: None,
        }
    }

    fn make_trigger_order(
        order_id: &str,
        tier: ExitTier,
        amount: u64,
        target_price: Decimal,
    ) -> TriggerOrder {
        TriggerOrder {
            order_id: order_id.to_string(),
            mint: "MINT-A".to_string(),
            side: crate::types::OrderSide::Sell,
            amount,
            target_price,
            status: TriggerOrderStatus::Open,
            tier: Some(tier),
            created_at: 0,
        }
    }

    #[test]
    fn open_position_with_triggers() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        let orders = vec![
            make_trigger_order("ORD-1", ExitTier::TakeProfit1, 330_000_000_000, dec!(1.50)),
            make_trigger_order(
                "ORD-2",
                ExitTier::TrailingStop,
                1_000_000_000_000,
                dec!(0.85),
            ),
        ];
        let pos = mgr.open_position(new_pos(
            "MINT-A",
            "TKN",
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            orders.clone(),
            9,
        ));

        assert_eq!(pos.trigger_orders.len(), 2);
        assert_eq!(pos.remaining_tokens, dec!(1000));
        assert_eq!(pos.status, PositionStatus::Open);
        assert_eq!(mgr.open_count(), 1);
    }

    #[test]
    fn update_price_open_and_partially_exited() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Open position
        let pos = mgr.open_position(new_pos(
            "MINT-B",
            "TKN",
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![],
            9,
        ));
        let id = pos.id.clone();

        // Update price while Open
        mgr.update_price("MINT-B", dec!(1.50));
        let updated = mgr.open_positions();
        assert_eq!(updated[0].current_price, dec!(1.50));
        assert_eq!(updated[0].highest_price, dec!(1.50));

        // Transition to PartiallyExited by recording a fill
        drop(updated);
        // Add a trigger order first so record_trigger_fill can find it
        {
            let pos_mut = mgr.positions.iter_mut().find(|p| p.id == id).unwrap();
            pos_mut.trigger_orders.push(make_trigger_order(
                "ORD-X",
                ExitTier::TakeProfit1,
                333_000_000_000,
                dec!(1.50),
            ));
        }
        mgr.record_trigger_fill(&id, "ORD-X", dec!(499.50), "SIG".to_string());

        // Update price while PartiallyExited
        mgr.update_price("MINT-B", dec!(2.00));
        let open = mgr.open_positions();
        assert_eq!(open[0].current_price, dec!(2.00));
        assert_eq!(open[0].highest_price, dec!(2.00));
    }

    #[test]
    fn record_trigger_fill_reduces_remaining() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // 333 tokens × 10^9 = 333_000_000_000 raw lamports
        let pos = mgr.open_position(new_pos(
            "MINT-C",
            "TKN",
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "ORD-1",
                ExitTier::TakeProfit1,
                333_000_000_000,
                dec!(1.50),
            )],
            9,
        ));
        let id = pos.id.clone();

        mgr.record_trigger_fill(&id, "ORD-1", dec!(499.50), "SIG-A".to_string());

        let pos_ref = mgr.open_positions();
        let p = pos_ref.iter().find(|p| p.id == id).unwrap();
        // 1000 - 333 = 667
        assert_eq!(p.remaining_tokens, dec!(1000) - dec!(333));
        assert_eq!(p.partial_exits.len(), 1);
        assert_eq!(p.status, PositionStatus::PartiallyExited);
    }

    #[test]
    fn record_trigger_fill_all_closes_position() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Position with token_amount = 1000, single order selling all 1000
        // 1000 tokens × 10^9 = 1_000_000_000_000 raw lamports
        let pos = mgr.open_position(new_pos(
            "MINT-D",
            "TKN",
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "ORD-FINAL",
                ExitTier::TakeProfit3,
                1_000_000_000_000,
                dec!(3.00),
            )],
            9,
        ));
        let id = pos.id.clone();

        mgr.record_trigger_fill(&id, "ORD-FINAL", dec!(3000.00), "SIG-FINAL".to_string());

        // Should be closed now
        assert_eq!(mgr.open_count(), 0);
        let all = &mgr.positions;
        let p = all.iter().find(|p| p.id == id).unwrap();
        assert_eq!(p.status, PositionStatus::Closed(CloseReason::TakeProfit));
    }

    #[test]
    fn should_update_trailing_stop_new_high() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Config trailing_stop_pct = 15%, but dynamic trailing tightens at high PnL.
        // Entry = 1.00, price = 2.00 → PnL = exactly +100%
        // +100% is NOT > 100 → falls in the 50-100% bracket → dynamic trail = 4%
        // new_floor = 2.00 * (1 - 4/100) = 2.00 * 0.96 = 1.92
        // Current stop at 1.50 is below 1.92 → should update
        let pos = mgr.open_position(new_pos(
            "MINT-E",
            "TKN",
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "STOP-1",
                ExitTier::TrailingStop,
                1_000_000_000_000,
                dec!(1.50),
            )],
            9,
        ));
        let id = pos.id.clone();

        // Simulate new high
        mgr.update_price("MINT-E", dec!(2.00));

        let result = mgr.should_update_trailing_stop(&id);
        assert!(
            result.is_some(),
            "should want to update trailing stop after new high"
        );
        let (new_floor, old_id) = result.unwrap();
        assert_eq!(old_id, "STOP-1");
        // Dynamic trail at exactly +100% PnL = 4% bracket, floor = 2.00 * 0.96 = 1.92
        assert_eq!(
            new_floor,
            dec!(2.00) * (Decimal::ONE - dec!(4.0) / dec!(100))
        );
    }

    #[test]
    fn should_update_trailing_stop_no_new_high() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Place stop at 0.85 (= 1.00 * 0.85), which is already the floor for entry=1.00
        let pos = mgr.open_position(new_pos(
            "MINT-F",
            "TKN",
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "STOP-2",
                ExitTier::TrailingStop,
                1_000_000_000_000,
                dec!(0.85),
            )],
            9,
        ));
        let id = pos.id.clone();

        // Price went DOWN slightly (4% drop) — no new high, floor stays same.
        // Drop must be <=8% to avoid velocity override (which tightens trail to 3%).
        mgr.update_price("MINT-F", dec!(0.96));

        let result = mgr.should_update_trailing_stop(&id);
        // highest_price is still 1.00 (entry), pnl_pct ~ -4% → trail = 15%
        // new_floor = 1.00 * 0.85 = 0.85 = current floor → no update needed
        assert!(
            result.is_none(),
            "should NOT update when no new high was made"
        );
    }

    #[test]
    fn calculate_position_size_divides_evenly() {
        let tmp = TempDir::new().unwrap();
        let mgr = EdgePositionManager::new(make_config(4, &tmp));

        // No open positions: 4 slots, $100 available -> $25 base, score 0.65 -> conviction 1.0x
        let size = mgr.calculate_position_size(dec!(100.00), None, 0.65);
        assert_eq!(size, dec!(25.00));
    }

    #[test]
    fn calculate_position_size_zero_when_full() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(2, &tmp));

        // Fill both slots
        mgr.open_position(new_pos(
            "MINT-G1",
            "T1",
            dec!(1.0),
            dec!(50.0),
            dec!(50),
            vec![],
            9,
        ));
        mgr.open_position(new_pos(
            "MINT-G2",
            "T2",
            dec!(1.0),
            dec!(50.0),
            dec!(50),
            vec![],
            9,
        ));

        assert_eq!(mgr.open_count(), 2);
        let size = mgr.calculate_position_size(dec!(100.00), None, 0.6);
        assert_eq!(size, Decimal::ZERO);
    }

    #[test]
    fn estimate_portfolio_value() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Position 1: 500 tokens @ $2.00 = $1000
        mgr.open_position(new_pos(
            "MINT-H1",
            "T1",
            dec!(2.00),
            dec!(1000.0),
            dec!(500),
            vec![],
            9,
        ));
        // Position 2: 200 tokens @ $5.00 = $1000
        mgr.open_position(new_pos(
            "MINT-H2",
            "T2",
            dec!(5.00),
            dec!(1000.0),
            dec!(200),
            vec![],
            9,
        ));

        let value = mgr.estimate_portfolio_value();
        // current_price defaults to entry_price
        // 500*2.00 + 200*5.00 = 1000 + 1000 = 2000
        assert_eq!(value, dec!(2000.0));
    }

    #[test]
    fn save_load_round_trip() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Open a position with nested structure
        let orders = vec![
            make_trigger_order("ORD-TP1", ExitTier::TakeProfit1, 333, dec!(1.50)),
            make_trigger_order("ORD-STOP", ExitTier::TrailingStop, 1000, dec!(0.85)),
        ];
        let pos = mgr.open_position(new_pos(
            "MINT-I",
            "TKN-I",
            dec!(1.00),
            dec!(100.00),
            dec!(1000),
            orders,
            9,
        ));
        let pos_id = pos.id.clone();

        // Add a partial exit
        {
            let p = mgr.positions.iter_mut().find(|p| p.id == pos_id).unwrap();
            p.partial_exits.push(PartialExit {
                tier: ExitTier::TakeProfit1,
                amount_sold: dec!(333),
                usd_received: dec!(499.50),
                signature: "SIG-RT".to_string(),
                timestamp: 1_700_001_000,
            });
            p.status = PositionStatus::PartiallyExited;
        }

        // Save to disk
        mgr.save().expect("save should succeed");

        // Load into a new manager
        let mut mgr2 = EdgePositionManager::new(make_config(4, &tmp));
        mgr2.load().expect("load should succeed");

        assert_eq!(mgr2.positions.len(), 1);
        let loaded = &mgr2.positions[0];
        assert_eq!(loaded.id, pos_id);
        assert_eq!(loaded.mint, "MINT-I");
        assert_eq!(loaded.entry_price, dec!(1.00));
        assert_eq!(loaded.trigger_orders.len(), 2);
        assert_eq!(loaded.partial_exits.len(), 1);
        assert_eq!(loaded.partial_exits[0].usd_received, dec!(499.50));
        assert_eq!(loaded.status, PositionStatus::PartiallyExited);
    }

    // ── New: Dynamic sizing, compounding, bounds, pruning tests ──

    #[test]
    fn position_size_capped_by_max() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.max_position_usd = dec!(50.00);
        let mgr = EdgePositionManager::new(config);

        // 4 slots, $1000 available → $250 each, but capped at $50
        let size = mgr.calculate_position_size(dec!(1000.00), None, 0.6);
        assert_eq!(size, dec!(50.00));
    }

    #[test]
    fn position_size_capped_by_liquidity() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.max_position_liquidity_pct = 2.0;
        let mgr = EdgePositionManager::new(config);

        // 4 slots, $100 available → $25 each
        // But pool liquidity is $500, 2% = $10 → capped at $10
        let size = mgr.calculate_position_size(dec!(100.00), Some(dec!(500.00)), 0.6);
        assert_eq!(size, dec!(10.00));
    }

    #[test]
    fn position_size_below_min_returns_zero() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.min_position_usd = dec!(5.00);
        let mgr = EdgePositionManager::new(config);

        // 4 slots, $10 available → $2.50 each, below $5 min → zero
        let size = mgr.calculate_position_size(dec!(10.00), None, 0.6);
        assert_eq!(size, Decimal::ZERO);
    }

    #[test]
    fn compounding_gains_increase_budget() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.seed_budget_usd = dec!(100.00);
        config.compound_profits = true;
        let mut mgr = EdgePositionManager::new(config);

        // Open and close a profitable position
        // 50 tokens × 10^9 = 50_000_000_000 raw lamports
        let pos = mgr.open_position(new_pos(
            "PROFIT",
            "P",
            dec!(1.0),
            dec!(50.0),
            dec!(50),
            vec![make_trigger_order(
                "ORD-P",
                ExitTier::TakeProfit1,
                50_000_000_000,
                dec!(2.0),
            )],
            9,
        ));
        // Record sell at $100 (100% gain on $50 entry)
        mgr.record_trigger_fill(&pos.id, "ORD-P", dec!(100.0), "SIG".to_string());

        assert_eq!(mgr.realized_pnl(), dec!(50.0)); // $100 - $50 = $50 profit
        assert_eq!(mgr.effective_budget(), dec!(150.0)); // $100 base + $50 profit
    }

    #[test]
    fn compounding_losses_absorbed_asymmetrically() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.seed_budget_usd = dec!(20.00);
        let mut mgr = EdgePositionManager::new(config);

        // Open and close a losing position
        // 20 tokens × 10^9 = 20_000_000_000 raw lamports
        let pos = mgr.open_position(new_pos(
            "LOSS",
            "L",
            dec!(1.0),
            dec!(20.0),
            dec!(20),
            vec![make_trigger_order(
                "ORD-L",
                ExitTier::TrailingStop,
                20_000_000_000,
                dec!(0.1),
            )],
            9,
        ));
        // Sell at $2 (90% loss on $20 entry → pnl = -$18)
        mgr.record_trigger_fill(&pos.id, "ORD-L", dec!(2.0), "SIG".to_string());

        assert_eq!(mgr.realized_pnl(), dec!(-18.0)); // $2 - $20 = -$18
        // Budget floors at zero: $20 + (-$18) = $2
        assert_eq!(mgr.effective_budget(), dec!(2.00));
    }

    #[test]
    fn compounding_disabled_uses_base_budget() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.seed_budget_usd = dec!(100.00);
        config.compound_profits = false;
        let mut mgr = EdgePositionManager::new(config);

        // Same profitable position
        // 50 tokens × 10^9 = 50_000_000_000 raw lamports
        let pos = mgr.open_position(new_pos(
            "PROFIT2",
            "P2",
            dec!(1.0),
            dec!(50.0),
            dec!(50),
            vec![make_trigger_order(
                "ORD-P2",
                ExitTier::TakeProfit1,
                50_000_000_000,
                dec!(2.0),
            )],
            9,
        ));
        mgr.record_trigger_fill(&pos.id, "ORD-P2", dec!(100.0), "SIG".to_string());

        assert_eq!(mgr.realized_pnl(), dec!(50.0));
        assert_eq!(mgr.effective_budget(), dec!(100.0)); // Unchanged
    }

    #[test]
    fn dynamic_positions_scales_with_budget() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.target_position_usd = dec!(5.00);
        config.min_positions = 2;
        config.max_positions_cap = 20;
        config.seed_budget_usd = dec!(100.00);
        let mgr = EdgePositionManager::new(config);

        // $100 - 10% reserve = $90 deployable, $90 / $5 = 18 → clamped at cap (20) → 18
        assert_eq!(mgr.dynamic_max_positions(), 18);
    }

    #[test]
    fn dynamic_positions_clamped_at_min() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.target_position_usd = dec!(100.00);
        config.min_positions = 2;
        config.max_positions_cap = 20;
        config.seed_budget_usd = dec!(20.00);
        let mgr = EdgePositionManager::new(config);

        // $20 / $100 = 0 → clamped to min_positions (2)
        assert_eq!(mgr.dynamic_max_positions(), 2);
    }

    #[test]
    fn dynamic_positions_disabled_when_target_zero() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.target_position_usd = Decimal::ZERO;
        config.max_positions = 7;
        let mgr = EdgePositionManager::new(config);

        // target=0 → use legacy max_positions
        assert_eq!(mgr.dynamic_max_positions(), 7);
    }

    #[test]
    fn save_load_preserves_cumulative_pnl() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));
        mgr.cumulative_realized_pnl = dec!(42.50);

        mgr.save().expect("save should succeed");

        let mut mgr2 = EdgePositionManager::new(make_config(4, &tmp));
        mgr2.load().expect("load should succeed");
        assert_eq!(mgr2.cumulative_realized_pnl, dec!(42.50));
    }

    // ── Adaptive exit mode tests ──

    #[test]
    fn exit_mode_graduated_above_threshold() {
        // min_exit_order_usd=$5, TP1=30% → tp1_mult=1.3
        // min_for_3tier = $5 / (0.33 * 1.3) = ~$11.66
        let tmp = TempDir::new().unwrap();
        let mgr = EdgePositionManager::new(make_config(4, &tmp));
        assert_eq!(mgr.exit_mode(dec!(20.00), false), "graduated");
        assert_eq!(mgr.exit_mode(dec!(12.00), false), "graduated");
    }

    #[test]
    fn exit_mode_2tier_between_thresholds() {
        let tmp = TempDir::new().unwrap();
        let mgr = EdgePositionManager::new(make_config(4, &tmp));
        // min_for_2tier = $5 / (0.50 * 1.3) = ~$7.69
        // $7.69 <= position < $11.66 → graduated_2tier
        assert_eq!(mgr.exit_mode(dec!(8.00), false), "graduated_2tier");
        assert_eq!(mgr.exit_mode(dec!(10.00), false), "graduated_2tier");
        assert_eq!(mgr.exit_mode(dec!(11.00), false), "graduated_2tier");
    }

    #[test]
    fn exit_mode_simple_for_small_positions() {
        let tmp = TempDir::new().unwrap();
        let mgr = EdgePositionManager::new(make_config(4, &tmp));
        // Below ~$7.69 → simple
        assert_eq!(mgr.exit_mode(dec!(7.00), false), "simple");
        assert_eq!(mgr.exit_mode(dec!(5.00), false), "simple");
        assert_eq!(mgr.exit_mode(dec!(1.00), false), "simple");
    }

    #[test]
    fn record_trigger_fill_converts_raw_to_decimal() {
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Position with 1000 tokens (decimal), token_decimals=9
        // Trigger order amount is in raw lamports: 330 tokens × 10^9 = 330_000_000_000
        let raw_amount: u64 = 330_000_000_000;
        let pos = mgr.open_position(new_pos(
            "MINT-RAW",
            "RAW",
            dec!(0.001),
            dec!(100.00),
            dec!(1000),
            vec![make_trigger_order(
                "ORD-RAW",
                ExitTier::TakeProfit1,
                raw_amount,
                dec!(0.0015),
            )],
            9,
        ));
        let id = pos.id.clone();

        mgr.record_trigger_fill(&id, "ORD-RAW", dec!(495.00), "SIG-RAW".to_string());

        let p = mgr.open_positions();
        let pos = p.iter().find(|p| p.id == id).unwrap();
        // remaining_tokens should be 1000 - 330 = 670 (not 1000 - 330_000_000_000)
        assert_eq!(pos.remaining_tokens, dec!(670));
        assert!(
            pos.remaining_tokens > Decimal::ZERO,
            "remaining_tokens must not go negative"
        );
    }

    // ── Duplicate mint guard test ──

    #[test]
    fn held_mints_includes_needs_exit_placement() {
        use std::collections::HashSet;
        let tmp = TempDir::new().unwrap();
        let mut mgr = EdgePositionManager::new(make_config(4, &tmp));

        // Add an open position
        let open_pos = Position {
            id: "p1".into(),
            mint: "MINT_OPEN".into(),
            symbol: "OPEN".into(),
            entry_price: dec!(1.0),
            entry_amount_usd: dec!(10.0),
            token_amount: dec!(10.0),
            remaining_tokens: dec!(10.0),
            token_decimals: 9,
            current_price: dec!(1.0),
            highest_price: dec!(1.0),
            pnl_pct: Decimal::ZERO,
            trigger_orders: vec![],
            partial_exits: vec![],
            opened_at: 1000,
            status: PositionStatus::Open,
            exit_retry_count: 0,
            market_sell_retry_count: 0,
            pnl_accumulated: false,
            source_tag: None,
            signal_score: None,
            stranded_tokens: false,
        };
        // Add a NeedsExitPlacement position
        let needs_exit_pos = Position {
            id: "p2".into(),
            mint: "MINT_NEEDS_EXIT".into(),
            symbol: "NEEDS".into(),
            entry_price: dec!(2.0),
            entry_amount_usd: dec!(20.0),
            token_amount: dec!(10.0),
            remaining_tokens: dec!(10.0),
            token_decimals: 9,
            current_price: dec!(2.0),
            highest_price: dec!(2.0),
            pnl_pct: Decimal::ZERO,
            trigger_orders: vec![],
            partial_exits: vec![],
            opened_at: 1000,
            status: PositionStatus::NeedsExitPlacement,
            exit_retry_count: 0,
            market_sell_retry_count: 0,
            pnl_accumulated: false,
            source_tag: None,
            signal_score: None,
            stranded_tokens: false,
        };
        mgr.positions.push(open_pos);
        mgr.positions.push(needs_exit_pos);

        // Build held_mints set (same logic as strategy.rs duplicate guard)
        let held_mints: HashSet<String> = mgr
            .open_positions()
            .iter()
            .map(|p| p.mint.clone())
            .collect();

        assert!(held_mints.contains("MINT_OPEN"));
        assert!(held_mints.contains("MINT_NEEDS_EXIT"));
        assert!(!held_mints.contains("NEW_MINT"));
    }

    // ── Kelly criterion tests ──

    /// Helper: create a closed position with given entry and exit amounts.
    fn add_closed_position(mgr: &mut EdgePositionManager, entry_usd: Decimal, exit_usd: Decimal) {
        let pos = mgr.open_position(new_pos(
            &format!("MINT-{}", mgr.positions.len()),
            "T",
            dec!(1.0),
            entry_usd,
            dec!(100),
            vec![make_trigger_order(
                &format!("ORD-{}", mgr.positions.len()),
                ExitTier::TakeProfit1,
                100_000_000_000,
                dec!(2.0),
            )],
            9,
        ));
        let id = pos.id.clone();
        let order_id = pos.trigger_orders[0].order_id.clone();
        mgr.record_trigger_fill(&id, &order_id, exit_usd, "SIG".to_string());
    }

    #[test]
    fn kelly_insufficient_trades_returns_one() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.kelly_enabled = true;
        config.kelly_min_trades = 10;
        let mut mgr = EdgePositionManager::new(config);

        // Add only 5 closed positions (< kelly_min_trades=10)
        for _ in 0..5 {
            add_closed_position(&mut mgr, dec!(10.0), dec!(15.0));
        }

        assert_eq!(mgr.kelly_multiplier(), Decimal::ONE);
    }

    #[test]
    fn kelly_balanced_win_rate() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(20, &tmp);
        config.kelly_enabled = true;
        config.kelly_min_trades = 10;
        let mut mgr = EdgePositionManager::new(config);

        // 5 wins: entry $10, exit $30 → +200% each
        for _ in 0..5 {
            add_closed_position(&mut mgr, dec!(10.0), dec!(30.0));
        }
        // 5 losses: entry $10, exit $0 → -100% each
        for _ in 0..5 {
            add_closed_position(&mut mgr, dec!(10.0), dec!(0.0));
        }

        // win_rate=0.5, avg_win=200%, avg_loss=100%, ratio=2.0
        // kelly = (0.5 * 2.0 - 0.5) / 2.0 = 0.25
        // half_kelly = 0.125 → clamped to 0.5
        let k = mgr.kelly_multiplier();
        assert_eq!(k, dec!(0.5));
    }

    #[test]
    fn kelly_high_win_rate() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(20, &tmp);
        config.kelly_enabled = true;
        config.kelly_min_trades = 10;
        let mut mgr = EdgePositionManager::new(config);

        // 9 wins: entry $10, exit $40 → +300%
        for _ in 0..9 {
            add_closed_position(&mut mgr, dec!(10.0), dec!(40.0));
        }
        // 1 loss: entry $10, exit $0 → -100%
        add_closed_position(&mut mgr, dec!(10.0), dec!(0.0));

        // win_rate=0.9, avg_win=300%, avg_loss=100%, ratio=3.0
        // kelly = (0.9 * 3.0 - 0.1) / 3.0 = 2.6/3.0 = 0.8667
        // half_kelly = 0.4333 → within [0.5, 2.0]? No, 0.4333 < 0.5 → clamped to 0.5
        // Wait: let me recalc. half = 0.8667/2 = 0.4333 → clamped to 0.5
        let k = mgr.kelly_multiplier();
        assert_eq!(k, dec!(0.5));
    }

    #[test]
    fn kelly_low_win_rate_clamps_to_floor() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(20, &tmp);
        config.kelly_enabled = true;
        config.kelly_min_trades = 10;
        let mut mgr = EdgePositionManager::new(config);

        // 1 win: entry $10, exit $15 → +50%
        add_closed_position(&mut mgr, dec!(10.0), dec!(15.0));
        // 9 losses: entry $10, exit $5 → -50%
        for _ in 0..9 {
            add_closed_position(&mut mgr, dec!(10.0), dec!(5.0));
        }

        // win_rate=0.1, avg_win=50%, avg_loss=50%, ratio=1.0
        // kelly = (0.1 * 1.0 - 0.9) / 1.0 = -0.8
        // half_kelly = -0.4 → clamped to 0.5
        let k = mgr.kelly_multiplier();
        assert_eq!(k, dec!(0.5));
    }

    // ── Drawdown scaling tests ──

    #[test]
    fn drawdown_scaling_tiers() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.adaptive_drawdown_scaling = true;
        config.seed_budget_usd = dec!(100.0);
        let mut mgr = EdgePositionManager::new(config);

        // No drawdown → 1.0
        assert_eq!(mgr.drawdown_scale_factor(), Decimal::ONE);

        // Set session high then create drawdown
        mgr.session_pnl_high = dec!(20.0);
        mgr.cumulative_realized_pnl = dec!(20.0);

        // 0% drawdown → 1.0
        assert_eq!(mgr.drawdown_scale_factor(), Decimal::ONE);

        // 7% drawdown of $100 budget = $7 drop from high
        mgr.cumulative_realized_pnl = dec!(13.0); // 20 - 13 = 7
        assert_eq!(mgr.drawdown_scale_factor(), dec!(0.8));

        // 12% drawdown = $12 drop from high
        mgr.cumulative_realized_pnl = dec!(8.0); // 20 - 8 = 12
        assert_eq!(mgr.drawdown_scale_factor(), dec!(0.6));

        // 18% drawdown = $18 drop from high
        mgr.cumulative_realized_pnl = dec!(2.0); // 20 - 2 = 18
        assert_eq!(mgr.drawdown_scale_factor(), dec!(0.4));

        // 22% drawdown = $22 drop from high
        mgr.cumulative_realized_pnl = dec!(-2.0); // 20 - (-2) = 22
        assert_eq!(mgr.drawdown_scale_factor(), Decimal::ZERO);
    }

    #[test]
    fn drawdown_scaling_disabled_returns_one() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.adaptive_drawdown_scaling = false;
        let mut mgr = EdgePositionManager::new(config);

        mgr.session_pnl_high = dec!(20.0);
        mgr.cumulative_realized_pnl = dec!(-5.0);
        assert_eq!(mgr.drawdown_scale_factor(), Decimal::ONE);
    }

    #[test]
    fn drawdown_scaling_halts_entries_above_20pct() {
        let tmp = TempDir::new().unwrap();
        let mut config = make_config(4, &tmp);
        config.adaptive_drawdown_scaling = true;
        config.seed_budget_usd = dec!(100.0);
        let mut mgr = EdgePositionManager::new(config);

        mgr.session_pnl_high = dec!(10.0);
        mgr.cumulative_realized_pnl = dec!(-15.0); // 25% drawdown

        // calculate_position_size should return 0 when drawdown > 20%
        let size = mgr.calculate_position_size(dec!(50.0), None, 0.6);
        assert_eq!(size, Decimal::ZERO);
    }
}
