//! Backtest result types and performance metrics.
//!
//! Provides unified result structures for all strategy backtests,
//! including equity curves, drawdown analysis, and risk-adjusted metrics.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A point on the equity curve.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquityPoint {
    pub timestamp: DateTime<Utc>,
    pub equity: Decimal,
    pub realized_pnl: Decimal,
    pub unrealized_pnl: Decimal,
    pub drawdown_pct: Decimal,
}

/// Strategy-specific metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StrategyMetrics {
    Grid(GridMetrics),
    Arb(ArbMetrics),
    Lp(LpMetrics),
}

/// Grid strategy specific metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridMetrics {
    pub total_round_trips: u32,
    pub total_buy_fills: u32,
    pub total_sell_fills: u32,
    pub avg_profit_per_trip: Decimal,
    pub max_concurrent_positions: u32,
    pub time_in_market_pct: Decimal,
}

/// Arbitrage strategy specific metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbMetrics {
    pub opportunities_found: u32,
    pub opportunities_executed: u32,
    pub bundles_submitted: u32,
    pub bundles_included: u32,
    pub total_tips_paid: Decimal,
    pub avg_profit_per_arb: Decimal,
    pub inclusion_rate: Decimal,
}

/// LP strategy specific metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpMetrics {
    pub total_fees_earned: Decimal,
    pub impermanent_loss: Decimal,
    pub net_lp_return: Decimal,
    pub rebalances_performed: u32,
    pub time_in_range_pct: Decimal,
    pub avg_liquidity_utilization: Decimal,
    pub il_vs_hodl_pct: Decimal,
}

/// Unified backtest result for all strategies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacktestResult {
    // Core metrics
    pub total_pnl: Decimal,
    pub total_return_pct: Decimal,
    pub initial_capital: Decimal,
    pub final_capital: Decimal,

    // Risk metrics
    pub max_drawdown_pct: Decimal,
    pub max_drawdown_value: Decimal,
    pub sharpe_ratio: Decimal,
    pub sortino_ratio: Decimal,
    pub calmar_ratio: Decimal,

    // Trade statistics
    pub total_trades: u32,
    pub winning_trades: u32,
    pub losing_trades: u32,
    pub win_rate: Decimal,
    pub profit_factor: Decimal,
    pub avg_trade_pnl: Decimal,
    pub largest_win: Decimal,
    pub largest_loss: Decimal,

    // Fees and costs
    pub total_fees: Decimal,
    pub total_slippage: Decimal,

    // Time metrics
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub duration_days: Decimal,

    // Equity curve
    pub equity_curve: Vec<EquityPoint>,

    // Strategy-specific metrics
    pub strategy_metrics: StrategyMetrics,

    // Additional metadata
    pub metadata: HashMap<String, String>,
}

impl BacktestResult {
    /// Create a new BacktestResult builder.
    pub fn builder(initial_capital: Decimal) -> BacktestResultBuilder {
        BacktestResultBuilder::new(initial_capital)
    }

    /// Get annualized return.
    pub fn annualized_return(&self) -> Decimal {
        if self.duration_days <= Decimal::ZERO {
            return Decimal::ZERO;
        }

        let years = self.duration_days / dec!(365);
        if years <= Decimal::ZERO {
            return self.total_return_pct;
        }

        // (1 + return)^(1/years) - 1
        // Use approximation for small returns
        self.total_return_pct / years
    }

    /// Check if backtest was profitable.
    pub fn is_profitable(&self) -> bool {
        self.total_pnl > Decimal::ZERO
    }

    /// Get the average daily return.
    pub fn avg_daily_return(&self) -> Decimal {
        if self.duration_days <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        self.total_return_pct / self.duration_days
    }

    /// Get net return after fees.
    pub fn net_return(&self) -> Decimal {
        self.total_pnl - self.total_fees - self.total_slippage
    }
}

/// Builder for constructing BacktestResult.
pub struct BacktestResultBuilder {
    initial_capital: Decimal,
    final_capital: Decimal,
    total_pnl: Decimal,
    total_fees: Decimal,
    total_slippage: Decimal,
    trades: Vec<TradeRecord>,
    equity_points: Vec<EquityPoint>,
    start_time: Option<DateTime<Utc>>,
    end_time: Option<DateTime<Utc>>,
    strategy_metrics: Option<StrategyMetrics>,
    metadata: HashMap<String, String>,
}

/// Internal trade record for statistics calculation.
struct TradeRecord {
    pnl: Decimal,
    #[allow(dead_code)]
    timestamp: DateTime<Utc>,
}

