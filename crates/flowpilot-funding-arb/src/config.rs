//! Configuration for the funding-rate arbitrage strategy.
//!
//! All numeric thresholds are expressed in familiar units:
//! - funding thresholds in basis points of **annualised** rate
//! - notional sizes in USD
//! - intervals in seconds
//!
//! Defaults are tuned for a $100 seed on a single major pair.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::Deserialize;

/// Configuration for [`crate::FundingArbStrategy`].
#[derive(Debug, Clone, Deserialize)]
pub struct FundingArbConfig {
    /// Whether the strategy is enabled.
    pub enabled: bool,

    /// Spot trading pair, e.g. `"SOL/USDC"`.
    pub pair: String,

    /// Perp symbol as understood by the perp exchange adapter, e.g. `"SOL-PERP"`.
    pub perp_symbol: String,

    /// Seed budget in USD. Hard cap on total equity deployed across both legs.
    pub seed_budget_usd: Decimal,

    /// Target notional per leg in USD. Same size is placed on spot and perp.
    pub position_notional_usd: Decimal,

    /// Absolute maximum per-leg notional, even if config is hot-reloaded.
    pub max_position_notional_usd: Decimal,

    /// Gross leverage cap: `(spot_notional + |perp_notional|) / seed_budget_usd`
    /// must stay ≤ this value. Default 2.0 (1× each leg).
    #[serde(default = "default_max_gross_leverage")]
    pub max_gross_leverage: Decimal,

    /// Enter when annualised funding rate (bps) is **greater than or equal**
    /// to this threshold. A positive value means the strategy goes long spot
    /// and short perp (shorts are paid).
    pub min_annualised_funding_bps: i32,

    /// Close when the annualised funding rate decays below this threshold,
    /// or flips sign. Must be strictly lower than `min_annualised_funding_bps`.
    pub exit_annualised_funding_bps: i32,

    /// Funding payment interval on the perp venue, in seconds.
    /// Most venues use 8 hours = 28 800 s.
    #[serde(default = "default_funding_interval_secs")]
    pub funding_interval_secs: u64,

    /// Strategy poll interval in seconds. How often to re-check the funding
    /// rate and hedge balance.
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,

    /// Maximum tolerated imbalance between spot and perp notionals, expressed
    /// as a percentage of per-leg notional. Default 2.0.
    #[serde(default = "default_hedge_skew_tolerance_pct")]
    pub hedge_skew_tolerance_pct: Decimal,

    /// Circuit breaker: if cumulative funding paid (i.e. negative) within the
    /// last 24 hours exceeds this USD amount, close immediately.
    #[serde(default = "default_max_daily_funding_paid_usd")]
    pub max_daily_funding_paid_usd: Decimal,

    /// Estimated maker fee in basis points, used for cost-aware entry gating
    /// (the strategy refuses to enter if projected first-interval funding
    /// income does not cover 2× round-trip cost).
    #[serde(default = "default_fee_bps")]
    pub taker_fee_bps: Decimal,

    /// Estimated slippage in basis points, applied to each fill.
    #[serde(default = "default_slippage_bps")]
    pub slippage_bps: Decimal,
}

fn default_max_gross_leverage() -> Decimal {
    dec!(2.0)
}
fn default_funding_interval_secs() -> u64 {
    28_800
}
fn default_poll_interval_secs() -> u64 {
    300
}
fn default_hedge_skew_tolerance_pct() -> Decimal {
    dec!(2.0)
}
fn default_max_daily_funding_paid_usd() -> Decimal {
    dec!(5.0)
}
fn default_fee_bps() -> Decimal {
    dec!(7)
}
fn default_slippage_bps() -> Decimal {
    dec!(3)
}

