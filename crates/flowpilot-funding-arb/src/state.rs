//! Persistent state for the funding-rate arbitrage strategy.

use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// One side of the delta-neutral pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegSnapshot {
    /// Venue-level identifier (e.g. spot pair, perp symbol).
    pub venue_symbol: String,
    /// Signed notional in USD. Positive = long, negative = short.
    pub signed_notional_usd: Decimal,
    /// Average fill price for the current exposure.
    pub avg_price: Decimal,
    /// When the leg was last modified.
    pub updated_at: DateTime<Utc>,
}

impl LegSnapshot {
    /// Magnitude of this leg's notional.
    pub fn abs_notional(&self) -> Decimal {
        self.signed_notional_usd.abs()
    }
}

/// A single realised funding payment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FundingPayment {
    /// Payment timestamp.
    pub at: DateTime<Utc>,
    /// Signed USD amount. Positive = received, negative = paid.
    pub amount_usd: Decimal,
    /// Annualised bps observed at the time of payment.
    pub annualised_bps: i32,
}

/// Persistent state of the funding-arb strategy.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FundingArbState {
    /// Long-side leg (typically spot). `None` when flat.
    pub long_leg: Option<LegSnapshot>,
    /// Short-side leg (typically perp). `None` when flat.
    pub short_leg: Option<LegSnapshot>,
    /// Running total of funding received net of paid, in USD.
    pub cumulative_funding_usd: Decimal,
    /// Running total of fees paid on fills, in USD.
    pub cumulative_fees_usd: Decimal,
    /// When the current position was opened, if any.
    pub opened_at: Option<DateTime<Utc>>,
    /// Last annualised funding bps observed (for exit decisions).
    pub last_annualised_bps: Option<i32>,
    /// Recent funding payments, newest last. Bounded in-memory by the
    /// strategy to keep the file small.
    pub payment_history: VecDeque<FundingPayment>,
    /// Count of completed round trips (open → close).
    pub completed_cycles: u64,
}

impl FundingArbState {
    /// Create a new, empty state.
    pub fn new() -> Self {
        Self::default()
    }

    /// True if both legs are populated.
    pub fn is_in_position(&self) -> bool {
        self.long_leg.is_some() && self.short_leg.is_some()
    }

    /// Absolute skew between legs in USD (0 when perfectly hedged).
    pub fn hedge_skew_usd(&self) -> Decimal {
        match (&self.long_leg, &self.short_leg) {
            (Some(l), Some(s)) => (l.abs_notional() - s.abs_notional()).abs(),
            _ => Decimal::ZERO,
        }
    }

    /// Skew as a percentage of average per-leg notional. Returns 0 when flat.
    pub fn hedge_skew_pct(&self) -> Decimal {
        match (&self.long_leg, &self.short_leg) {
            (Some(l), Some(s)) => {
                let avg = (l.abs_notional() + s.abs_notional()) / Decimal::from(2);
                if avg.is_zero() {
                    Decimal::ZERO
                } else {
                    self.hedge_skew_usd() / avg * Decimal::from(100)
                }
            }
            _ => Decimal::ZERO,
        }
    }

    /// Record an opening or rebalance fill on a leg.
    pub fn upsert_leg(&mut self, long_side: bool, leg: LegSnapshot) {
        if long_side {
            self.long_leg = Some(leg);
        } else {
            self.short_leg = Some(leg);
        }
        if self.long_leg.is_some() && self.short_leg.is_some() && self.opened_at.is_none() {
            self.opened_at = Some(Utc::now());
        }
    }

    /// Record a funding payment. Bounds history at `max_history` entries.
    pub fn record_payment(&mut self, payment: FundingPayment, max_history: usize) {
        self.cumulative_funding_usd += payment.amount_usd;
        self.last_annualised_bps = Some(payment.annualised_bps);
        self.payment_history.push_back(payment);
        while self.payment_history.len() > max_history {
            self.payment_history.pop_front();
        }
    }

    /// Sum of funding received or paid within the last `window` duration.
    pub fn funding_in_window(&self, window: Duration) -> Decimal {
        let cutoff = Utc::now() - window;
        self.payment_history
            .iter()
            .filter(|p| p.at >= cutoff)
            .map(|p| p.amount_usd)
            .sum()
    }

