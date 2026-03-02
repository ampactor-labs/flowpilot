//! Grid strategy backtester.
//!
//! Simulates grid trading over historical price data, tracking buy/sell fills,
//! round trips, and P&L.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use std::collections::BTreeMap;
use tracing::{debug, info};

use flowpilot_core::config::{GridConfig, GridType};

use crate::config::BacktestConfig;
use crate::data_source::HistoricalTick;
use crate::result::{BacktestResult, EquityPoint, GridMetrics, StrategyMetrics};

/// State of a grid level during backtest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LevelState {
    Empty,
    WaitingToBuy,
    Holding,
    WaitingToSell,
}

/// A grid level for backtest simulation.
#[derive(Debug, Clone)]
struct BacktestLevel {
    price: Decimal,
    quantity: Decimal,
    state: LevelState,
    buy_fill_price: Option<Decimal>,
}

impl BacktestLevel {
    fn new(price: Decimal, quantity: Decimal) -> Self {
        Self {
            price,
            quantity,
            state: LevelState::Empty,
            buy_fill_price: None,
        }
    }

    fn place_buy(&mut self) {
        self.state = LevelState::WaitingToBuy;
    }

    fn buy_filled(&mut self, fill_price: Decimal) {
        self.state = LevelState::Holding;
        self.buy_fill_price = Some(fill_price);
    }

    fn place_sell(&mut self) {
        self.state = LevelState::WaitingToSell;
    }

    fn sell_filled(&mut self) {
        self.state = LevelState::Empty;
        self.buy_fill_price = None;
    }
}

/// Grid backtester that simulates grid trading on historical data.
pub struct GridBacktester {
    config: GridConfig,
    backtest_config: BacktestConfig,
    levels: BTreeMap<u32, BacktestLevel>,
    total_realized_pnl: Decimal,
    total_round_trips: u32,
    total_buy_fills: u32,
    total_sell_fills: u32,
    total_fees: Decimal,
    max_concurrent_positions: u32,
    ticks_in_market: u32,
    total_ticks: u32,
    equity_curve: Vec<EquityPoint>,
    trades: Vec<(Decimal, DateTime<Utc>)>,
}

