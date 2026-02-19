use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::tick_math::{offset_tick, price_to_tick, tick_to_price};

/// Context providing current market and position state for rebalance decisions.
///
/// This context carries everything a strategy needs to make cost-aware decisions:
/// position economics, pool economics, cost estimates, and volatility.
#[derive(Debug, Clone)]
pub struct RebalanceContext {
    /// Current market price of the pool.
    pub current_price: Decimal,
    /// Lower tick of the current position.
    pub position_lower_tick: i32,
    /// Upper tick of the current position.
    pub position_upper_tick: i32,
    /// Tick spacing for this pool (determined by fee tier).
    pub tick_spacing: i32,
    /// Threshold in percentage points for triggering rebalance.
    pub rebalance_threshold_pct: Decimal,

    // -- Position economics --
    /// Unclaimed fees in token A.
    pub unclaimed_fees_a: Decimal,
    /// Unclaimed fees in token B.
    pub unclaimed_fees_b: Decimal,
    /// Virtual liquidity of the position.
    pub position_liquidity: Decimal,
    /// Seconds since position was created.
    pub position_age_secs: u64,

    // -- Pool economics --
    /// Pool fee tier in basis points (e.g. 30 = 0.3%).
    pub pool_fee_rate_bps: u32,
    /// Total value locked in the pool (USD), if known.
    pub pool_tvl_usd: Option<Decimal>,
    /// 24h trading volume (USD), if known.
    pub pool_volume_24h_usd: Option<Decimal>,

    // -- Cost estimation --
    /// Estimated total cost of a rebalance in USD (gas + tip + slippage).
    pub estimated_rebalance_cost_usd: Decimal,

    // -- Volatility --
    /// Realized daily volatility over the last 24h (stddev of hourly returns).
    /// None if insufficient price history.
    pub realized_vol_24h: Option<Decimal>,

    // -- Time tracking --
    /// Seconds the position has been continuously out of range (0 if in range).
    pub time_out_of_range_secs: u64,
}

impl RebalanceContext {
    /// Check if the current price is within the position's active range.
    pub fn is_in_range(&self) -> bool {
        let current_tick = price_to_tick(self.current_price, self.tick_spacing);
        current_tick >= self.position_lower_tick && current_tick <= self.position_upper_tick
    }

    /// Hourly fee accrual rate in token-B terms at the given price.
    ///
    /// Returns `None` if the position is too young (< 60s) to estimate.
    pub fn fee_rate_per_hour(&self, price: Decimal) -> Option<Decimal> {
        if self.position_age_secs < 60 {
            return None;
        }
        let total_fees = self.unclaimed_fees_a * price + self.unclaimed_fees_b;
        let hours = Decimal::from(self.position_age_secs) / Decimal::from(3600u32);
        if hours.is_zero() {
            return None;
        }
        Some(total_fees / hours)
    }

    /// Total unclaimed fee value in token-B terms at the given price.
    pub fn unclaimed_fees_value(&self, price: Decimal) -> Decimal {
        self.unclaimed_fees_a * price + self.unclaimed_fees_b
    }

    /// Calculate the distance from the current price to the nearest range boundary.
    /// Returns negative if price is below range, positive if above.
    pub fn range_distance_pct(&self) -> Decimal {
        let lower_price = tick_to_price(self.position_lower_tick);
        let upper_price = tick_to_price(self.position_upper_tick);

        if self.current_price < lower_price {
            // Below range: negative percentage
            (self.current_price - lower_price) / lower_price * Decimal::ONE_HUNDRED
        } else if self.current_price > upper_price {
            // Above range: positive percentage
            (self.current_price - upper_price) / upper_price * Decimal::ONE_HUNDRED
        } else {
            // In range: return distance to nearest boundary as percentage of range
            let range = upper_price - lower_price;
            if range.is_zero() {
                return Decimal::ZERO;
            }
            let to_lower = self.current_price - lower_price;
            let to_upper = upper_price - self.current_price;
            if to_lower < to_upper {
                -to_lower / range * Decimal::ONE_HUNDRED
            } else {
                to_upper / range * Decimal::ONE_HUNDRED
            }
        }
    }
}

/// Action recommended by a rebalance strategy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebalanceAction {
    /// No action needed, position is optimal.
    Hold,
    /// Withdraw liquidity and redeposit in a new range.
    Rebalance {
        new_lower_tick: i32,
        new_upper_tick: i32,
    },
    /// Close position entirely (e.g., price moved too far).
    Close,
}