impl BacktestResultBuilder {
    pub fn new(initial_capital: Decimal) -> Self {
        Self {
            initial_capital,
            final_capital: initial_capital,
            total_pnl: Decimal::ZERO,
            total_fees: Decimal::ZERO,
            total_slippage: Decimal::ZERO,
            trades: Vec::new(),
            equity_points: Vec::new(),
            start_time: None,
            end_time: None,
            strategy_metrics: None,
            metadata: HashMap::new(),
        }
    }

    pub fn final_capital(mut self, capital: Decimal) -> Self {
        self.final_capital = capital;
        self
    }

    pub fn total_pnl(mut self, pnl: Decimal) -> Self {
        self.total_pnl = pnl;
        self
    }

    pub fn total_fees(mut self, fees: Decimal) -> Self {
        self.total_fees = fees;
        self
    }

    pub fn total_slippage(mut self, slippage: Decimal) -> Self {
        self.total_slippage = slippage;
        self
    }

    pub fn add_trade(mut self, pnl: Decimal, timestamp: DateTime<Utc>) -> Self {
        self.trades.push(TradeRecord { pnl, timestamp });
        self
    }

    pub fn add_equity_point(mut self, point: EquityPoint) -> Self {
        self.equity_points.push(point);
        self
    }

    pub fn equity_curve(mut self, points: Vec<EquityPoint>) -> Self {
        self.equity_points = points;
        self
    }

    pub fn time_range(mut self, start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        self.start_time = Some(start);
        self.end_time = Some(end);
        self
    }

    pub fn strategy_metrics(mut self, metrics: StrategyMetrics) -> Self {
        self.strategy_metrics = Some(metrics);
        self
    }

    pub fn metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    pub fn build(self) -> BacktestResult {
        let total_trades = self.trades.len() as u32;
        let winning_trades = self.trades.iter().filter(|t| t.pnl > Decimal::ZERO).count() as u32;
        let losing_trades = self.trades.iter().filter(|t| t.pnl < Decimal::ZERO).count() as u32;

        let win_rate = if total_trades > 0 {
            Decimal::from(winning_trades) / Decimal::from(total_trades) * dec!(100)
        } else {
            Decimal::ZERO
        };

        let total_wins: Decimal = self
            .trades
            .iter()
            .filter(|t| t.pnl > Decimal::ZERO)
            .map(|t| t.pnl)
            .sum();
        let total_losses: Decimal = self
            .trades
            .iter()
            .filter(|t| t.pnl < Decimal::ZERO)
            .map(|t| t.pnl.abs())
            .sum();

        let profit_factor = if total_losses > Decimal::ZERO {
            total_wins / total_losses
        } else if total_wins > Decimal::ZERO {
            dec!(999) // Infinite profit factor capped
        } else {
            Decimal::ZERO
        };

        let avg_trade_pnl = if total_trades > 0 {
            self.total_pnl / Decimal::from(total_trades)
        } else {
            Decimal::ZERO
        };

        let largest_win = self
            .trades
            .iter()
            .map(|t| t.pnl)
            .filter(|p| *p > Decimal::ZERO)
            .max()
            .unwrap_or(Decimal::ZERO);

        let largest_loss = self
            .trades
            .iter()
            .map(|t| t.pnl)
            .filter(|p| *p < Decimal::ZERO)
            .min()
            .unwrap_or(Decimal::ZERO);

        // Calculate drawdown from equity curve
        let (max_drawdown_pct, max_drawdown_value) = calculate_max_drawdown(&self.equity_points);

        // Calculate return
        let total_return_pct = if self.initial_capital > Decimal::ZERO {
            (self.final_capital - self.initial_capital) / self.initial_capital * dec!(100)
        } else {
            Decimal::ZERO
        };

        // Calculate Sharpe, Sortino, Calmar
        let daily_returns = calculate_daily_returns(&self.equity_points);
        let sharpe_ratio = calculate_sharpe_ratio(&daily_returns);
        let sortino_ratio = calculate_sortino_ratio(&daily_returns);
        let calmar_ratio = if max_drawdown_pct > Decimal::ZERO {
            total_return_pct / max_drawdown_pct
        } else {
            Decimal::ZERO
        };

        let start_time = self.start_time.unwrap_or_else(Utc::now);
        let end_time = self.end_time.unwrap_or_else(Utc::now);
        let duration_secs = (end_time - start_time).num_seconds();
        let duration_days = Decimal::from(duration_secs) / dec!(86400);

        let strategy_metrics =
            self.strategy_metrics
                .unwrap_or(StrategyMetrics::Grid(GridMetrics {
                    total_round_trips: 0,
                    total_buy_fills: 0,
                    total_sell_fills: 0,
                    avg_profit_per_trip: Decimal::ZERO,
                    max_concurrent_positions: 0,
                    time_in_market_pct: Decimal::ZERO,
                }));

        BacktestResult {
            total_pnl: self.total_pnl,
            total_return_pct,
            initial_capital: self.initial_capital,
            final_capital: self.final_capital,
            max_drawdown_pct,
            max_drawdown_value,
            sharpe_ratio,
            sortino_ratio,
            calmar_ratio,
            total_trades,
            winning_trades,
            losing_trades,
            win_rate,
            profit_factor,
            avg_trade_pnl,
            largest_win,
            largest_loss,
            total_fees: self.total_fees,
            total_slippage: self.total_slippage,
            start_time,
            end_time,
            duration_days,
            equity_curve: self.equity_points,
            strategy_metrics,
            metadata: self.metadata,
        }
    }
}

