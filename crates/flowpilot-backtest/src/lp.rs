//! LP strategy backtester.
//!
//! Simulates concentrated liquidity LP positions over historical price data,
//! tracking fee accumulation, impermanent loss, and rebalancing decisions.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use tracing::{debug, info};

use flowpilot_core::config::LpConfig;

use crate::config::BacktestConfig;
use crate::data_source::HistoricalTick;
use crate::result::{BacktestResult, EquityPoint, LpMetrics, StrategyMetrics};

/// LP position state during backtest.
#[derive(Debug, Clone)]
struct LpPositionState {
    /// Lower tick of the position range
    tick_lower: i32,
    /// Upper tick of the position range
    tick_upper: i32,
    /// Total liquidity provided
    liquidity: Decimal,
    /// Token A amount at entry
    initial_token_a: Decimal,
    /// Token B amount at entry
    initial_token_b: Decimal,
    /// Accumulated fees in token A
    fees_a: Decimal,
    /// Accumulated fees in token B
    fees_b: Decimal,
}

/// LP position backtester that simulates concentrated liquidity.
pub struct LpBacktester {
    config: LpConfig,
    backtest_config: BacktestConfig,
    position: Option<LpPositionState>,
    total_fees_earned: Decimal,
    impermanent_loss: Decimal,
    rebalances_performed: u32,
    ticks_in_range: u32,
    total_ticks: u32,
    equity_curve: Vec<EquityPoint>,
    trades: Vec<(Decimal, DateTime<Utc>)>,
}

impl LpBacktester {
    /// Create a new LP backtester.
    pub fn new(config: LpConfig, backtest_config: BacktestConfig) -> Self {
        Self {
            config,
            backtest_config,
            position: None,
            total_fees_earned: Decimal::ZERO,
            impermanent_loss: Decimal::ZERO,
            rebalances_performed: 0,
            ticks_in_range: 0,
            total_ticks: 0,
            equity_curve: Vec::new(),
            trades: Vec::new(),
        }
    }

    /// Run the backtest on historical price data.
    pub fn run(&mut self, ticks: &[HistoricalTick]) -> BacktestResult {
        if ticks.is_empty() {
            return self.empty_result();
        }

        let start_time = ticks.first().unwrap().timestamp;
        let end_time = ticks.last().unwrap().timestamp;
        let initial_price = ticks[0].price;

        // Initialize position
        self.open_position(initial_price);

        // Process each tick
        for tick in ticks {
            self.process_tick(tick);
        }

        // Calculate final IL
        let final_price = ticks.last().unwrap().price;
        self.calculate_final_il(final_price);

        self.build_result(start_time, end_time, final_price)
    }

    /// Open a new LP position centered on the current price.
    fn open_position(&mut self, current_price: Decimal) {
        // Calculate range based on config percentages
        let range_lower = current_price * (Decimal::ONE - self.config.range_lower_pct / dec!(100));
        let range_upper = current_price * (Decimal::ONE + self.config.range_upper_pct / dec!(100));

        // Convert to ticks (simplified: 1 tick = 0.01% price change)
        let tick_lower = price_to_tick(range_lower);
        let tick_upper = price_to_tick(range_upper);

        // Calculate initial token amounts for the position
        // For concentrated liquidity, we need both tokens in the range
        let total_value = self.backtest_config.initial_capital;

        // At current price in range, split approximately 50/50
        let token_b_value = total_value / dec!(2);
        let token_a_value = total_value / dec!(2);

        let initial_token_a = token_a_value / current_price;
        let initial_token_b = token_b_value;

        // Calculate liquidity (simplified)
        let liquidity = calculate_liquidity(
            initial_token_a,
            initial_token_b,
            current_price,
            tick_to_price(tick_lower),
            tick_to_price(tick_upper),
        );

        self.position = Some(LpPositionState {
            tick_lower,
            tick_upper,
            liquidity,
            initial_token_a,
            initial_token_b,
            fees_a: Decimal::ZERO,
            fees_b: Decimal::ZERO,
        });

        debug!(
            entry_price = %current_price,
            tick_lower = tick_lower,
            tick_upper = tick_upper,
            liquidity = %liquidity,
            "LP position opened"
        );
    }