    /// Close both legs and increment the cycle counter.
    pub fn close_both_legs(&mut self) {
        self.long_leg = None;
        self.short_leg = None;
        self.opened_at = None;
        self.completed_cycles += 1;
    }

    /// Add fees to the cumulative counter.
    pub fn record_fees(&mut self, amount_usd: Decimal) {
        self.cumulative_fees_usd += amount_usd;
    }

    /// Net P&L = cumulative funding - cumulative fees.
    pub fn net_pnl_usd(&self) -> Decimal {
        self.cumulative_funding_usd - self.cumulative_fees_usd
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn leg(symbol: &str, signed: Decimal) -> LegSnapshot {
        LegSnapshot {
            venue_symbol: symbol.into(),
            signed_notional_usd: signed,
            avg_price: dec!(150),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn new_state_is_flat() {
        let s = FundingArbState::new();
        assert!(!s.is_in_position());
        assert_eq!(s.hedge_skew_usd(), Decimal::ZERO);
        assert_eq!(s.net_pnl_usd(), Decimal::ZERO);
    }

    #[test]
    fn upsert_both_legs_marks_in_position() {
        let mut s = FundingArbState::new();
        s.upsert_leg(true, leg("SOL/USDC", dec!(75)));
        assert!(!s.is_in_position());
        s.upsert_leg(false, leg("SOL-PERP", dec!(-75)));
        assert!(s.is_in_position());
        assert!(s.opened_at.is_some());
    }

    #[test]
    fn hedge_skew_pct_is_zero_when_balanced() {
        let mut s = FundingArbState::new();
        s.upsert_leg(true, leg("SOL/USDC", dec!(75)));
        s.upsert_leg(false, leg("SOL-PERP", dec!(-75)));
        assert_eq!(s.hedge_skew_pct(), Decimal::ZERO);
    }

    #[test]
    fn hedge_skew_pct_detects_imbalance() {
        let mut s = FundingArbState::new();
        s.upsert_leg(true, leg("SOL/USDC", dec!(80)));
        s.upsert_leg(false, leg("SOL-PERP", dec!(-70)));
        // skew = 10, avg = 75 → 13.33%
        let pct = s.hedge_skew_pct();
        assert!(pct > dec!(13) && pct < dec!(14));
    }

    #[test]
    fn record_payment_tracks_cumulative() {
        let mut s = FundingArbState::new();
        s.record_payment(
            FundingPayment {
                at: Utc::now(),
                amount_usd: dec!(0.05),
                annualised_bps: 1500,
            },
            10,
        );
        s.record_payment(
            FundingPayment {
                at: Utc::now(),
                amount_usd: dec!(0.03),
                annualised_bps: 1200,
            },
            10,
        );
        assert_eq!(s.cumulative_funding_usd, dec!(0.08));
        assert_eq!(s.last_annualised_bps, Some(1200));
    }

    #[test]
    fn payment_history_is_bounded() {
        let mut s = FundingArbState::new();
        for i in 0..20 {
            s.record_payment(
                FundingPayment {
                    at: Utc::now(),
                    amount_usd: Decimal::from(i),
                    annualised_bps: 1000,
                },
                5,
            );
        }
        assert_eq!(s.payment_history.len(), 5);
    }

    #[test]
    fn close_both_legs_resets_legs_and_increments_cycle() {
        let mut s = FundingArbState::new();
        s.upsert_leg(true, leg("SOL/USDC", dec!(75)));
        s.upsert_leg(false, leg("SOL-PERP", dec!(-75)));
        s.close_both_legs();
        assert!(!s.is_in_position());
        assert!(s.opened_at.is_none());
        assert_eq!(s.completed_cycles, 1);
    }

    #[test]
    fn net_pnl_is_funding_minus_fees() {
        let mut s = FundingArbState::new();
        s.cumulative_funding_usd = dec!(5);
        s.record_fees(dec!(1.2));
        assert_eq!(s.net_pnl_usd(), dec!(3.8));
    }
}
