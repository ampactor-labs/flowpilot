//! Arbitrage strategy backtester.
//!
//! Simulates DEX arbitrage over historical price data, including Jito bundle
//! simulation for realistic inclusion modeling.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use tracing::{debug, info};

use flowpilot_core::config::ArbConfig;

use crate::config::BacktestConfig;
use crate::data_source::DexQuote;
use crate::jito_sim::{JitoBundleSimulator, JitoSimConfig};
use crate::result::{ArbMetrics, BacktestResult, EquityPoint, StrategyMetrics};

/// A detected arbitrage opportunity during backtest.
#[derive(Debug, Clone)]
pub struct BacktestArbOpportunity {
    pub timestamp: DateTime<Utc>,
    pub buy_dex: String,
    pub sell_dex: String,
    pub buy_price: Decimal,
    pub sell_price: Decimal,
    pub spread_bps: Decimal,
    pub amount: Decimal,
    pub expected_profit: Decimal,
}

/// Arbitrage backtester that simulates arb execution on historical DEX quotes.
pub struct ArbBacktester {
    config: ArbConfig,
    backtest_config: BacktestConfig,
    jito_sim: JitoBundleSimulator,
    opportunities_found: u32,
    opportunities_executed: u32,
    bundles_submitted: u32,
    bundles_included: u32,
    total_realized_pnl: Decimal,
    total_tips_paid: Decimal,
    total_fees: Decimal,
    equity_curve: Vec<EquityPoint>,
    trades: Vec<(Decimal, DateTime<Utc>)>,
}

impl ArbBacktester {
    /// Create a new arbitrage backtester.
    pub fn new(config: ArbConfig, backtest_config: BacktestConfig) -> Self {
        let jito_config = backtest_config
            .jito_config
            .as_ref()
            .map(|c| JitoSimConfig {
                base_inclusion_rate: c.inclusion_rate,
                high_confidence_tip_lamports: c.base_tip_lamports * 10,
                congestion_factor: 0.3,
                deterministic: c.deterministic,
                seed: c.seed,
            })
            .unwrap_or_default();

        Self {
            config,
            backtest_config,
            jito_sim: JitoBundleSimulator::new(jito_config),
            opportunities_found: 0,
            opportunities_executed: 0,
            bundles_submitted: 0,
            bundles_included: 0,
            total_realized_pnl: Decimal::ZERO,
            total_tips_paid: Decimal::ZERO,
            total_fees: Decimal::ZERO,
            equity_curve: Vec::new(),
            trades: Vec::new(),
        }
    }

    /// Run the backtest on historical DEX quotes.
    ///
    /// Expects quotes to be sorted by timestamp and grouped by time slice.
    /// Each time slice should contain quotes from multiple DEXes for comparison.
    pub fn run(&mut self, quotes: &[DexQuote]) -> BacktestResult {
        if quotes.is_empty() {
            return self.empty_result();
        }

        let start_time = quotes.first().unwrap().timestamp;
        let end_time = quotes.last().unwrap().timestamp;

        // Group quotes by timestamp for opportunity detection
        let time_slices = Self::group_by_timestamp(quotes);

        for (timestamp, slice_quotes) in time_slices {
            self.process_time_slice(timestamp, &slice_quotes);
        }

        self.build_result(start_time, end_time)
    }

    /// Group quotes by timestamp for processing.
    fn group_by_timestamp(quotes: &[DexQuote]) -> Vec<(DateTime<Utc>, Vec<&DexQuote>)> {
        use std::collections::BTreeMap;

        let mut groups: BTreeMap<DateTime<Utc>, Vec<&DexQuote>> = BTreeMap::new();
        for quote in quotes {
            groups.entry(quote.timestamp).or_default().push(quote);
        }

        groups.into_iter().collect()
    }

    /// Process a single time slice, looking for arb opportunities.
    fn process_time_slice(&mut self, timestamp: DateTime<Utc>, quotes: &[&DexQuote]) {
        // Find best buy and sell prices across DEXes
        let opportunities = self.find_opportunities(timestamp, quotes);

        for opp in opportunities {
            self.opportunities_found += 1;

            if self.is_profitable(&opp) {
                self.execute_opportunity(opp);
            }
        }

        // Record equity point
        self.record_equity_point(timestamp);
    }