impl GridBacktester {
    /// Create a new grid backtester.
    pub fn new(config: GridConfig, backtest_config: BacktestConfig) -> Self {
        Self {
            config,
            backtest_config,
            levels: BTreeMap::new(),
            total_realized_pnl: Decimal::ZERO,
            total_round_trips: 0,
            total_buy_fills: 0,
            total_sell_fills: 0,
            total_fees: Decimal::ZERO,
            max_concurrent_positions: 0,
            ticks_in_market: 0,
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

        // Initialize grid levels
        self.init_levels();

        let initial_price = ticks[0].price;
        self.place_initial_orders(initial_price);

        // Process each tick
        for tick in ticks {
            self.process_tick(tick);
        }

        // Build result
        let final_price = ticks.last().unwrap().price;
        self.build_result(
            ticks[0].timestamp,
            ticks.last().unwrap().timestamp,
            final_price,
        )
    }

    /// Initialize grid levels based on config.
    fn init_levels(&mut self) {
        let prices = match self.config.grid_type {
            GridType::Arithmetic => self.calculate_arithmetic_prices(),
            GridType::Geometric => self.calculate_geometric_prices(),
        };

        if prices.is_empty() {
            return;
        }

        let avg_price: Decimal =
            prices.iter().sum::<Decimal>() / Decimal::from(prices.len() as u32);
        let quantity_per_level = if avg_price.is_zero() || self.config.grid_count == 0 {
            Decimal::ZERO
        } else {
            self.config.total_investment_usd / Decimal::from(self.config.grid_count) / avg_price
        };

        self.levels.clear();
        for (i, price) in prices.into_iter().enumerate() {
            self.levels
                .insert(i as u32, BacktestLevel::new(price, quantity_per_level));
        }
    }

    fn calculate_arithmetic_prices(&self) -> Vec<Decimal> {
        let count = self.config.grid_count;
        if count == 0 {
            return vec![];
        }
        let step = (self.config.upper_price - self.config.lower_price) / Decimal::from(count);
        (0..=count)
            .map(|i| self.config.lower_price + step * Decimal::from(i))
            .collect()
    }

    fn calculate_geometric_prices(&self) -> Vec<Decimal> {
        let count = self.config.grid_count;
        if count == 0 || self.config.lower_price.is_zero() {
            return vec![];
        }

        let lower_f = decimal_to_f64(self.config.lower_price);
        let upper_f = decimal_to_f64(self.config.upper_price);

        if lower_f <= 0.0 || upper_f <= 0.0 {
            return vec![];
        }

        let ratio = (upper_f / lower_f).powf(1.0 / count as f64);

        (0..=count)
            .map(|i| {
                let price_f = lower_f * ratio.powi(i as i32);
                Decimal::try_from(price_f).unwrap_or(self.config.lower_price)
            })
            .collect()
    }

    /// Place initial buy orders below the starting price.
    fn place_initial_orders(&mut self, initial_price: Decimal) {
        for level in self.levels.values_mut() {
            if level.price < initial_price {
                level.place_buy();
            }
        }
    }

    /// Process a single price tick.
    fn process_tick(&mut self, tick: &HistoricalTick) {
        let price = tick.price;
        self.total_ticks += 1;

        // Check buy fills
        let buy_candidates: Vec<u32> = self
            .levels
            .iter()
            .filter(|(_, l)| l.state == LevelState::WaitingToBuy && price <= l.price)
            .map(|(idx, _)| *idx)
            .collect();

        for idx in buy_candidates {
            self.execute_buy(idx, price, tick.timestamp);
        }

        // Check sell fills
        let sell_candidates: Vec<(u32, Decimal)> = self
            .levels
            .iter()
            .filter(|(_, l)| l.state == LevelState::WaitingToSell)
            .filter_map(|(idx, l)| {
                let sell_price = self.compute_sell_price(l.price);
                if price >= sell_price {
                    Some((*idx, sell_price))
                } else {
                    None
                }
            })
            .collect();

        for (idx, sell_price) in sell_candidates {
            self.execute_sell(idx, sell_price, tick.timestamp);
        }

        // Track concurrent positions
        let positions = self
            .levels
            .values()
            .filter(|l| l.state == LevelState::Holding || l.state == LevelState::WaitingToSell)
            .count() as u32;

        if positions > self.max_concurrent_positions {
            self.max_concurrent_positions = positions;
        }

        if positions > 0 {
            self.ticks_in_market += 1;
        }

        // Record equity point periodically
        if self.total_ticks.is_multiple_of(100) || self.total_ticks == 1 {
            self.record_equity_point(tick.timestamp, price);
        }
    }

    fn execute_buy(&mut self, idx: u32, price: Decimal, timestamp: DateTime<Utc>) {
        if let Some(level) = self.levels.get_mut(&idx) {
            // Apply slippage (unfavorable for buys = higher price)
            let fill_price = price * (Decimal::ONE + self.backtest_config.slippage_multiplier());
            let fee = level.quantity * fill_price * self.backtest_config.fee_multiplier();

            level.buy_filled(fill_price);
            level.place_sell();

            self.total_buy_fills += 1;
            self.total_fees += fee;

            debug!(
                level = idx,
                price = %fill_price,
                fee = %fee,
                "buy filled"
            );

            // Record negative cost as "trade"
            let cost = -(level.quantity * fill_price + fee);
            self.trades.push((cost, timestamp));
        }
    }

    fn execute_sell(&mut self, idx: u32, price: Decimal, timestamp: DateTime<Utc>) {
        if let Some(level) = self.levels.get_mut(&idx) {
            // Apply slippage (unfavorable for sells = lower price)
            let fill_price = price * (Decimal::ONE - self.backtest_config.slippage_multiplier());
            let fee = level.quantity * fill_price * self.backtest_config.fee_multiplier();

            let buy_price = level.buy_fill_price.unwrap_or(level.price);
            let gross_profit = (fill_price - buy_price) * level.quantity;
            let net_profit = gross_profit - fee;

            level.sell_filled();
            level.place_buy(); // Reset for next cycle

            self.total_sell_fills += 1;
            self.total_round_trips += 1;
            self.total_realized_pnl += net_profit;
            self.total_fees += fee;

            debug!(
                level = idx,
                buy_price = %buy_price,
                sell_price = %fill_price,
                profit = %net_profit,
                "sell filled, round trip complete"
            );

            // Record profit as trade
            self.trades.push((net_profit, timestamp));
        }
    }

    fn compute_sell_price(&self, buy_price: Decimal) -> Decimal {
        match self.config.grid_type {
            GridType::Arithmetic => {
                let step = (self.config.upper_price - self.config.lower_price)
                    / Decimal::from(self.config.grid_count);
                buy_price + step
            }
            GridType::Geometric => {
                let lower_f = decimal_to_f64(self.config.lower_price);
                let upper_f = decimal_to_f64(self.config.upper_price);
                let ratio = (upper_f / lower_f).powf(1.0 / self.config.grid_count as f64);
                let sell_f = decimal_to_f64(buy_price) * ratio;
                Decimal::try_from(sell_f).unwrap_or(buy_price)
            }
        }
    }

    fn record_equity_point(&mut self, timestamp: DateTime<Utc>, current_price: Decimal) {
        let unrealized: Decimal = self
            .levels
            .values()
            .filter(|l| l.state == LevelState::Holding || l.state == LevelState::WaitingToSell)
            .filter_map(|l| l.buy_fill_price.map(|bp| (current_price - bp) * l.quantity))
            .sum();

        let equity = self.backtest_config.initial_capital + self.total_realized_pnl + unrealized;

        // Calculate drawdown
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
            realized_pnl: self.total_realized_pnl,
            unrealized_pnl: unrealized,
            drawdown_pct,
        });
    }

    fn build_result(
        &self,
        start_time: DateTime<Utc>,
        end_time: DateTime<Utc>,
        final_price: Decimal,
    ) -> BacktestResult {
        // Calculate final holdings value
        let holdings_value: Decimal = self
            .levels
            .values()
            .filter(|l| l.state == LevelState::Holding || l.state == LevelState::WaitingToSell)
            .map(|l| l.quantity * final_price)
            .sum();

        let final_capital =
            self.backtest_config.initial_capital + self.total_realized_pnl + holdings_value
                - self.total_fees;

        let avg_profit_per_trip = if self.total_round_trips > 0 {
            self.total_realized_pnl / Decimal::from(self.total_round_trips)
        } else {
            Decimal::ZERO
        };

        let time_in_market_pct = if self.total_ticks > 0 {
            Decimal::from(self.ticks_in_market) / Decimal::from(self.total_ticks) * dec!(100)
        } else {
            Decimal::ZERO
        };

        let grid_metrics = GridMetrics {
            total_round_trips: self.total_round_trips,
            total_buy_fills: self.total_buy_fills,
            total_sell_fills: self.total_sell_fills,
            avg_profit_per_trip,
            max_concurrent_positions: self.max_concurrent_positions,
            time_in_market_pct,
        };

        info!(
            total_pnl = %self.total_realized_pnl,
            round_trips = self.total_round_trips,
            buy_fills = self.total_buy_fills,
            sell_fills = self.total_sell_fills,
            fees = %self.total_fees,
            "grid backtest complete"
        );

        let mut builder = BacktestResult::builder(self.backtest_config.initial_capital)
            .final_capital(final_capital)
            .total_pnl(self.total_realized_pnl)
            .total_fees(self.total_fees)
            .equity_curve(self.equity_curve.clone())
            .time_range(start_time, end_time)
            .strategy_metrics(StrategyMetrics::Grid(grid_metrics))
            .metadata("strategy", "grid")
            .metadata("pair", &self.config.pair)
            .metadata("grid_count", self.config.grid_count.to_string());

        for (pnl, ts) in &self.trades {
            builder = builder.add_trade(*pnl, *ts);
        }

        builder.build()
    }

    fn empty_result(&self) -> BacktestResult {
        BacktestResult::builder(self.backtest_config.initial_capital)
            .final_capital(self.backtest_config.initial_capital)
            .total_pnl(Decimal::ZERO)
            .strategy_metrics(StrategyMetrics::Grid(GridMetrics {
                total_round_trips: 0,
                total_buy_fills: 0,
                total_sell_fills: 0,
                avg_profit_per_trip: Decimal::ZERO,
                max_concurrent_positions: 0,
                time_in_market_pct: Decimal::ZERO,
            }))
            .build()
    }
}