/// Trait for LP position rebalancing strategies.
///
/// Implementations determine when and how to rebalance concentrated liquidity
/// positions based on current market conditions.
pub trait RebalanceStrategy: Send + Sync {
    /// Human-readable name of this strategy.
    fn name(&self) -> &str;

    /// Evaluate current context and recommend an action.
    fn evaluate(&self, ctx: &RebalanceContext) -> RebalanceAction;

    /// Calculate new range ticks for a rebalance given current price.
    fn calculate_new_range(&self, current_price: Decimal, tick_spacing: i32) -> (i32, i32);
}

/// Centered strategy: maintains a symmetric range around the current price.
///
/// When price moves outside the range or close to boundaries, rebalances
/// to center the new range on the current price.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CenteredStrategy {
    /// Range width as percentage of price (e.g., 10 = +/-5% from center).
    pub range_width_pct: Decimal,
    /// Rebalance when price is within this % of range boundary.
    pub rebalance_trigger_pct: Decimal,
}

impl CenteredStrategy {
    pub fn new(range_width_pct: Decimal, rebalance_trigger_pct: Decimal) -> Self {
        Self {
            range_width_pct,
            rebalance_trigger_pct,
        }
    }

    /// Create with default parameters (10% range, rebalance at 80% to boundary).
    pub fn default_params() -> Self {
        Self {
            range_width_pct: Decimal::new(10, 0),      // 10%
            rebalance_trigger_pct: Decimal::new(2, 0), // 2% from edge
        }
    }
}

impl RebalanceStrategy for CenteredStrategy {
    fn name(&self) -> &str {
        "centered"
    }

    fn evaluate(&self, ctx: &RebalanceContext) -> RebalanceAction {
        // If out of range, definitely rebalance
        if !ctx.is_in_range() {
            let (lower, upper) = self.calculate_new_range(ctx.current_price, ctx.tick_spacing);
            return RebalanceAction::Rebalance {
                new_lower_tick: lower,
                new_upper_tick: upper,
            };
        }

        // Check if close to boundary (within trigger percentage of edge)
        let distance = ctx.range_distance_pct().abs();
        if distance < self.rebalance_trigger_pct {
            let (lower, upper) = self.calculate_new_range(ctx.current_price, ctx.tick_spacing);
            return RebalanceAction::Rebalance {
                new_lower_tick: lower,
                new_upper_tick: upper,
            };
        }

        RebalanceAction::Hold
    }

    fn calculate_new_range(&self, current_price: Decimal, tick_spacing: i32) -> (i32, i32) {
        let half_width = self.range_width_pct / Decimal::TWO;

        let lower_tick = offset_tick(current_price, -half_width, tick_spacing);
        let upper_tick = offset_tick(current_price, half_width, tick_spacing);

        (lower_tick, upper_tick)
    }
}

/// Asymmetric strategy: positions range with different widths above/below current price.
///
/// Useful for directional views or to capture more fees in expected price movement direction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsymmetricStrategy {
    /// Percentage below current price for lower bound.
    pub lower_offset_pct: Decimal,
    /// Percentage above current price for upper bound.
    pub upper_offset_pct: Decimal,
    /// Only rebalance if price moves this far outside range (avoid over-trading).
    pub exit_threshold_pct: Decimal,
}

impl AsymmetricStrategy {
    pub fn new(
        lower_offset_pct: Decimal,
        upper_offset_pct: Decimal,
        exit_threshold_pct: Decimal,
    ) -> Self {
        Self {
            lower_offset_pct,
            upper_offset_pct,
            exit_threshold_pct,
        }
    }

    /// Create bullish configuration: tighter lower bound, wider upper bound.
    pub fn bullish() -> Self {
        Self {
            lower_offset_pct: Decimal::new(3, 0),  // -3%
            upper_offset_pct: Decimal::new(10, 0), // +10%
            exit_threshold_pct: Decimal::new(5, 0),
        }
    }

    /// Create bearish configuration: wider lower bound, tighter upper bound.
    pub fn bearish() -> Self {
        Self {
            lower_offset_pct: Decimal::new(10, 0), // -10%
            upper_offset_pct: Decimal::new(3, 0),  // +3%
            exit_threshold_pct: Decimal::new(5, 0),
        }
    }

    /// Create neutral configuration: equal offsets.
    pub fn neutral() -> Self {
        Self {
            lower_offset_pct: Decimal::new(5, 0), // -5%
            upper_offset_pct: Decimal::new(5, 0), // +5%
            exit_threshold_pct: Decimal::new(3, 0),
        }
    }
}

impl RebalanceStrategy for AsymmetricStrategy {
    fn name(&self) -> &str {
        "asymmetric"
    }