    /// Find arbitrage opportunities from DEX quotes.
    fn find_opportunities(
        &self,
        timestamp: DateTime<Utc>,
        quotes: &[&DexQuote],
    ) -> Vec<BacktestArbOpportunity> {
        let mut opportunities = Vec::new();

        // Compare each pair of DEXes
        for (i, q1) in quotes.iter().enumerate() {
            for q2 in quotes.iter().skip(i + 1) {
                // Same token pair, different DEXes
                if q1.input_mint == q2.input_mint && q1.output_mint == q2.output_mint {
                    // Check both directions
                    if let Some(opp) = self.check_arb_opportunity(timestamp, q1, q2) {
                        opportunities.push(opp);
                    }
                    if let Some(opp) = self.check_arb_opportunity(timestamp, q2, q1) {
                        opportunities.push(opp);
                    }
                }
            }
        }

        opportunities
    }

    /// Check if there's an arb opportunity between two DEX quotes.
    fn check_arb_opportunity(
        &self,
        timestamp: DateTime<Utc>,
        buy_quote: &DexQuote,
        sell_quote: &DexQuote,
    ) -> Option<BacktestArbOpportunity> {
        // Buy from buy_quote.dex, sell to sell_quote.dex
        let buy_price = buy_quote.price;
        let sell_price = sell_quote.price;

        if sell_price <= buy_price {
            return None;
        }

        let spread_bps = (sell_price - buy_price) / buy_price * dec!(10000);

        if spread_bps < Decimal::from(self.config.min_profit_bps) {
            return None;
        }

        // Use configured max trade size
        let amount = self.config.max_trade_size_sol;
        let expected_profit = amount * (sell_price - buy_price) / buy_price;

        Some(BacktestArbOpportunity {
            timestamp,
            buy_dex: buy_quote.dex.clone(),
            sell_dex: sell_quote.dex.clone(),
            buy_price,
            sell_price,
            spread_bps,
            amount,
            expected_profit,
        })
    }

    /// Check if opportunity is profitable after costs.
    fn is_profitable(&self, opp: &BacktestArbOpportunity) -> bool {
        let gross = opp.expected_profit;

        // Trading fees (both legs)
        let fee_cost = opp.amount * self.backtest_config.fee_multiplier() * dec!(2);

        // Slippage
        let slippage_cost = opp.amount * self.backtest_config.slippage_multiplier() * dec!(2);

        // Jito tip estimate (in SOL terms)
        let tip_lamports = self
            .backtest_config
            .jito_config
            .as_ref()
            .map(|c| c.base_tip_lamports)
            .unwrap_or(10_000);
        let tip_sol = Decimal::from(tip_lamports) / dec!(1_000_000_000);

        let net = gross - fee_cost - slippage_cost - tip_sol;
        net > Decimal::ZERO
    }

    /// Execute an arbitrage opportunity (simulate bundle submission).
    fn execute_opportunity(&mut self, opp: BacktestArbOpportunity) {
        let tip_lamports = self
            .backtest_config
            .jito_config
            .as_ref()
            .map(|c| c.base_tip_lamports)
            .unwrap_or(10_000);

        // Calculate expected profit in lamports for Jito simulation
        let profit_lamports = (opp.expected_profit * dec!(1_000_000_000))
            .try_into()
            .unwrap_or(0u64);

        // Simulate bundle submission
        self.bundles_submitted += 1;
        let result = self
            .jito_sim
            .simulate_with_profit(tip_lamports, profit_lamports);

        let tip_sol = Decimal::from(tip_lamports) / dec!(1_000_000_000);
        self.total_tips_paid += tip_sol;

        if result.included {
            self.bundles_included += 1;
            self.opportunities_executed += 1;

            // Calculate actual profit
            let fee_cost = opp.amount * self.backtest_config.fee_multiplier() * dec!(2);
            let slippage_cost = opp.amount * self.backtest_config.slippage_multiplier() * dec!(2);
            let net_profit = opp.expected_profit - fee_cost - slippage_cost - tip_sol;

            self.total_realized_pnl += net_profit;
            self.total_fees += fee_cost;
            self.trades.push((net_profit, opp.timestamp));

            debug!(
                buy_dex = %opp.buy_dex,
                sell_dex = %opp.sell_dex,
                spread_bps = %opp.spread_bps,
                profit = %net_profit,
                "arb executed"
            );
        } else {
            debug!(
                spread_bps = %opp.spread_bps,
                "bundle not included"
            );
        }
    }