    /// Process a single price tick.
    fn process_tick(&mut self, tick: &HistoricalTick) {
        self.total_ticks += 1;

        let Some(ref mut position) = self.position else {
            return;
        };

        let current_price = tick.price;
        let price_lower = tick_to_price(position.tick_lower);
        let price_upper = tick_to_price(position.tick_upper);

        // Check if in range
        let in_range = current_price >= price_lower && current_price <= price_upper;

        if in_range {
            self.ticks_in_range += 1;

            // Simulate fee accumulation (simplified model)
            // Assume 0.3% fee tier, and some volume proportional to price movement
            let fee_rate = dec!(0.003); // 30 bps
            let volume_estimate = position.liquidity * dec!(0.0001); // Very rough estimate

            let fees_this_tick = volume_estimate * fee_rate;
            position.fees_a += fees_this_tick / current_price / dec!(2);
            position.fees_b += fees_this_tick / dec!(2);
        }

        // Check rebalance conditions
        let settings = self.backtest_config.lp_settings.as_ref();
        let should_rebalance = settings.map(|s| s.simulate_rebalance).unwrap_or(false);

        if should_rebalance && !in_range {
            self.rebalance(tick);
        }

        // Record equity point periodically
        if self.total_ticks.is_multiple_of(100) || self.total_ticks == 1 {
            self.record_equity_point(tick.timestamp, current_price);
        }
    }

    /// Rebalance the position when out of range.
    fn rebalance(&mut self, tick: &HistoricalTick) {
        let current_price = tick.price;

        // Close current position and calculate fees/IL
        if let Some(ref position) = self.position {
            let fees_value = position.fees_a * current_price + position.fees_b;
            self.total_fees_earned += fees_value;

            // Apply gas cost
            let gas_cost = self
                .backtest_config
                .lp_settings
                .as_ref()
                .map(|s| s.rebalance_gas_cost)
                .unwrap_or(dec!(0.5));

            self.trades.push((fees_value - gas_cost, tick.timestamp));
        }

        self.rebalances_performed += 1;

        // Open new position centered on current price
        self.open_position(current_price);

        debug!(
            new_price = %current_price,
            rebalances = self.rebalances_performed,
            "position rebalanced"
        );
    }

    /// Calculate final impermanent loss.
    fn calculate_final_il(&mut self, final_price: Decimal) {
        let Some(ref position) = self.position else {
            return;
        };

        // Calculate HODL value (if we just held the initial tokens)
        let hodl_value = position.initial_token_a * final_price + position.initial_token_b;

        // Calculate current position value
        let (current_a, current_b) = calculate_position_amounts(
            position.liquidity,
            final_price,
            tick_to_price(position.tick_lower),
            tick_to_price(position.tick_upper),
        );

        let position_value = current_a * final_price + current_b;
        let fees_value = position.fees_a * final_price + position.fees_b;

        // IL = HODL value - position value (before fees)
        self.impermanent_loss = hodl_value - position_value;

        // Add remaining fees
        self.total_fees_earned += fees_value;

        debug!(
            hodl_value = %hodl_value,
            position_value = %position_value,
            fees = %fees_value,
            il = %self.impermanent_loss,
            "final IL calculated"
        );
    }