impl FundingArbConfig {
    /// Validate configuration invariants.
    ///
    /// Returns a static error message on the first failure, or `None` if all
    /// checks pass. The strategy calls this in `initialize()` and refuses to
    /// start on error.
    pub fn validate(&self) -> Option<&'static str> {
        if self.pair.is_empty() {
            return Some("pair must be set");
        }
        if self.perp_symbol.is_empty() {
            return Some("perp_symbol must be set");
        }
        if self.seed_budget_usd <= Decimal::ZERO {
            return Some("seed_budget_usd must be positive");
        }
        if self.position_notional_usd <= Decimal::ZERO {
            return Some("position_notional_usd must be positive");
        }
        if self.position_notional_usd > self.max_position_notional_usd {
            return Some("position_notional_usd must be ≤ max_position_notional_usd");
        }
        if self.max_gross_leverage <= Decimal::ZERO || self.max_gross_leverage > dec!(5.0) {
            return Some("max_gross_leverage must be in (0, 5]");
        }
        // Both legs together must fit inside the leverage cap.
        let gross = self.position_notional_usd * dec!(2);
        if gross > self.seed_budget_usd * self.max_gross_leverage {
            return Some("position_notional_usd × 2 exceeds seed_budget_usd × max_gross_leverage");
        }
        if self.exit_annualised_funding_bps >= self.min_annualised_funding_bps {
            return Some("exit_annualised_funding_bps must be strictly less than min_annualised_funding_bps");
        }
        if self.min_annualised_funding_bps <= 0 {
            return Some("min_annualised_funding_bps must be positive");
        }
        if self.funding_interval_secs < 60 {
            return Some("funding_interval_secs must be at least 60");
        }
        if self.poll_interval_secs < 10 {
            return Some("poll_interval_secs must be at least 10");
        }
        if self.hedge_skew_tolerance_pct <= Decimal::ZERO
            || self.hedge_skew_tolerance_pct > dec!(25)
        {
            return Some("hedge_skew_tolerance_pct must be in (0, 25]");
        }
        if self.taker_fee_bps < Decimal::ZERO || self.taker_fee_bps > dec!(100) {
            return Some("taker_fee_bps must be in [0, 100]");
        }
        if self.slippage_bps < Decimal::ZERO || self.slippage_bps > dec!(200) {
            return Some("slippage_bps must be in [0, 200]");
        }
        None
    }

    /// Round-trip cost estimate in bps of notional: 2 fills × (fee + slippage).
    pub fn round_trip_cost_bps(&self) -> Decimal {
        (self.taker_fee_bps + self.slippage_bps) * dec!(2)
    }

    /// Expected funding income per interval in USD, given an annualised rate.
    pub fn funding_income_per_interval(&self, annualised_bps: i32) -> Decimal {
        let intervals_per_year =
            Decimal::from(365 * 24 * 60 * 60u64) / Decimal::from(self.funding_interval_secs);
        let rate_per_interval = Decimal::from(annualised_bps) / dec!(10_000) / intervals_per_year;
        self.position_notional_usd * rate_per_interval
    }

    /// Refuse to enter unless projected income over the next `n` intervals
    /// covers at least `required_multiple` × round-trip cost. Used as a
    /// cost-aware gate inside the strategy.
    pub fn is_entry_economically_viable(
        &self,
        annualised_bps: i32,
        intervals_lookahead: u32,
        required_multiple: Decimal,
    ) -> bool {
        if annualised_bps < self.min_annualised_funding_bps {
            return false;
        }
        let per_interval = self.funding_income_per_interval(annualised_bps);
        let projected = per_interval * Decimal::from(intervals_lookahead);
        let round_trip_cost =
            self.position_notional_usd * self.round_trip_cost_bps() / dec!(10_000);
        projected >= round_trip_cost * required_multiple
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_config() -> FundingArbConfig {
        FundingArbConfig {
            enabled: true,
            pair: "SOL/USDC".into(),
            perp_symbol: "SOL-PERP".into(),
            seed_budget_usd: dec!(100),
            position_notional_usd: dec!(75),
            max_position_notional_usd: dec!(150),
            max_gross_leverage: dec!(2.0),
            min_annualised_funding_bps: 1500,
            exit_annualised_funding_bps: 500,
            funding_interval_secs: 28_800,
            poll_interval_secs: 300,
            hedge_skew_tolerance_pct: dec!(2),
            max_daily_funding_paid_usd: dec!(5),
            taker_fee_bps: dec!(7),
            slippage_bps: dec!(3),
        }
    }

    #[test]
    fn valid_config_passes() {
        assert_eq!(valid_config().validate(), None);
    }

    #[test]
    fn rejects_empty_pair() {
        let mut c = valid_config();
        c.pair.clear();
        assert_eq!(c.validate(), Some("pair must be set"));
    }

    #[test]
    fn rejects_exit_threshold_above_entry() {
        let mut c = valid_config();
        c.exit_annualised_funding_bps = 2000;
        assert!(c.validate().unwrap().contains("exit_annualised_funding_bps"));
    }

    #[test]
    fn rejects_position_exceeding_leverage() {
        let mut c = valid_config();
        c.position_notional_usd = dec!(150);
        c.max_position_notional_usd = dec!(200);
        // 150 × 2 = 300 > 100 × 2 = 200
        assert!(c.validate().unwrap().contains("leverage"));
    }

    #[test]
    fn rejects_zero_budget() {
        let mut c = valid_config();
        c.seed_budget_usd = dec!(0);
        assert_eq!(c.validate(), Some("seed_budget_usd must be positive"));
    }

    #[test]
    fn round_trip_cost_is_twice_per_leg() {
        // 7 + 3 = 10 bps per fill, × 2 fills = 20 bps round trip
        assert_eq!(valid_config().round_trip_cost_bps(), dec!(20));
    }

    #[test]
    fn funding_income_scales_with_rate() {
        let c = valid_config();
        // 15% APR on $75 over an 8h interval:
        // 75 × 0.15 / 1095 ≈ 0.01027
        let income = c.funding_income_per_interval(1500);
        assert!(income > dec!(0.01) && income < dec!(0.012));
    }

    #[test]
    fn entry_gate_rejects_below_threshold() {
        let c = valid_config();
        assert!(!c.is_entry_economically_viable(1000, 10, dec!(2)));
    }

    #[test]
    fn entry_gate_accepts_when_income_covers_cost() {
        let c = valid_config();
        // Many intervals of compounding funding > 2× round trip cost
        assert!(c.is_entry_economically_viable(2000, 30, dec!(2)));
    }
}