    fn evaluate(&self, ctx: &RebalanceContext) -> RebalanceAction {
        let lower_price = tick_to_price(ctx.position_lower_tick);
        let upper_price = tick_to_price(ctx.position_upper_tick);

        // Check how far outside the range we are
        let exit_distance = if ctx.current_price < lower_price {
            (lower_price - ctx.current_price) / lower_price * Decimal::ONE_HUNDRED
        } else if ctx.current_price > upper_price {
            (ctx.current_price - upper_price) / upper_price * Decimal::ONE_HUNDRED
        } else {
            Decimal::ZERO
        };

        // Only rebalance if we've moved past the exit threshold
        if exit_distance > self.exit_threshold_pct {
            let (lower, upper) = self.calculate_new_range(ctx.current_price, ctx.tick_spacing);
            return RebalanceAction::Rebalance {
                new_lower_tick: lower,
                new_upper_tick: upper,
            };
        }

        // Even if slightly out of range, hold if within threshold
        RebalanceAction::Hold
    }

    fn calculate_new_range(&self, current_price: Decimal, tick_spacing: i32) -> (i32, i32) {
        let lower_tick = offset_tick(current_price, -self.lower_offset_pct, tick_spacing);
        let upper_tick = offset_tick(current_price, self.upper_offset_pct, tick_spacing);

        (lower_tick, upper_tick)
    }
}

/// Volatility-adaptive strategy: adjusts range width based on realized volatility.
///
/// Narrows the range in calm markets to capture more fees, widens in volatile
/// markets to reduce impermanent loss. Falls back to `base_range_width_pct`
/// when volatility data is unavailable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolatilityAdaptiveStrategy {
    /// Base range width as percentage of price (e.g., 10 = +/-5% from center).
    pub base_range_width_pct: Decimal,
    /// Target daily volatility for multiplier=1.0 (e.g., 0.02 = 2%).
    pub target_daily_vol: Decimal,
    /// Minimum range multiplier (clamp floor).
    pub min_range_multiplier: Decimal,
    /// Maximum range multiplier (clamp ceiling).
    pub max_range_multiplier: Decimal,
    /// Rebalance when price moves this far outside range (%).
    pub rebalance_trigger_pct: Decimal,
}

impl VolatilityAdaptiveStrategy {
    /// Create with default parameters.
    pub fn default_params() -> Self {
        Self {
            base_range_width_pct: Decimal::new(10, 0), // 10%
            target_daily_vol: Decimal::new(2, 2),      // 0.02
            min_range_multiplier: Decimal::new(5, 1),  // 0.5
            max_range_multiplier: Decimal::new(3, 0),  // 3.0
            rebalance_trigger_pct: Decimal::new(2, 0), // 2%
        }
    }

    /// Compute the range multiplier from realized volatility.
    ///
    /// Returns `Decimal::ONE` (no scaling) when volatility is unavailable.
    fn range_multiplier(&self, realized_vol: Option<Decimal>) -> Decimal {
        let vol = match realized_vol {
            Some(v) if !v.is_zero() => v,
            _ => return Decimal::ONE,
        };

        // sqrt(realized_vol / target_vol), clamped
        let ratio = vol / self.target_daily_vol;
        let ratio_f64 = ratio.to_string().parse::<f64>().unwrap_or(1.0);
        let sqrt_val = ratio_f64.sqrt();
        let multiplier = Decimal::try_from(sqrt_val).unwrap_or(Decimal::ONE);

        if multiplier < self.min_range_multiplier {
            self.min_range_multiplier
        } else if multiplier > self.max_range_multiplier {
            self.max_range_multiplier
        } else {
            multiplier
        }
    }

    /// Effective range width after volatility scaling.
    fn effective_range_width(&self, realized_vol: Option<Decimal>) -> Decimal {
        self.base_range_width_pct * self.range_multiplier(realized_vol)
    }
}

impl RebalanceStrategy for VolatilityAdaptiveStrategy {
    fn name(&self) -> &str {
        "volatility_adaptive"
    }

    fn evaluate(&self, ctx: &RebalanceContext) -> RebalanceAction {
        // If out of range, rebalance with adaptive width
        if !ctx.is_in_range() {
            let (lower, upper) = self.calculate_new_range_with_vol(
                ctx.current_price,
                ctx.tick_spacing,
                ctx.realized_vol_24h,
            );
            return RebalanceAction::Rebalance {
                new_lower_tick: lower,
                new_upper_tick: upper,
            };
        }

        // Check if close to boundary
        let distance = ctx.range_distance_pct().abs();
        if distance < self.rebalance_trigger_pct {
            let (lower, upper) = self.calculate_new_range_with_vol(
                ctx.current_price,
                ctx.tick_spacing,
                ctx.realized_vol_24h,
            );
            return RebalanceAction::Rebalance {
                new_lower_tick: lower,
                new_upper_tick: upper,
            };
        }

        RebalanceAction::Hold
    }

