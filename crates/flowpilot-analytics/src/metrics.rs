//! Performance metrics calculation for trading strategies.
//!
//! Provides Sharpe ratio, Sortino ratio, max drawdown, and other
//! risk-adjusted performance metrics.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use flowpilot_core::types::Trade;

/// Errors that can occur during metrics calculation.
#[derive(Debug, Error)]
pub enum MetricsError {
    #[error("insufficient data points: need at least {required}, have {actual}")]
    InsufficientData { required: usize, actual: usize },
    #[error("invalid time range")]
    InvalidTimeRange,
    #[error("calculation error: {0}")]
    CalculationError(String),
}

/// A snapshot of portfolio equity at a point in time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquitySnapshot {
    /// Timestamp of the snapshot.
    pub timestamp: DateTime<Utc>,
    /// Total portfolio equity value.
    pub equity: Decimal,
    /// Cash/quote currency balance.
    pub cash: Decimal,
    /// Value of open positions.
    pub positions_value: Decimal,
    /// Unrealized P&L.
    pub unrealized_pnl: Decimal,
    /// Cumulative realized P&L.
    pub realized_pnl: Decimal,
}

/// Comprehensive performance metrics for a trading period.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceMetrics {
    /// Annualized return percentage.
    pub annualized_return: Decimal,
    /// Total return percentage.
    pub total_return: Decimal,
    /// Sharpe ratio (risk-adjusted return using total volatility).
    pub sharpe_ratio: Decimal,
    /// Sortino ratio (risk-adjusted return using downside volatility).
    pub sortino_ratio: Decimal,
    /// Calmar ratio (annualized return / max drawdown).
    pub calmar_ratio: Decimal,
    /// Maximum drawdown percentage.
    pub max_drawdown: Decimal,
    /// Maximum drawdown duration in days.
    pub max_drawdown_days: u32,
    /// Annualized volatility percentage.
    pub volatility: Decimal,
    /// Downside deviation (volatility of negative returns only).
    pub downside_deviation: Decimal,
    /// Win rate (profitable trades / total trades).
    pub win_rate: Decimal,
    /// Profit factor (gross profit / gross loss).
    pub profit_factor: Decimal,
    /// Average winning trade P&L.
    pub avg_win: Decimal,
    /// Average losing trade P&L.
    pub avg_loss: Decimal,
    /// Largest winning trade.
    pub largest_win: Decimal,
    /// Largest losing trade.
    pub largest_loss: Decimal,
    /// Total number of trades.
    pub total_trades: u32,
    /// Number of winning trades.
    pub winning_trades: u32,
    /// Number of losing trades.
    pub losing_trades: u32,
    /// Average trade duration in hours.
    pub avg_trade_duration_hours: Decimal,
    /// Expectancy (average P&L per trade).
    pub expectancy: Decimal,
}

impl Default for PerformanceMetrics {
    fn default() -> Self {
        Self {
            annualized_return: Decimal::ZERO,
            total_return: Decimal::ZERO,
            sharpe_ratio: Decimal::ZERO,
            sortino_ratio: Decimal::ZERO,
            calmar_ratio: Decimal::ZERO,
            max_drawdown: Decimal::ZERO,
            max_drawdown_days: 0,
            volatility: Decimal::ZERO,
            downside_deviation: Decimal::ZERO,
            win_rate: Decimal::ZERO,
            profit_factor: Decimal::ZERO,
            avg_win: Decimal::ZERO,
            avg_loss: Decimal::ZERO,
            largest_win: Decimal::ZERO,
            largest_loss: Decimal::ZERO,
            total_trades: 0,
            winning_trades: 0,
            losing_trades: 0,
            avg_trade_duration_hours: Decimal::ZERO,
            expectancy: Decimal::ZERO,
        }
    }
}

/// Calculator for performance metrics.
pub struct MetricsCalculator;

impl MetricsCalculator {
    /// Risk-free rate for Sharpe/Sortino calculations (annualized).
    const RISK_FREE_RATE: f64 = 0.05; // 5%
    /// Trading days per year for annualization.
    const TRADING_DAYS_PER_YEAR: f64 = 365.0;