/// Calculate maximum drawdown from equity curve.
fn calculate_max_drawdown(equity: &[EquityPoint]) -> (Decimal, Decimal) {
    if equity.is_empty() {
        return (Decimal::ZERO, Decimal::ZERO);
    }

    let mut peak = equity[0].equity;
    let mut max_dd_pct = Decimal::ZERO;
    let mut max_dd_value = Decimal::ZERO;

    for point in equity {
        if point.equity > peak {
            peak = point.equity;
        }

        if peak > Decimal::ZERO {
            let dd_value = peak - point.equity;
            let dd_pct = dd_value / peak * dec!(100);

            if dd_pct > max_dd_pct {
                max_dd_pct = dd_pct;
                max_dd_value = dd_value;
            }
        }
    }

    (max_dd_pct, max_dd_value)
}

/// Calculate daily returns from equity curve.
fn calculate_daily_returns(equity: &[EquityPoint]) -> Vec<Decimal> {
    if equity.len() < 2 {
        return vec![];
    }

    let mut returns = Vec::with_capacity(equity.len() - 1);
    let mut prev_equity = equity[0].equity;

    for point in equity.iter().skip(1) {
        if prev_equity > Decimal::ZERO {
            let daily_return = (point.equity - prev_equity) / prev_equity;
            returns.push(daily_return);
        }
        prev_equity = point.equity;
    }

    returns
}

/// Calculate Sharpe ratio (assuming 0% risk-free rate).
fn calculate_sharpe_ratio(returns: &[Decimal]) -> Decimal {
    if returns.is_empty() {
        return Decimal::ZERO;
    }

    let n = Decimal::from(returns.len() as u32);
    let mean: Decimal = returns.iter().sum::<Decimal>() / n;

    let variance: Decimal = returns
        .iter()
        .map(|r| (r - mean) * (r - mean))
        .sum::<Decimal>()
        / n;

    if variance <= Decimal::ZERO {
        return Decimal::ZERO;
    }

    // Approximate sqrt using Newton's method
    let std_dev = decimal_sqrt(variance);

    if std_dev <= Decimal::ZERO {
        return Decimal::ZERO;
    }

    // Annualize: Sharpe * sqrt(252)
    let annualization = decimal_sqrt(dec!(252));
    mean / std_dev * annualization
}