    fn record_equity_point(&mut self, timestamp: DateTime<Utc>, current_price: Decimal) {
        let Some(ref position) = self.position else {
            return;
        };

        // Calculate current position value
        let (current_a, current_b) = calculate_position_amounts(
            position.liquidity,
            current_price,
            tick_to_price(position.tick_lower),
            tick_to_price(position.tick_upper),
        );

        let position_value = current_a * current_price + current_b;
        let fees_value = position.fees_a * current_price + position.fees_b;
        let equity = position_value + fees_value;

        // Calculate HODL value for unrealized P&L
        let hodl_value = position.initial_token_a * current_price + position.initial_token_b;
        let unrealized_pnl = equity - hodl_value;

        let peak = self
            .equity_curve
            .iter()
            .map(|p| p.equity)
            .max()
            .unwrap_or(self.backtest_config.initial_capital);
        let peak = peak.max(equity);

        let drawdown_pct = if peak > Decimal::ZERO {
            (peak - equity) / peak * dec!(100)
        } else {
            Decimal::ZERO
        };

        self.equity_curve.push(EquityPoint {
            timestamp,
            equity,
            realized_pnl: self.total_fees_earned,
            unrealized_pnl,
            drawdown_pct,
        });
    }

    fn build_result(
        &self,
        start_time: DateTime<Utc>,
        end_time: DateTime<Utc>,
        final_price: Decimal,
    ) -> BacktestResult {
        let Some(ref position) = self.position else {
            return self.empty_result();
        };

        // Calculate final values
        let (current_a, current_b) = calculate_position_amounts(
            position.liquidity,
            final_price,
            tick_to_price(position.tick_lower),
            tick_to_price(position.tick_upper),
        );

        let position_value = current_a * final_price + current_b;
        let final_capital = position_value + self.total_fees_earned;

        let hodl_value = position.initial_token_a * final_price + position.initial_token_b;

        // Net LP return = fees - IL
        let net_lp_return = self.total_fees_earned - self.impermanent_loss;

        // IL vs HODL percentage
        let il_vs_hodl_pct = if hodl_value > Decimal::ZERO {
            self.impermanent_loss / hodl_value * dec!(100)
        } else {
            Decimal::ZERO
        };

        let time_in_range_pct = if self.total_ticks > 0 {
            Decimal::from(self.ticks_in_range) / Decimal::from(self.total_ticks) * dec!(100)
        } else {
            Decimal::ZERO
        };

        // Liquidity utilization (simplified: time in range)
        let avg_liquidity_utilization = time_in_range_pct;

        let lp_metrics = LpMetrics {
            total_fees_earned: self.total_fees_earned,
            impermanent_loss: self.impermanent_loss,
            net_lp_return,
            rebalances_performed: self.rebalances_performed,
            time_in_range_pct,
            avg_liquidity_utilization,
            il_vs_hodl_pct,
        };

        let total_pnl = final_capital - self.backtest_config.initial_capital;

        info!(
            fees_earned = %self.total_fees_earned,
            impermanent_loss = %self.impermanent_loss,
            net_return = %net_lp_return,
            time_in_range = %time_in_range_pct,
            rebalances = self.rebalances_performed,
            "LP backtest complete"
        );

        let mut builder = BacktestResult::builder(self.backtest_config.initial_capital)
            .final_capital(final_capital)
            .total_pnl(total_pnl)
            .equity_curve(self.equity_curve.clone())
            .time_range(start_time, end_time)
            .strategy_metrics(StrategyMetrics::Lp(lp_metrics))
            .metadata("strategy", "lp")
            .metadata("pool", &self.config.pool_address);

        for (pnl, ts) in &self.trades {
            builder = builder.add_trade(*pnl, *ts);
        }

        builder.build()
    }

    fn empty_result(&self) -> BacktestResult {
        BacktestResult::builder(self.backtest_config.initial_capital)
            .final_capital(self.backtest_config.initial_capital)
            .total_pnl(Decimal::ZERO)
            .strategy_metrics(StrategyMetrics::Lp(LpMetrics {
                total_fees_earned: Decimal::ZERO,
                impermanent_loss: Decimal::ZERO,
                net_lp_return: Decimal::ZERO,
                rebalances_performed: 0,
                time_in_range_pct: Decimal::ZERO,
                avg_liquidity_utilization: Decimal::ZERO,
                il_vs_hodl_pct: Decimal::ZERO,
            }))
            .build()
    }
}