    /// Calculate comprehensive performance metrics from equity snapshots and trades.
    pub fn calculate(
        snapshots: &[EquitySnapshot],
        trades: &[Trade],
    ) -> Result<PerformanceMetrics, MetricsError> {
        if snapshots.len() < 2 {
            return Err(MetricsError::InsufficientData {
                required: 2,
                actual: snapshots.len(),
            });
        }

        let returns = Self::calculate_returns(snapshots);
        let (max_dd, max_dd_days) = Self::calculate_max_drawdown(snapshots);
        let trade_metrics = Self::calculate_trade_metrics(trades);

        let total_return = Self::calculate_total_return(snapshots);
        let days = Self::calculate_period_days(snapshots);
        let annualized_return = Self::annualize_return(total_return, days);
        let volatility = Self::calculate_volatility(&returns);
        let downside_dev = Self::calculate_downside_deviation(&returns);

        let sharpe = Self::calculate_sharpe_ratio(annualized_return, volatility);
        let sortino = Self::calculate_sortino_ratio(annualized_return, downside_dev);
        let calmar = Self::calculate_calmar_ratio(annualized_return, max_dd);

        Ok(PerformanceMetrics {
            annualized_return,
            total_return,
            sharpe_ratio: sharpe,
            sortino_ratio: sortino,
            calmar_ratio: calmar,
            max_drawdown: max_dd,
            max_drawdown_days: max_dd_days,
            volatility,
            downside_deviation: downside_dev,
            win_rate: trade_metrics.win_rate,
            profit_factor: trade_metrics.profit_factor,
            avg_win: trade_metrics.avg_win,
            avg_loss: trade_metrics.avg_loss,
            largest_win: trade_metrics.largest_win,
            largest_loss: trade_metrics.largest_loss,
            total_trades: trade_metrics.total_trades,
            winning_trades: trade_metrics.winning_trades,
            losing_trades: trade_metrics.losing_trades,
            avg_trade_duration_hours: trade_metrics.avg_duration_hours,
            expectancy: trade_metrics.expectancy,
        })
    }

    /// Calculate period returns from equity snapshots.
    fn calculate_returns(snapshots: &[EquitySnapshot]) -> Vec<f64> {
        snapshots
            .windows(2)
            .filter_map(|w| {
                let prev = w[0].equity.to_f64()?;
                let curr = w[1].equity.to_f64()?;
                if prev <= 0.0 {
                    return None;
                }
                Some((curr - prev) / prev)
            })
            .collect()
    }

    /// Calculate total return percentage.
    fn calculate_total_return(snapshots: &[EquitySnapshot]) -> Decimal {
        if snapshots.is_empty() {
            return Decimal::ZERO;
        }

        let first = snapshots.first().unwrap().equity;
        let last = snapshots.last().unwrap().equity;

        if first.is_zero() {
            return Decimal::ZERO;
        }

        (last - first) / first * Decimal::ONE_HUNDRED
    }

    /// Calculate the number of days in the period.
    fn calculate_period_days(snapshots: &[EquitySnapshot]) -> f64 {
        if snapshots.len() < 2 {
            return 1.0;
        }

        let first = snapshots.first().unwrap().timestamp;
        let last = snapshots.last().unwrap().timestamp;
        let days = (last - first).num_days() as f64;
        days.max(1.0)
    }

    /// Annualize a return given the period in days.
    fn annualize_return(total_return: Decimal, days: f64) -> Decimal {
        if days <= 0.0 {
            return Decimal::ZERO;
        }

        let return_decimal = total_return.to_f64().unwrap_or(0.0) / 100.0;
        let annualized = (1.0 + return_decimal).powf(Self::TRADING_DAYS_PER_YEAR / days) - 1.0;

        Decimal::from_f64_retain(annualized * 100.0).unwrap_or(Decimal::ZERO)
    }

    /// Calculate annualized volatility.
    fn calculate_volatility(returns: &[f64]) -> Decimal {
        if returns.len() < 2 {
            return Decimal::ZERO;
        }

        let mean = returns.iter().sum::<f64>() / returns.len() as f64;
        let variance =
            returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (returns.len() - 1) as f64;
        let daily_vol = variance.sqrt();
        let annualized_vol = daily_vol * Self::TRADING_DAYS_PER_YEAR.sqrt();

        Decimal::from_f64_retain(annualized_vol * 100.0).unwrap_or(Decimal::ZERO)
    }