/// Calculate Sortino ratio (downside deviation only).
fn calculate_sortino_ratio(returns: &[Decimal]) -> Decimal {
    if returns.is_empty() {
        return Decimal::ZERO;
    }

    let n = Decimal::from(returns.len() as u32);
    let mean: Decimal = returns.iter().sum::<Decimal>() / n;

    // Downside deviation: only negative returns
    let downside_variance: Decimal = returns
        .iter()
        .filter(|r| **r < Decimal::ZERO)
        .map(|r| r * r)
        .sum::<Decimal>()
        / n;

    if downside_variance <= Decimal::ZERO {
        return if mean > Decimal::ZERO {
            dec!(999) // Very high Sortino (no downside)
        } else {
            Decimal::ZERO
        };
    }

    let downside_dev = decimal_sqrt(downside_variance);

    if downside_dev <= Decimal::ZERO {
        return Decimal::ZERO;
    }

    let annualization = decimal_sqrt(dec!(252));
    mean / downside_dev * annualization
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_equity_curve() -> Vec<EquityPoint> {
        let base_time = Utc::now();
        vec![
            EquityPoint {
                timestamp: base_time,
                equity: dec!(10000),
                realized_pnl: Decimal::ZERO,
                unrealized_pnl: Decimal::ZERO,
                drawdown_pct: Decimal::ZERO,
            },
            EquityPoint {
                timestamp: base_time,
                equity: dec!(10500),
                realized_pnl: dec!(500),
                unrealized_pnl: Decimal::ZERO,
                drawdown_pct: Decimal::ZERO,
            },
            EquityPoint {
                timestamp: base_time,
                equity: dec!(10200),
                realized_pnl: dec!(200),
                unrealized_pnl: Decimal::ZERO,
                drawdown_pct: dec!(2.86),
            },
            EquityPoint {
                timestamp: base_time,
                equity: dec!(11000),
                realized_pnl: dec!(1000),
                unrealized_pnl: Decimal::ZERO,
                drawdown_pct: Decimal::ZERO,
            },
        ]
    }

    #[test]
    fn test_builder_basic() {
        let result = BacktestResult::builder(dec!(10000))
            .final_capital(dec!(11000))
            .total_pnl(dec!(1000))
            .build();

        assert_eq!(result.initial_capital, dec!(10000));
        assert_eq!(result.final_capital, dec!(11000));
        assert_eq!(result.total_pnl, dec!(1000));
        assert_eq!(result.total_return_pct, dec!(10));
    }

    #[test]
    fn test_win_rate() {
        let now = Utc::now();
        let result = BacktestResult::builder(dec!(10000))
            .add_trade(dec!(100), now)
            .add_trade(dec!(50), now)
            .add_trade(dec!(-30), now)
            .add_trade(dec!(80), now)
            .build();

        assert_eq!(result.total_trades, 4);
        assert_eq!(result.winning_trades, 3);
        assert_eq!(result.losing_trades, 1);
        assert_eq!(result.win_rate, dec!(75));
    }

    #[test]
    fn test_profit_factor() {
        let now = Utc::now();
        let result = BacktestResult::builder(dec!(10000))
            .add_trade(dec!(200), now) // win
            .add_trade(dec!(-100), now) // loss
            .total_pnl(dec!(100))
            .build();

        assert_eq!(result.profit_factor, dec!(2));
    }

    #[test]
    fn test_max_drawdown() {
        let equity = sample_equity_curve();
        let (dd_pct, _dd_value) = calculate_max_drawdown(&equity);

        // Peak was 10500, dropped to 10200 = 2.857% drawdown
        assert!(dd_pct > dec!(2) && dd_pct < dec!(3));
    }

    #[test]
    fn test_sharpe_ratio_positive() {
        let returns = vec![
            dec!(0.01),
            dec!(0.02),
            dec!(-0.005),
            dec!(0.015),
            dec!(0.01),
        ];
        let sharpe = calculate_sharpe_ratio(&returns);

        // Positive returns should give positive Sharpe
        assert!(sharpe > Decimal::ZERO);
    }

    #[test]
    fn test_sortino_ratio() {
        let returns = vec![dec!(0.02), dec!(0.03), dec!(-0.01), dec!(0.02)];
        let sortino = calculate_sortino_ratio(&returns);

        // Mostly positive returns should give high Sortino
        assert!(sortino > Decimal::ZERO);
    }

    #[test]
    fn test_decimal_sqrt() {
        let sqrt_4 = decimal_sqrt(dec!(4));
        assert!((sqrt_4 - dec!(2)).abs() < dec!(0.0001));

        let sqrt_2 = decimal_sqrt(dec!(2));
        assert!((sqrt_2 - dec!(1.41421)).abs() < dec!(0.001));
    }

    #[test]
    fn test_is_profitable() {
        let profitable = BacktestResult::builder(dec!(10000))
            .total_pnl(dec!(100))
            .build();
        assert!(profitable.is_profitable());

        let losing = BacktestResult::builder(dec!(10000))
            .total_pnl(dec!(-100))
            .build();
        assert!(!losing.is_profitable());
    }

    #[test]
    fn test_metadata() {
        let result = BacktestResult::builder(dec!(10000))
            .metadata("strategy", "grid")
            .metadata("pair", "BTC/USDT")
            .build();

        assert_eq!(result.metadata.get("strategy"), Some(&"grid".to_string()));
        assert_eq!(result.metadata.get("pair"), Some(&"BTC/USDT".to_string()));
    }

    #[test]
    fn test_grid_metrics() {
        let metrics = GridMetrics {
            total_round_trips: 50,
            total_buy_fills: 100,
            total_sell_fills: 50,
            avg_profit_per_trip: dec!(10),
            max_concurrent_positions: 5,
            time_in_market_pct: dec!(80),
        };

        let result = BacktestResult::builder(dec!(10000))
            .strategy_metrics(StrategyMetrics::Grid(metrics))
            .build();

        if let StrategyMetrics::Grid(g) = result.strategy_metrics {
            assert_eq!(g.total_round_trips, 50);
        } else {
            panic!("Expected Grid metrics");
        }
    }

    #[test]
    fn test_empty_equity_curve() {
        let (dd_pct, dd_value) = calculate_max_drawdown(&[]);
        assert_eq!(dd_pct, Decimal::ZERO);
        assert_eq!(dd_value, Decimal::ZERO);
    }

    #[test]
    fn test_daily_returns_calculation() {
        let equity = sample_equity_curve();
        let returns = calculate_daily_returns(&equity);

        assert_eq!(returns.len(), 3);
        // First return: (10500 - 10000) / 10000 = 0.05
        assert_eq!(returns[0], dec!(0.05));
    }
}
