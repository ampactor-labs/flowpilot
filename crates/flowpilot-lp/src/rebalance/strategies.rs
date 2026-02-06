use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::tick_math::{offset_tick, price_to_tick, tick_to_price};

/// Context providing current market and position state for rebalance decisions.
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
}

impl RebalanceContext {
    /// Check if the current price is within the position's active range.
    pub fn is_in_range(&self) -> bool {
        let current_tick = price_to_tick(self.current_price, self.tick_spacing);
        current_tick >= self.position_lower_tick && current_tick <= self.position_upper_tick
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
}