    fn calculate_new_range(&self, current_price: Decimal, tick_spacing: i32) -> (i32, i32) {
        // Without context, use base width (no vol data)
        self.calculate_new_range_with_vol(current_price, tick_spacing, None)
    }
}

impl VolatilityAdaptiveStrategy {
    /// Calculate new range using volatility-scaled width.
    fn calculate_new_range_with_vol(
        &self,
        current_price: Decimal,
        tick_spacing: i32,
        realized_vol: Option<Decimal>,
    ) -> (i32, i32) {
        let width = self.effective_range_width(realized_vol);
        let half_width = width / Decimal::TWO;

        let lower_tick = offset_tick(current_price, -half_width, tick_spacing);
        let upper_tick = offset_tick(current_price, half_width, tick_spacing);

        (lower_tick, upper_tick)
    }
}

/// Fee-aware strategy: only rebalances when the expected fee improvement pays back
/// the rebalance cost within a configurable time horizon.
///
/// Decision flow:
/// 1. Estimate current hourly fee rate from accrued fees / position age.
/// 2. Project the fee improvement a tighter range would deliver (ratio of current
///    range width to proposed range width).
/// 3. Compute time-to-breakeven = rebalance_cost / projected hourly improvement.
/// 4. Hold if breakeven exceeds `max_breakeven_hours`, or if already in range and
///    the improvement is below `min_improvement_pct`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeeAwareStrategy {
    /// Desired range width as percentage of price (e.g., 10 = +/-5%).
    pub base_range_width_pct: Decimal,
    /// Maximum hours to recoup the rebalance cost through improved fees.
    pub max_breakeven_hours: Decimal,
    /// Minimum projected fee-rate improvement percentage to justify an in-range rebalance.
    pub min_improvement_pct: Decimal,
    /// Maximum acceptable slippage for cost estimation.
    pub max_slippage_pct: Decimal,
}

impl FeeAwareStrategy {
    /// Create a new fee-aware strategy with explicit parameters.
    pub fn new(
        base_range_width_pct: Decimal,
        max_breakeven_hours: Decimal,
        min_improvement_pct: Decimal,
        max_slippage_pct: Decimal,
    ) -> Self {
        Self {
            base_range_width_pct,
            max_breakeven_hours,
            min_improvement_pct,
            max_slippage_pct,
        }
    }

    /// Create with default parameters (10% range, 24h breakeven, 5% min improvement, 1% slippage).
    pub fn default_params() -> Self {
        Self {
            base_range_width_pct: Decimal::new(10, 0),
            max_breakeven_hours: Decimal::new(24, 0),
            min_improvement_pct: Decimal::new(5, 0),
            max_slippage_pct: Decimal::new(1, 0),
        }
    }

    /// Estimate fee improvement ratio from rebalancing to a tighter range.
    ///
    /// Concentrated liquidity fee income scales inversely with range width:
    /// narrower range = more liquidity per unit capital = proportionally more fees
    /// (when in range). Returns the percentage improvement in hourly fee rate.
    fn projected_improvement_pct(&self, ctx: &RebalanceContext) -> Decimal {
        let current_lower = tick_to_price(ctx.position_lower_tick);
        let current_upper = tick_to_price(ctx.position_upper_tick);
        let current_width = current_upper - current_lower;
        if current_width.is_zero() || ctx.current_price.is_zero() {
            return Decimal::ZERO;
        }
        let current_width_pct = current_width / ctx.current_price * Decimal::ONE_HUNDRED;

        // No improvement if proposed range is wider or equal
        if self.base_range_width_pct >= current_width_pct {
            return Decimal::ZERO;
        }

        // Improvement = (current_width / proposed_width - 1) * 100
        // e.g. 20% width -> 10% width = (2 - 1) * 100 = 100% improvement
        (current_width_pct / self.base_range_width_pct - Decimal::ONE) * Decimal::ONE_HUNDRED
    }
}

impl RebalanceStrategy for FeeAwareStrategy {
    fn name(&self) -> &str {
        "fee_aware"
    }