    /// Calculate downside deviation (volatility of negative returns).
    fn calculate_downside_deviation(returns: &[f64]) -> Decimal {
        let negative_returns: Vec<f64> = returns.iter().copied().filter(|&r| r < 0.0).collect();

        if negative_returns.len() < 2 {
            return Decimal::ZERO;
        }

        let variance = negative_returns.iter().map(|r| r.powi(2)).sum::<f64>()
            / (negative_returns.len() - 1) as f64;
        let daily_dd = variance.sqrt();
        let annualized_dd = daily_dd * Self::TRADING_DAYS_PER_YEAR.sqrt();

        Decimal::from_f64_retain(annualized_dd * 100.0).unwrap_or(Decimal::ZERO)
    }

    /// Calculate maximum drawdown and duration.
    fn calculate_max_drawdown(snapshots: &[EquitySnapshot]) -> (Decimal, u32) {
        if snapshots.is_empty() {
            return (Decimal::ZERO, 0);
        }

        let mut peak = snapshots[0].equity;
        let mut max_dd = Decimal::ZERO;
        let mut peak_time = snapshots[0].timestamp;
        let mut max_dd_days: u32 = 0;

        for snapshot in snapshots {
            if snapshot.equity > peak {
                peak = snapshot.equity;
                peak_time = snapshot.timestamp;
            }

            if peak > Decimal::ZERO {
                let dd = (peak - snapshot.equity) / peak * Decimal::ONE_HUNDRED;
                if dd > max_dd {
                    max_dd = dd;
                    max_dd_days = (snapshot.timestamp - peak_time).num_days().max(0) as u32;
                }
            }
        }

        (max_dd, max_dd_days)
    }

    /// Calculate Sharpe ratio.
    fn calculate_sharpe_ratio(annualized_return: Decimal, volatility: Decimal) -> Decimal {
        if volatility.is_zero() {
            return Decimal::ZERO;
        }

        let excess_return =
            annualized_return - Decimal::from_f64_retain(Self::RISK_FREE_RATE * 100.0).unwrap();
        excess_return / volatility
    }

    /// Calculate Sortino ratio.
    fn calculate_sortino_ratio(annualized_return: Decimal, downside_dev: Decimal) -> Decimal {
        if downside_dev.is_zero() {
            return Decimal::ZERO;
        }

        let excess_return =
            annualized_return - Decimal::from_f64_retain(Self::RISK_FREE_RATE * 100.0).unwrap();
        excess_return / downside_dev
    }

    /// Calculate Calmar ratio.
    fn calculate_calmar_ratio(annualized_return: Decimal, max_drawdown: Decimal) -> Decimal {
        if max_drawdown.is_zero() {
            return Decimal::ZERO;
        }

        annualized_return / max_drawdown
    }

    /// Calculate trade-based metrics.
    fn calculate_trade_metrics(trades: &[Trade]) -> TradeMetrics {
        if trades.is_empty() {
            return TradeMetrics::default();
        }

        let mut gross_profit = Decimal::ZERO;
        let mut gross_loss = Decimal::ZERO;
        let mut winning_trades = 0u32;
        let mut losing_trades = 0u32;
        let mut largest_win = Decimal::ZERO;
        let mut largest_loss = Decimal::ZERO;
        let mut total_win_pnl = Decimal::ZERO;
        let mut total_loss_pnl = Decimal::ZERO;

        // Group trades by order to calculate P&L
        // For simplicity, we estimate P&L as notional for sells minus notional for buys
        // A more accurate implementation would match buys and sells

        for trade in trades {
            let pnl = trade.notional() - trade.fee;
            let is_profit = pnl > Decimal::ZERO;

            if is_profit {
                gross_profit += pnl;
                total_win_pnl += pnl;
                winning_trades += 1;
                if pnl > largest_win {
                    largest_win = pnl;
                }
            } else {
                gross_loss += pnl.abs();
                total_loss_pnl += pnl.abs();
                losing_trades += 1;
                if pnl.abs() > largest_loss {
                    largest_loss = pnl.abs();
                }
            }
        }

        let total_trades = trades.len() as u32;
        let win_rate = if total_trades > 0 {
            Decimal::from(winning_trades) / Decimal::from(total_trades) * Decimal::ONE_HUNDRED
        } else {
            Decimal::ZERO
        };

        let profit_factor = if gross_loss > Decimal::ZERO {
            gross_profit / gross_loss
        } else if gross_profit > Decimal::ZERO {
            Decimal::from(100) // Arbitrary large number
        } else {
            Decimal::ZERO
        };

        let avg_win = if winning_trades > 0 {
            total_win_pnl / Decimal::from(winning_trades)
        } else {
            Decimal::ZERO
        };

        let avg_loss = if losing_trades > 0 {
            total_loss_pnl / Decimal::from(losing_trades)
        } else {
            Decimal::ZERO
        };

        let expectancy = if total_trades > 0 {
            (gross_profit - gross_loss) / Decimal::from(total_trades)
        } else {
            Decimal::ZERO
        };

        TradeMetrics {
            total_trades,
            winning_trades,
            losing_trades,
            win_rate,
            profit_factor,
            avg_win,
            avg_loss,
            largest_win,
            largest_loss,
            expectancy,
            avg_duration_hours: Decimal::ZERO, // Would need entry/exit timestamps
        }
    }
}