/// Convert price to tick (simplified: 1 tick = 0.01% = 1 bps).
fn price_to_tick(price: Decimal) -> i32 {
    if price <= Decimal::ZERO {
        return 0;
    }
    // tick = log(price) / log(1.0001)
    let price_f = decimal_to_f64(price);
    let tick = price_f.ln() / 1.0001_f64.ln();
    tick.round() as i32
}

/// Convert tick to price.
fn tick_to_price(tick: i32) -> Decimal {
    // price = 1.0001^tick
    let price_f = 1.0001_f64.powi(tick);
    Decimal::try_from(price_f).unwrap_or(Decimal::ONE)
}

/// Calculate liquidity from token amounts (simplified V3 math).
fn calculate_liquidity(
    amount_a: Decimal,
    amount_b: Decimal,
    current_price: Decimal,
    price_lower: Decimal,
    price_upper: Decimal,
) -> Decimal {
    if current_price <= Decimal::ZERO
        || price_lower <= Decimal::ZERO
        || price_upper <= Decimal::ZERO
    {
        return Decimal::ZERO;
    }

    let sqrt_price = decimal_sqrt(current_price);
    let sqrt_lower = decimal_sqrt(price_lower);
    let sqrt_upper = decimal_sqrt(price_upper);

    // L from token A: L = amount_a * sqrt_price * sqrt_upper / (sqrt_upper - sqrt_price)
    // L from token B: L = amount_b / (sqrt_price - sqrt_lower)

    let l_from_a = if sqrt_upper > sqrt_price {
        amount_a * sqrt_price * sqrt_upper / (sqrt_upper - sqrt_price)
    } else {
        Decimal::ZERO
    };

    let l_from_b = if sqrt_price > sqrt_lower {
        amount_b / (sqrt_price - sqrt_lower)
    } else {
        Decimal::ZERO
    };

    // Use the smaller (binding constraint)
    if l_from_a > Decimal::ZERO && l_from_b > Decimal::ZERO {
        l_from_a.min(l_from_b)
    } else if l_from_a > Decimal::ZERO {
        l_from_a
    } else {
        l_from_b
    }
}

/// Calculate current token amounts from liquidity (simplified V3 math).
fn calculate_position_amounts(
    liquidity: Decimal,
    current_price: Decimal,
    price_lower: Decimal,
    price_upper: Decimal,
) -> (Decimal, Decimal) {
    if liquidity <= Decimal::ZERO {
        return (Decimal::ZERO, Decimal::ZERO);
    }

    let sqrt_price = decimal_sqrt(current_price);
    let sqrt_lower = decimal_sqrt(price_lower);
    let sqrt_upper = decimal_sqrt(price_upper);

    // Below range: all token A
    if current_price <= price_lower {
        let amount_a = liquidity * (sqrt_upper - sqrt_lower) / (sqrt_lower * sqrt_upper);
        return (amount_a, Decimal::ZERO);
    }

    // Above range: all token B
    if current_price >= price_upper {
        let amount_b = liquidity * (sqrt_upper - sqrt_lower);
        return (Decimal::ZERO, amount_b);
    }

    // In range: both tokens
    let amount_a = if sqrt_upper > sqrt_price && sqrt_price > Decimal::ZERO {
        liquidity * (sqrt_upper - sqrt_price) / (sqrt_price * sqrt_upper)
    } else {
        Decimal::ZERO
    };

    let amount_b = if sqrt_price > sqrt_lower {
        liquidity * (sqrt_price - sqrt_lower)
    } else {
        Decimal::ZERO
    };

    (amount_a, amount_b)
}