    fn evaluate(&self, ctx: &RebalanceContext) -> RebalanceAction {
        let rebalance_cost = ctx.estimated_rebalance_cost_usd;

        // If position is too young to estimate fee rate, hold
        let current_fee_rate = match ctx.fee_rate_per_hour(ctx.current_price) {
            Some(rate) => rate,
            None => return RebalanceAction::Hold,
        };

        let improvement_pct = self.projected_improvement_pct(ctx);

        // Projected hourly fee improvement in absolute terms
        let hourly_improvement = if current_fee_rate.is_zero() {
            Decimal::ZERO
        } else {
            current_fee_rate * improvement_pct / Decimal::ONE_HUNDRED
        };

        // No fee improvement possible -- hold
        if hourly_improvement.is_zero() {
            return RebalanceAction::Hold;
        }

        // time_to_breakeven = cost / hourly_improvement
        let time_to_breakeven = rebalance_cost / hourly_improvement;

        // Breakeven takes too long -- hold
        if time_to_breakeven > self.max_breakeven_hours {
            return RebalanceAction::Hold;
        }

        // In range with marginal improvement -- hold
        if ctx.is_in_range() && improvement_pct < self.min_improvement_pct {
            return RebalanceAction::Hold;
        }

        let (lower, upper) = self.calculate_new_range(ctx.current_price, ctx.tick_spacing);
        RebalanceAction::Rebalance {
            new_lower_tick: lower,
            new_upper_tick: upper,
        }
    }

    fn calculate_new_range(&self, current_price: Decimal, tick_spacing: i32) -> (i32, i32) {
        let half_width = self.base_range_width_pct / Decimal::TWO;
        let lower_tick = offset_tick(current_price, -half_width, tick_spacing);
        let upper_tick = offset_tick(current_price, half_width, tick_spacing);
        (lower_tick, upper_tick)
    }
}

/// Factory function to create a strategy from configuration.
pub fn create_strategy(
    config: &flowpilot_core::config::RebalanceStrategyConfig,
) -> Box<dyn RebalanceStrategy> {
    use flowpilot_core::config::RebalanceStrategyConfig;

    match config {
        RebalanceStrategyConfig::Hold => Box::new(HoldStrategy),
        RebalanceStrategyConfig::Rebalance => Box::new(CenteredStrategy::default_params()),
        RebalanceStrategyConfig::RangeShift => Box::new(AsymmetricStrategy::neutral()),
    }
}

/// Hold strategy: never rebalances, always holds the current position.
#[derive(Debug, Clone)]
pub struct HoldStrategy;

impl RebalanceStrategy for HoldStrategy {
    fn name(&self) -> &str {
        "hold"
    }

    fn evaluate(&self, _ctx: &RebalanceContext) -> RebalanceAction {
        RebalanceAction::Hold
    }