/// Internal struct for trade-based metrics.
#[derive(Debug, Default)]
struct TradeMetrics {
    total_trades: u32,
    winning_trades: u32,
    losing_trades: u32,
    win_rate: Decimal,
    profit_factor: Decimal,
    avg_win: Decimal,
    avg_loss: Decimal,
    largest_win: Decimal,
    largest_loss: Decimal,
    expectancy: Decimal,
    avg_duration_hours: Decimal,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use flowpilot_core::types::{OrderSide, TradePair};
    use rust_decimal_macros::dec;

    fn make_snapshot(days_ago: i64, equity: Decimal) -> EquitySnapshot {
        EquitySnapshot {
            timestamp: Utc::now() - Duration::days(days_ago),
            equity,
            cash: equity,
            positions_value: Decimal::ZERO,
            unrealized_pnl: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
        }
    }

    fn make_trade(id: &str, price: Decimal, quantity: Decimal, side: OrderSide) -> Trade {
        Trade {
            id: id.into(),
            order_id: "o1".into(),
            pair: TradePair::new("SOL", "USDT"),
            side,
            price,
            quantity,
            fee: dec!(0.1),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "test".into(),
        }
    }

    #[test]
    fn test_total_return() {
        let snapshots = vec![
            make_snapshot(10, dec!(1000)),
            make_snapshot(5, dec!(1100)),
            make_snapshot(0, dec!(1200)),
        ];

        let metrics = MetricsCalculator::calculate(&snapshots, &[]).unwrap();
        assert_eq!(metrics.total_return, dec!(20)); // 20% return
    }

    #[test]
    fn test_max_drawdown() {
        let snapshots = vec![
            make_snapshot(30, dec!(1000)),
            make_snapshot(20, dec!(1200)), // peak
            make_snapshot(10, dec!(900)),  // trough (25% dd from 1200)
            make_snapshot(0, dec!(1100)),
        ];

        let metrics = MetricsCalculator::calculate(&snapshots, &[]).unwrap();
        assert_eq!(metrics.max_drawdown, dec!(25)); // 25% drawdown
    }

    #[test]
    fn test_insufficient_data() {
        let snapshots = vec![make_snapshot(0, dec!(1000))];

        let result = MetricsCalculator::calculate(&snapshots, &[]);
        assert!(matches!(result, Err(MetricsError::InsufficientData { .. })));
    }

    #[test]
    fn test_trade_metrics() {
        let trades = vec![
            make_trade("t1", dec!(100), dec!(10), OrderSide::Buy),
            make_trade("t2", dec!(150), dec!(10), OrderSide::Sell),
        ];

        let snapshots = vec![make_snapshot(10, dec!(1000)), make_snapshot(0, dec!(1100))];

        let metrics = MetricsCalculator::calculate(&snapshots, &trades).unwrap();
        assert_eq!(metrics.total_trades, 2);
    }

    #[test]
    fn test_zero_equity_handling() {
        let snapshots = vec![make_snapshot(10, dec!(0)), make_snapshot(0, dec!(1000))];

        let metrics = MetricsCalculator::calculate(&snapshots, &[]).unwrap();
        // Should not panic, returns should handle zero division
        assert_eq!(metrics.total_return, Decimal::ZERO);
    }

    #[test]
    fn test_negative_returns() {
        let snapshots = vec![
            make_snapshot(10, dec!(1000)),
            make_snapshot(5, dec!(900)),
            make_snapshot(0, dec!(800)),
        ];

        let metrics = MetricsCalculator::calculate(&snapshots, &[]).unwrap();
        assert!(metrics.total_return < Decimal::ZERO);
        assert!(metrics.max_drawdown > Decimal::ZERO);
    }
}