fn decimal_to_f64(d: Decimal) -> f64 {
    use std::str::FromStr;
    f64::from_str(&d.to_string()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BacktestConfig;

    fn make_config() -> GridConfig {
        GridConfig {
            enabled: true,
            pair: "BTC/USDT".into(),
            upper_price: dec!(200),
            lower_price: dec!(100),
            grid_count: 5,
            grid_type: GridType::Arithmetic,
            total_investment_usd: dec!(1000),
            take_profit_price: None,
            stop_loss_price: None,
        }
    }

    fn make_backtest_config(grid: GridConfig) -> BacktestConfig {
        BacktestConfig::grid(grid, dec!(10000))
            .with_fee_bps(dec!(10))
            .with_slippage_bps(dec!(5))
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
    fn test_backtest_empty_prices() {
        let grid_config = make_config();
        let backtest_config = make_backtest_config(grid_config.clone());
        let mut backtester = GridBacktester::new(grid_config, backtest_config);

        let result = backtester.run(&[]);
        assert_eq!(result.total_pnl, Decimal::ZERO);
        assert_eq!(result.total_trades, 0);
    }

    #[test]
    fn test_backtest_flat_price() {
        let grid_config = make_config();
        let backtest_config = make_backtest_config(grid_config.clone());
        let mut backtester = GridBacktester::new(grid_config, backtest_config);

        let ticks = make_ticks(&[dec!(150), dec!(150), dec!(150)]);
        let result = backtester.run(&ticks);

        // Price stays flat at 150, no fills
        if let StrategyMetrics::Grid(metrics) = result.strategy_metrics {
            assert_eq!(metrics.total_round_trips, 0);
        }
    }

    #[test]
    fn test_backtest_oscillating_price() {
        let grid_config = make_config();
        let backtest_config = make_backtest_config(grid_config.clone());
        let mut backtester = GridBacktester::new(grid_config, backtest_config);

        // Grid levels: 100, 120, 140, 160, 180, 200
        // Start at 150, drop to 100, rise to 200
        let mut price_values = vec![dec!(150)];
        for p in [dec!(140), dec!(120), dec!(100)] {
            price_values.push(p);
        }
        for p in [dec!(140), dec!(160), dec!(180), dec!(200)] {
            price_values.push(p);
        }

        let ticks = make_ticks(&price_values);
        let result = backtester.run(&ticks);

        if let StrategyMetrics::Grid(metrics) = result.strategy_metrics {
            assert!(metrics.total_buy_fills > 0);
            assert!(metrics.total_sell_fills > 0);
        }
    }

    #[test]
    fn test_backtest_single_round_trip() {
        let config = GridConfig {
            enabled: true,
            pair: "BTC/USDT".into(),
            upper_price: dec!(110),
            lower_price: dec!(100),
            grid_count: 1,
            grid_type: GridType::Arithmetic,
            total_investment_usd: dec!(100),
            take_profit_price: None,
            stop_loss_price: None,
        };
        let backtest_config = BacktestConfig::grid(config.clone(), dec!(1000))
            .with_fee_bps(Decimal::ZERO)
            .with_slippage_bps(Decimal::ZERO);

        let mut backtester = GridBacktester::new(config, backtest_config);

        // Start above, drop to buy level, rise to sell level
        let ticks = make_ticks(&[dec!(105), dec!(100), dec!(110)]);
        let result = backtester.run(&ticks);

        if let StrategyMetrics::Grid(metrics) = result.strategy_metrics {
            assert_eq!(metrics.total_buy_fills, 1);
            assert_eq!(metrics.total_sell_fills, 1);
            assert_eq!(metrics.total_round_trips, 1);
        }

        // With no fees/slippage, should have profit
        assert!(result.total_pnl > Decimal::ZERO);
    }

    #[test]
    fn test_levels_initialization() {
        let grid_config = make_config();
        let backtest_config = make_backtest_config(grid_config.clone());
        let mut backtester = GridBacktester::new(grid_config, backtest_config);

        backtester.init_levels();

        // 5 intervals => 6 levels
        assert_eq!(backtester.levels.len(), 6);

        let prices: Vec<_> = backtester.levels.values().map(|l| l.price).collect();
        assert_eq!(prices[0], dec!(100));
        assert_eq!(prices[5], dec!(200));
    }

    #[test]
    fn test_geometric_grid() {
        let config = GridConfig {
            enabled: true,
            pair: "BTC/USDT".into(),
            upper_price: dec!(400),
            lower_price: dec!(100),
            grid_count: 2,
            grid_type: GridType::Geometric,
            total_investment_usd: dec!(1000),
            take_profit_price: None,
            stop_loss_price: None,
        };
        let backtest_config = make_backtest_config(config.clone());
        let mut backtester = GridBacktester::new(config, backtest_config);

        backtester.init_levels();

        // ratio = (400/100)^(1/2) = 2
        // levels: 100, 200, 400
        assert_eq!(backtester.levels.len(), 3);

        let prices: Vec<_> = backtester.levels.values().map(|l| l.price).collect();
        assert!((prices[0] - dec!(100)).abs() < dec!(0.01));
        assert!((prices[1] - dec!(200)).abs() < dec!(0.01));
        assert!((prices[2] - dec!(400)).abs() < dec!(0.01));
    }

    #[test]
    fn test_max_concurrent_positions() {
        let grid_config = make_config();
        let backtest_config = make_backtest_config(grid_config.clone());
        let mut backtester = GridBacktester::new(grid_config, backtest_config);

        // Start high, drop through all buy levels
        let ticks = make_ticks(&[
            dec!(200),
            dec!(180),
            dec!(160),
            dec!(140),
            dec!(120),
            dec!(100),
        ]);
        let result = backtester.run(&ticks);

        if let StrategyMetrics::Grid(metrics) = result.strategy_metrics {
            // Should have accumulated positions as price dropped
            assert!(metrics.max_concurrent_positions > 0);
        }
    }
}