    fn calculate_new_range(&self, current_price: Decimal, tick_spacing: i32) -> (i32, i32) {
        // This shouldn't be called for hold strategy, but provide sensible defaults
        let tick = price_to_tick(current_price, tick_spacing);
        (tick - tick_spacing * 10, tick + tick_spacing * 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn make_context(current_price: Decimal, lower_tick: i32, upper_tick: i32) -> RebalanceContext {
        RebalanceContext {
            current_price,
            position_lower_tick: lower_tick,
            position_upper_tick: upper_tick,
            tick_spacing: 60,
            rebalance_threshold_pct: dec!(5),
            unclaimed_fees_a: Decimal::ZERO,
            unclaimed_fees_b: Decimal::ZERO,
            position_liquidity: dec!(1000),
            position_age_secs: 3600,
            pool_fee_rate_bps: 30,
            pool_tvl_usd: None,
            pool_volume_24h_usd: None,
            estimated_rebalance_cost_usd: dec!(0.50),
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        }
    }

    #[test]
    fn test_centered_strategy_in_range_holds() {
        let strategy = CenteredStrategy::default_params();

        // Price at 100, range from ~95 to ~105 (roughly)
        let lower = offset_tick(dec!(100), dec!(-5), 60);
        let upper = offset_tick(dec!(100), dec!(5), 60);
        let ctx = make_context(dec!(100), lower, upper);

        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_centered_strategy_out_of_range_rebalances() {
        let strategy = CenteredStrategy::default_params();

        // Price at 100, but range is 110-120 (price below range)
        let lower = offset_tick(dec!(115), dec!(-5), 60);
        let upper = offset_tick(dec!(115), dec!(5), 60);
        let ctx = make_context(dec!(100), lower, upper);

        let action = strategy.evaluate(&ctx);
        assert!(matches!(action, RebalanceAction::Rebalance { .. }));
    }

    #[test]
    fn test_asymmetric_bullish_range() {
        let strategy = AsymmetricStrategy::bullish();
        let (lower, upper) = strategy.calculate_new_range(dec!(100), 60);

        let lower_price = tick_to_price(lower);
        let upper_price = tick_to_price(upper);

        // Lower should be ~97 (-3%), upper should be ~110 (+10%)
        assert!(lower_price < dec!(98));
        assert!(lower_price > dec!(96));
        assert!(upper_price > dec!(108));
        assert!(upper_price < dec!(112));
    }

    #[test]
    fn test_asymmetric_bearish_range() {
        let strategy = AsymmetricStrategy::bearish();
        let (lower, upper) = strategy.calculate_new_range(dec!(100), 60);

        let lower_price = tick_to_price(lower);
        let upper_price = tick_to_price(upper);

        // Lower should be ~90 (-10%), upper should be ~103 (+3%)
        assert!(lower_price < dec!(91));
        assert!(lower_price > dec!(89));
        assert!(upper_price > dec!(102));
        assert!(upper_price < dec!(104));
    }

    #[test]
    fn test_asymmetric_holds_within_threshold() {
        let strategy = AsymmetricStrategy::neutral();

        // Price slightly outside range but within exit threshold
        let lower = offset_tick(dec!(100), dec!(-5), 60);
        let upper = offset_tick(dec!(100), dec!(5), 60);
        // Price at 106 (about 1% above upper bound of ~105)
        let ctx = make_context(dec!(106), lower, upper);

        let action = strategy.evaluate(&ctx);
        // 1% is less than 3% exit threshold, so should hold
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_asymmetric_rebalances_past_threshold() {
        let strategy = AsymmetricStrategy::neutral();

        let lower = offset_tick(dec!(100), dec!(-5), 60);
        let upper = offset_tick(dec!(100), dec!(5), 60);
        // Price at 115 (about 10% above upper bound)
        let ctx = make_context(dec!(115), lower, upper);

        let action = strategy.evaluate(&ctx);
        assert!(matches!(action, RebalanceAction::Rebalance { .. }));
    }

    #[test]
    fn test_hold_strategy_always_holds() {
        let strategy = HoldStrategy;

        // Even way out of range
        let ctx = make_context(dec!(200), 0, 1000);
        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_context_is_in_range() {
        let lower = price_to_tick(dec!(95), 60);
        let upper = price_to_tick(dec!(105), 60);

        let ctx_in = make_context(dec!(100), lower, upper);
        assert!(ctx_in.is_in_range());

        let ctx_below = make_context(dec!(90), lower, upper);
        assert!(!ctx_below.is_in_range());

        let ctx_above = make_context(dec!(110), lower, upper);
        assert!(!ctx_above.is_in_range());
    }

    #[test]
    fn test_context_range_distance() {
        let lower = price_to_tick(dec!(95), 60);
        let upper = price_to_tick(dec!(105), 60);

        // Below range - should be negative
        let ctx_below = make_context(dec!(90), lower, upper);
        assert!(ctx_below.range_distance_pct() < Decimal::ZERO);

        // Above range - should be positive
        let ctx_above = make_context(dec!(110), lower, upper);
        assert!(ctx_above.range_distance_pct() > Decimal::ZERO);
    }

    #[test]
    fn test_create_strategy_from_config() {
        use flowpilot_core::config::RebalanceStrategyConfig;

        let hold = create_strategy(&RebalanceStrategyConfig::Hold);
        assert_eq!(hold.name(), "hold");

        let rebalance = create_strategy(&RebalanceStrategyConfig::Rebalance);
        assert_eq!(rebalance.name(), "centered");

        let range_shift = create_strategy(&RebalanceStrategyConfig::RangeShift);
        assert_eq!(range_shift.name(), "asymmetric");
    }

    // -- VolatilityAdaptiveStrategy tests --

    #[test]
    fn test_vol_adaptive_low_vol_narrow_range() {
        // Low vol (0.5%) vs target (2%) => multiplier = sqrt(0.25) = 0.5 => clamped to 0.5
        let strategy = VolatilityAdaptiveStrategy::default_params();
        let multiplier = strategy.range_multiplier(Some(dec!(0.005)));
        assert_eq!(multiplier, dec!(0.5)); // clamped at min

        let width = strategy.effective_range_width(Some(dec!(0.005)));
        assert_eq!(width, dec!(5.0)); // 10% * 0.5
    }

    #[test]
    fn test_vol_adaptive_high_vol_wide_range() {
        // High vol (8%) vs target (2%) => multiplier = sqrt(4) = 2.0
        let strategy = VolatilityAdaptiveStrategy::default_params();
        let multiplier = strategy.range_multiplier(Some(dec!(0.08)));
        assert!(multiplier > dec!(1.9) && multiplier < dec!(2.1));

        let width = strategy.effective_range_width(Some(dec!(0.08)));
        // 10% * ~2.0 = ~20%
        assert!(width > dec!(19) && width < dec!(21));
    }

    #[test]
    fn test_vol_adaptive_no_vol_fallback() {
        let strategy = VolatilityAdaptiveStrategy::default_params();

        // None => multiplier = 1.0 => base width
        let multiplier = strategy.range_multiplier(None);
        assert_eq!(multiplier, Decimal::ONE);

        let width = strategy.effective_range_width(None);
        assert_eq!(width, dec!(10)); // base_range_width_pct unchanged
    }

    #[test]
    fn test_vol_adaptive_clamp_min() {
        // Very low vol => multiplier would be < 0.5, gets clamped
        let strategy = VolatilityAdaptiveStrategy::default_params();
        let multiplier = strategy.range_multiplier(Some(dec!(0.001)));
        // sqrt(0.001/0.02) = sqrt(0.05) ~ 0.224, clamped to 0.5
        assert_eq!(multiplier, dec!(0.5));
    }

    #[test]
    fn test_vol_adaptive_clamp_max() {
        // Extremely high vol => multiplier clamped at 3.0
        let strategy = VolatilityAdaptiveStrategy::default_params();
        let multiplier = strategy.range_multiplier(Some(dec!(0.50)));
        // sqrt(0.50/0.02) = sqrt(25) = 5.0, clamped to 3.0
        assert_eq!(multiplier, dec!(3.0));

        let width = strategy.effective_range_width(Some(dec!(0.50)));
        assert_eq!(width, dec!(30)); // 10% * 3.0
    }

    #[test]
    fn test_vol_adaptive_oor_triggers_rebalance() {
        let strategy = VolatilityAdaptiveStrategy::default_params();

        // Position range around 100, price at 80 (way OOR)
        let lower = offset_tick(dec!(100), dec!(-5), 60);
        let upper = offset_tick(dec!(100), dec!(5), 60);
        let ctx = make_context(dec!(80), lower, upper);

        let action = strategy.evaluate(&ctx);
        assert!(matches!(action, RebalanceAction::Rebalance { .. }));
    }

    #[test]
    fn test_vol_adaptive_in_range_holds() {
        let strategy = VolatilityAdaptiveStrategy::default_params();

        // Price at center of a wide range => should hold
        let lower = offset_tick(dec!(100), dec!(-10), 60);
        let upper = offset_tick(dec!(100), dec!(10), 60);
        let ctx = make_context(dec!(100), lower, upper);

        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_vol_adaptive_evaluate_uses_vol_from_context() {
        let strategy = VolatilityAdaptiveStrategy::default_params();

        // Price OOR, context has high vol => wider new range
        let lower = offset_tick(dec!(100), dec!(-5), 60);
        let upper = offset_tick(dec!(100), dec!(5), 60);
        let mut ctx = make_context(dec!(80), lower, upper);
        ctx.realized_vol_24h = Some(dec!(0.08)); // 8% => multiplier ~2

        let action = strategy.evaluate(&ctx);
        match action {
            RebalanceAction::Rebalance {
                new_lower_tick,
                new_upper_tick,
            } => {
                let new_lower_price = tick_to_price(new_lower_tick);
                let new_upper_price = tick_to_price(new_upper_tick);
                let range_pct =
                    (new_upper_price - new_lower_price) / new_lower_price * Decimal::ONE_HUNDRED;
                // With ~2x multiplier on 10% base => ~20% range
                assert!(range_pct > dec!(15), "range should be wide: {range_pct}");
                assert!(
                    range_pct < dec!(25),
                    "range shouldn't be too wide: {range_pct}"
                );
            }
            _ => panic!("expected Rebalance action"),
        }
    }

    #[test]
    fn test_vol_adaptive_zero_vol_treated_as_none() {
        let strategy = VolatilityAdaptiveStrategy::default_params();
        let multiplier = strategy.range_multiplier(Some(Decimal::ZERO));
        assert_eq!(multiplier, Decimal::ONE);
    }

    // -- FeeAwareStrategy tests --

    #[test]
    fn test_fee_aware_profitable_rebalance() {
        // Far out of range, high fees, low gas cost => should rebalance
        let strategy = FeeAwareStrategy::default_params(); // 10% range, 24h breakeven, 5% min

        // Current range is very wide (~40%): ticks for price 100 +/- 20%
        let lower = offset_tick(dec!(100), dec!(-20), 60);
        let upper = offset_tick(dec!(100), dec!(20), 60);
        let mut ctx = make_context(dec!(70), lower, upper); // price far OOR
        ctx.unclaimed_fees_b = dec!(10); // $10 in fees over 1 hour
        ctx.position_age_secs = 3600;
        ctx.estimated_rebalance_cost_usd = dec!(0.50); // cheap rebalance
        ctx.time_out_of_range_secs = 600;

        let action = strategy.evaluate(&ctx);
        assert!(
            matches!(action, RebalanceAction::Rebalance { .. }),
            "expected Rebalance, got {action:?}"
        );
    }

    #[test]
    fn test_fee_aware_hold_breakeven_too_long() {
        // High rebalance cost, low fees => breakeven too long => hold
        let strategy = FeeAwareStrategy::default_params();

        let lower = offset_tick(dec!(100), dec!(-20), 60);
        let upper = offset_tick(dec!(100), dec!(20), 60);
        let mut ctx = make_context(dec!(70), lower, upper);
        ctx.unclaimed_fees_b = dec!(0.01); // tiny fees: $0.01/hr
        ctx.position_age_secs = 3600;
        ctx.estimated_rebalance_cost_usd = dec!(50); // expensive rebalance

        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_fee_aware_hold_in_range_marginal_improvement() {
        // In range, current range barely wider than target => improvement < min_improvement_pct => hold
        // min_improvement_pct = 50%, so current range must be < 15% for improvement < 50%
        // Use 10.4% range (~+/-5.2%) => improvement = (10.4/10 - 1)*100 = 4% < 50%? No, use high threshold.
        let strategy = FeeAwareStrategy::new(dec!(10), dec!(24), dec!(50), dec!(1));

        // Range is ~12% wide => improvement = (12/10 - 1)*100 = 20%, which is < 50% threshold
        let lower = offset_tick(dec!(100), dec!(-6), 60);
        let upper = offset_tick(dec!(100), dec!(6), 60);
        let mut ctx = make_context(dec!(100), lower, upper); // in range
        ctx.unclaimed_fees_b = dec!(10);
        ctx.position_age_secs = 3600;
        ctx.estimated_rebalance_cost_usd = dec!(0.01);

        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_fee_aware_hold_zero_fees_new_position() {
        // Zero fees (new position, but old enough for fee_rate_per_hour to return Some)
        let strategy = FeeAwareStrategy::default_params();

        let lower = offset_tick(dec!(100), dec!(-20), 60);
        let upper = offset_tick(dec!(100), dec!(20), 60);
        let mut ctx = make_context(dec!(70), lower, upper);
        ctx.unclaimed_fees_a = Decimal::ZERO;
        ctx.unclaimed_fees_b = Decimal::ZERO;
        ctx.position_age_secs = 3600;

        let action = strategy.evaluate(&ctx);
        // fee_rate_per_hour returns Some(0), hourly_improvement is 0 => hold
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_fee_aware_hold_position_too_young() {
        // Position younger than 60s => fee_rate_per_hour returns None => hold
        let strategy = FeeAwareStrategy::default_params();

        let lower = offset_tick(dec!(100), dec!(-20), 60);
        let upper = offset_tick(dec!(100), dec!(20), 60);
        let mut ctx = make_context(dec!(70), lower, upper);
        ctx.unclaimed_fees_b = dec!(100);
        ctx.position_age_secs = 30; // too young

        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_fee_aware_hold_proposed_range_wider() {
        // Current range is already tighter than proposed => no improvement => hold
        let strategy = FeeAwareStrategy::new(dec!(20), dec!(24), dec!(5), dec!(1)); // 20% target

        // Current range is ~10% wide (tighter than 20% target)
        let lower = offset_tick(dec!(100), dec!(-5), 60);
        let upper = offset_tick(dec!(100), dec!(5), 60);
        let mut ctx = make_context(dec!(70), lower, upper);
        ctx.unclaimed_fees_b = dec!(10);
        ctx.position_age_secs = 3600;

        let action = strategy.evaluate(&ctx);
        assert_eq!(action, RebalanceAction::Hold);
    }

    #[test]
    fn test_fee_aware_name() {
        let strategy = FeeAwareStrategy::default_params();
        assert_eq!(strategy.name(), "fee_aware");
    }

    #[test]
    fn test_fee_aware_calculate_new_range() {
        let strategy = FeeAwareStrategy::default_params(); // 10% range
        let (lower, upper) = strategy.calculate_new_range(dec!(100), 60);

        let lower_price = tick_to_price(lower);
        let upper_price = tick_to_price(upper);

        // Should be ~95 to ~105
        assert!(lower_price > dec!(94) && lower_price < dec!(96));
        assert!(upper_price > dec!(104) && upper_price < dec!(106));
    }
}