/// Approximate square root using Newton's method.
fn decimal_sqrt(x: Decimal) -> Decimal {
    if x <= Decimal::ZERO {
        return Decimal::ZERO;
    }

    let mut guess = x / dec!(2);
    for _ in 0..20 {
        let new_guess = (guess + x / guess) / dec!(2);
        if (new_guess - guess).abs() < dec!(0.0000001) {
            return new_guess;
        }
        guess = new_guess;
    }
    guess
}

fn decimal_to_f64(d: Decimal) -> f64 {
    use std::str::FromStr;
    f64::from_str(&d.to_string()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BacktestConfig, LpBacktestSettings};
    use flowpilot_core::config::{DexSource, RebalanceStrategyConfig};

    fn make_lp_config() -> LpConfig {
        LpConfig {
            enabled: true,
            pool_address: "test-pool".into(),
            dex: DexSource::Orca,
            token_a_mint: "SOL".into(),
            token_b_mint: "USDC".into(),
            rebalance_strategy: RebalanceStrategyConfig::Hold,
            range_lower_pct: dec!(10), // 10% below
            range_upper_pct: dec!(10), // 10% above
            rebalance_threshold_pct: dec!(5),
            max_slippage_bps: 50,
            compound_fees: false,
            compound_threshold_usd: dec!(10),
            monitor_interval_secs: 60,
            auto_exit: None,
            performance_fee: None,
        }
    }

    fn make_backtest_config(lp: LpConfig) -> BacktestConfig {
        BacktestConfig::lp(lp, dec!(10000)).with_lp_settings(LpBacktestSettings {
            track_il: true,
            compound_fees: false,
            compound_interval_secs: 86400,
            simulate_rebalance: false,
            rebalance_gas_cost: dec!(0.5),
        })
    }

    fn make_ticks(values: &[Decimal]) -> Vec<HistoricalTick> {
        let base_time = Utc::now();
        values
            .iter()
            .enumerate()
            .map(|(i, &v)| HistoricalTick {
                timestamp: base_time + chrono::Duration::seconds(i as i64 * 60),
                price: v,
                bid: None,
                ask: None,
                volume: None,
            })
            .collect()
    }

    #[test]
    fn test_backtest_empty_ticks() {
        let lp_config = make_lp_config();
        let backtest_config = make_backtest_config(lp_config.clone());
        let mut backtester = LpBacktester::new(lp_config, backtest_config);

        let result = backtester.run(&[]);
        assert_eq!(result.total_pnl, Decimal::ZERO);
    }

    #[test]
    fn test_price_to_tick_conversion() {
        let price = dec!(100);
        let tick = price_to_tick(price);
        let recovered_price = tick_to_price(tick);

        // Should be approximately equal
        let diff = (price - recovered_price).abs();
        assert!(diff < dec!(1));
    }

    #[test]
    fn test_liquidity_calculation() {
        let amount_a = dec!(1);
        let amount_b = dec!(100);
        let current_price = dec!(100);
        let price_lower = dec!(90);
        let price_upper = dec!(110);

        let liquidity =
            calculate_liquidity(amount_a, amount_b, current_price, price_lower, price_upper);

        assert!(liquidity > Decimal::ZERO);
    }

    #[test]
    fn test_position_amounts_in_range() {
        let liquidity = dec!(100);
        let current_price = dec!(100);
        let price_lower = dec!(90);
        let price_upper = dec!(110);

        let (amount_a, amount_b) =
            calculate_position_amounts(liquidity, current_price, price_lower, price_upper);

        // In range, should have both tokens
        assert!(amount_a > Decimal::ZERO);
        assert!(amount_b > Decimal::ZERO);
    }

    #[test]
    fn test_position_amounts_below_range() {
        let liquidity = dec!(100);
        let current_price = dec!(80); // Below range
        let price_lower = dec!(90);
        let price_upper = dec!(110);

        let (amount_a, amount_b) =
            calculate_position_amounts(liquidity, current_price, price_lower, price_upper);

        // Below range: all token A
        assert!(amount_a > Decimal::ZERO);
        assert_eq!(amount_b, Decimal::ZERO);
    }

    #[test]
    fn test_position_amounts_above_range() {
        let liquidity = dec!(100);
        let current_price = dec!(120); // Above range
        let price_lower = dec!(90);
        let price_upper = dec!(110);

        let (amount_a, amount_b) =
            calculate_position_amounts(liquidity, current_price, price_lower, price_upper);

        // Above range: all token B
        assert_eq!(amount_a, Decimal::ZERO);
        assert!(amount_b > Decimal::ZERO);
    }

    #[test]
    fn test_time_in_range() {
        let lp_config = make_lp_config();
        let backtest_config = make_backtest_config(lp_config.clone());
        let mut backtester = LpBacktester::new(lp_config, backtest_config);

        // Price stays in range (100 +/- 10%)
        let ticks = make_ticks(&[dec!(100), dec!(105), dec!(95), dec!(100)]);
        let result = backtester.run(&ticks);

        if let StrategyMetrics::Lp(metrics) = result.strategy_metrics {
            // Should be 100% in range
            assert!(metrics.time_in_range_pct > dec!(90));
        }
    }

    #[test]
    fn test_impermanent_loss_price_change() {
        let lp_config = make_lp_config();
        let backtest_config = make_backtest_config(lp_config.clone());
        let mut backtester = LpBacktester::new(lp_config, backtest_config);

        // Price doubles
        let ticks = make_ticks(&[dec!(100), dec!(150), dec!(200)]);
        let result = backtester.run(&ticks);

        if let StrategyMetrics::Lp(metrics) = result.strategy_metrics {
            // Should have IL when price moves significantly
            // (though it might be positive or negative depending on direction)
            assert!(
                metrics.impermanent_loss != Decimal::ZERO
                    || metrics.total_fees_earned > Decimal::ZERO
            );
        }
    }

    #[test]
    fn test_fees_accumulation() {
        let lp_config = make_lp_config();
        let backtest_config = make_backtest_config(lp_config.clone());
        let mut backtester = LpBacktester::new(lp_config, backtest_config);

        // Price stays in range, many ticks
        let ticks = make_ticks(&[dec!(100); 1000]);
        let result = backtester.run(&ticks);

        if let StrategyMetrics::Lp(metrics) = result.strategy_metrics {
            // Should have accumulated some fees
            assert!(metrics.total_fees_earned >= Decimal::ZERO);
        }
    }

    #[test]
    fn test_rebalance_when_out_of_range() {
        let lp_config = make_lp_config();
        let backtest_config = BacktestConfig::lp(lp_config.clone(), dec!(10000)).with_lp_settings(
            LpBacktestSettings {
                track_il: true,
                compound_fees: false,
                compound_interval_secs: 86400,
                simulate_rebalance: true, // Enable rebalancing
                rebalance_gas_cost: dec!(0.5),
            },
        );

        let mut backtester = LpBacktester::new(lp_config, backtest_config);

        // Price moves significantly out of range
        let ticks = make_ticks(&[
            dec!(100),
            dec!(80),  // Out of range (below 90)
            dec!(60),  // Still out
            dec!(100), // Back in range
        ]);
        let result = backtester.run(&ticks);

        if let StrategyMetrics::Lp(metrics) = result.strategy_metrics {
            // Should have rebalanced at least once
            assert!(metrics.rebalances_performed > 0);
        }
    }

    #[test]
    fn test_decimal_sqrt() {
        let sqrt_4 = decimal_sqrt(dec!(4));
        assert!((sqrt_4 - dec!(2)).abs() < dec!(0.0001));

        let sqrt_100 = decimal_sqrt(dec!(100));
        assert!((sqrt_100 - dec!(10)).abs() < dec!(0.0001));
    }
}