    fn record_equity_point(&mut self, timestamp: DateTime<Utc>) {
        let equity = self.backtest_config.initial_capital + self.total_realized_pnl;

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
            unrealized_pnl: Decimal::ZERO, // Arb has no unrealized P&L
            drawdown_pct,
        });
    }

    fn build_result(&self, start_time: DateTime<Utc>, end_time: DateTime<Utc>) -> BacktestResult {
        let final_capital = self.backtest_config.initial_capital + self.total_realized_pnl;

        let avg_profit_per_arb = if self.opportunities_executed > 0 {
            self.total_realized_pnl / Decimal::from(self.opportunities_executed)
        } else {
            Decimal::ZERO
        };

        let inclusion_rate = if self.bundles_submitted > 0 {
            Decimal::from(self.bundles_included) / Decimal::from(self.bundles_submitted) * dec!(100)
        } else {
            Decimal::ZERO
        };

        let arb_metrics = ArbMetrics {
            opportunities_found: self.opportunities_found,
            opportunities_executed: self.opportunities_executed,
            bundles_submitted: self.bundles_submitted,
            bundles_included: self.bundles_included,
            total_tips_paid: self.total_tips_paid,
            avg_profit_per_arb,
            inclusion_rate,
        };

        info!(
            opportunities_found = self.opportunities_found,
            opportunities_executed = self.opportunities_executed,
            bundles_submitted = self.bundles_submitted,
            bundles_included = self.bundles_included,
            total_pnl = %self.total_realized_pnl,
            tips_paid = %self.total_tips_paid,
            "arb backtest complete"
        );

        let mut builder = BacktestResult::builder(self.backtest_config.initial_capital)
            .final_capital(final_capital)
            .total_pnl(self.total_realized_pnl)
            .total_fees(self.total_fees)
            .equity_curve(self.equity_curve.clone())
            .time_range(start_time, end_time)
            .strategy_metrics(StrategyMetrics::Arb(arb_metrics))
            .metadata("strategy", "arb")
            .metadata("min_profit_bps", self.config.min_profit_bps.to_string());

        for (pnl, ts) in &self.trades {
            builder = builder.add_trade(*pnl, *ts);
        }

        builder.build()
    }

    fn empty_result(&self) -> BacktestResult {
        BacktestResult::builder(self.backtest_config.initial_capital)
            .final_capital(self.backtest_config.initial_capital)
            .total_pnl(Decimal::ZERO)
            .strategy_metrics(StrategyMetrics::Arb(ArbMetrics {
                opportunities_found: 0,
                opportunities_executed: 0,
                bundles_submitted: 0,
                bundles_included: 0,
                total_tips_paid: Decimal::ZERO,
                avg_profit_per_arb: Decimal::ZERO,
                inclusion_rate: Decimal::ZERO,
            }))
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BacktestConfig, JitoBacktestConfig};
    use flowpilot_core::config::DexSource;

    fn make_arb_config() -> ArbConfig {
        ArbConfig {
            enabled: true,
            token_pairs: vec!["SOL/USDC".into()],
            min_profit_bps: 10,
            max_trade_size_sol: dec!(10),
            dexes: vec![DexSource::Jupiter, DexSource::Raydium],
            use_jito: true,
            jito_tip_lamports: 10_000,
            scan_interval_ms: 500,
            use_multi_hop: false,
            max_hops: 3,
            multi_hop_tokens: vec![],
        }
    }

    fn make_backtest_config(arb: ArbConfig) -> BacktestConfig {
        BacktestConfig::arb(arb, dec!(100))
            .with_fee_bps(dec!(25))
            .with_slippage_bps(dec!(10))
            .with_jito_config(JitoBacktestConfig {
                base_tip_lamports: 10_000,
                inclusion_rate: 1.0, // Always include for testing
                deterministic: true,
                seed: 42,
            })
    }

    #[allow(dead_code)]
    fn make_quotes(data: &[(&str, Decimal)]) -> Vec<DexQuote> {
        let base_time = Utc::now();
        data.iter()
            .enumerate()
            .map(|(i, (dex, price))| DexQuote {
                timestamp: base_time + chrono::Duration::seconds(i as i64),
                dex: dex.to_string(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: *price,
                price: *price,
            })
            .collect()
    }

    #[test]
    fn test_backtest_empty_quotes() {
        let arb_config = make_arb_config();
        let backtest_config = make_backtest_config(arb_config.clone());
        let mut backtester = ArbBacktester::new(arb_config, backtest_config);

        let result = backtester.run(&[]);
        assert_eq!(result.total_pnl, Decimal::ZERO);
    }

    #[test]
    fn test_no_opportunity_same_price() {
        let arb_config = make_arb_config();
        let backtest_config = make_backtest_config(arb_config.clone());
        let mut backtester = ArbBacktester::new(arb_config, backtest_config);

        let base_time = Utc::now();
        let quotes = vec![
            DexQuote {
                timestamp: base_time,
                dex: "Jupiter".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(100),
                price: dec!(100),
            },
            DexQuote {
                timestamp: base_time,
                dex: "Raydium".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(100),
                price: dec!(100),
            },
        ];

        let result = backtester.run(&quotes);

        if let StrategyMetrics::Arb(metrics) = result.strategy_metrics {
            assert_eq!(metrics.opportunities_found, 0);
        }
    }

    #[test]
    fn test_opportunity_detected() {
        let arb_config = make_arb_config();
        let backtest_config = make_backtest_config(arb_config.clone());
        let mut backtester = ArbBacktester::new(arb_config, backtest_config);

        let base_time = Utc::now();
        let quotes = vec![
            DexQuote {
                timestamp: base_time,
                dex: "Jupiter".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(100),
                price: dec!(100),
            },
            DexQuote {
                timestamp: base_time,
                dex: "Raydium".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(101), // 1% higher = 100 bps
                price: dec!(101),
            },
        ];

        let result = backtester.run(&quotes);

        if let StrategyMetrics::Arb(metrics) = result.strategy_metrics {
            assert!(metrics.opportunities_found > 0);
        }
    }

    #[test]
    fn test_profitable_arb_execution() {
        let mut arb_config = make_arb_config();
        arb_config.min_profit_bps = 50; // 0.5% minimum
        arb_config.max_trade_size_sol = dec!(1);

        let backtest_config = BacktestConfig::arb(arb_config.clone(), dec!(100))
            .with_fee_bps(dec!(10))
            .with_slippage_bps(dec!(5))
            .with_jito_config(JitoBacktestConfig {
                base_tip_lamports: 1000,
                inclusion_rate: 1.0,
                deterministic: true,
                seed: 42,
            });

        let mut backtester = ArbBacktester::new(arb_config, backtest_config);

        let base_time = Utc::now();
        let quotes = vec![
            DexQuote {
                timestamp: base_time,
                dex: "Jupiter".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(100),
                price: dec!(100),
            },
            DexQuote {
                timestamp: base_time,
                dex: "Raydium".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(102), // 2% spread
                price: dec!(102),
            },
        ];

        let result = backtester.run(&quotes);

        if let StrategyMetrics::Arb(metrics) = result.strategy_metrics {
            assert!(metrics.opportunities_executed > 0);
            assert!(metrics.bundles_included > 0);
        }
        assert!(result.total_pnl > Decimal::ZERO);
    }

    #[test]
    fn test_below_min_profit_not_executed() {
        let mut arb_config = make_arb_config();
        arb_config.min_profit_bps = 500; // 5% minimum (very high)

        let backtest_config = make_backtest_config(arb_config.clone());
        let mut backtester = ArbBacktester::new(arb_config, backtest_config);

        let base_time = Utc::now();
        let quotes = vec![
            DexQuote {
                timestamp: base_time,
                dex: "Jupiter".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(100),
                price: dec!(100),
            },
            DexQuote {
                timestamp: base_time,
                dex: "Raydium".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(101), // Only 1% spread
                price: dec!(101),
            },
        ];

        let result = backtester.run(&quotes);

        if let StrategyMetrics::Arb(metrics) = result.strategy_metrics {
            assert_eq!(metrics.opportunities_found, 0); // Below threshold
        }
    }

    #[test]
    fn test_jito_inclusion_rate() {
        let arb_config = make_arb_config();
        let backtest_config = BacktestConfig::arb(arb_config.clone(), dec!(100))
            .with_fee_bps(Decimal::ZERO)
            .with_slippage_bps(Decimal::ZERO)
            .with_jito_config(JitoBacktestConfig {
                base_tip_lamports: 10_000,
                inclusion_rate: 0.5, // 50% inclusion
                deterministic: true,
                seed: 42,
            });

        let mut backtester = ArbBacktester::new(arb_config, backtest_config);

        let base_time = Utc::now();
        let mut quotes = Vec::new();

        // Create multiple opportunities
        for i in 0..20 {
            quotes.push(DexQuote {
                timestamp: base_time + chrono::Duration::seconds(i),
                dex: "Jupiter".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(100),
                price: dec!(100),
            });
            quotes.push(DexQuote {
                timestamp: base_time + chrono::Duration::seconds(i),
                dex: "Raydium".into(),
                input_mint: "SOL".into(),
                output_mint: "USDC".into(),
                input_amount: dec!(1),
                output_amount: dec!(105), // 5% spread
                price: dec!(105),
            });
        }

        let result = backtester.run(&quotes);

        if let StrategyMetrics::Arb(metrics) = result.strategy_metrics {
            // With 50% inclusion rate, should have some included and some not
            assert!(metrics.bundles_submitted > 0);
            // Inclusion rate should be around 50% (with some variance)
            assert!(metrics.inclusion_rate > dec!(20) && metrics.inclusion_rate < dec!(80));
        }
    }
}
