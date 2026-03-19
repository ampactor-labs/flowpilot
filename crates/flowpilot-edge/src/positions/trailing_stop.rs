//! Trailing stop logic for edge positions.
//!
//! Contains the dynamic trailing stop computation (time-decay for pump.fun tokens,
//! PnL-tiered for standard tokens) and software trailing stop checks (fallback when
//! no on-chain TrailingStop trigger order is present).

use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::types::{ExitTier, TriggerOrderStatus};

use super::EdgePositionManager;

impl EdgePositionManager {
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
    pub(super) fn compute_dynamic_trail(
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
            let age_secs = Utc::now().timestamp() - opened_at;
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
        let age_secs = Utc::now().timestamp() - pos.opened_at;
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
        let age_secs = Utc::now().timestamp() - pos.opened_at;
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
}
