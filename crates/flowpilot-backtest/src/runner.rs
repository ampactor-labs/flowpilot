//! Unified backtest runner.
//!
//! Provides a single entry point for running backtests across all strategy types.

use thiserror::Error;
use tracing::info;

use crate::arb::ArbBacktester;
use crate::config::{BacktestConfig, BacktestStrategy};
use crate::data_source::{CsvDataSource, DexQuote, HistoricalDataSource, HistoricalTick};
use crate::grid::GridBacktester;
use crate::lp::LpBacktester;
use crate::result::BacktestResult;

/// Error type for backtest operations.
#[derive(Debug, Error)]
pub enum BacktestError {
    #[error("Data source error: {0}")]
    DataSource(#[from] crate::data_source::DataSourceError),
    #[error("Configuration error: {0}")]
    Config(String),
    #[error("Invalid time range")]
    InvalidTimeRange,
}

pub type BacktestRunnerResult<T> = Result<T, BacktestError>;

/// Run a backtest with the given configuration and data source.
pub fn run_backtest(
    config: &BacktestConfig,
    data_source: &CsvDataSource,
) -> BacktestRunnerResult<BacktestResult> {
    let (start, end) = data_source.time_range()?;

    let actual_start = config.start_time.unwrap_or(start);
    let actual_end = config.end_time.unwrap_or(end);

    if actual_start >= actual_end {
        return Err(BacktestError::InvalidTimeRange);
    }

    let ticks = data_source.load_ticks(actual_start, actual_end)?;

    info!(
        strategy = config.strategy_name(),
        ticks = ticks.len(),
        start = %actual_start,
        end = %actual_end,
        "starting backtest"
    );

    let result = match &config.strategy {
        BacktestStrategy::Grid(grid_config) => {
            let mut backtester = GridBacktester::new(grid_config.clone(), config.clone());
            backtester.run(&ticks)
        }
        BacktestStrategy::Arb(arb_config) => {
            // For arb, we need DEX quotes, not simple ticks
            // Convert ticks to simulated quotes for testing
            let quotes = simulate_dex_quotes(&ticks);
            let mut backtester = ArbBacktester::new(arb_config.clone(), config.clone());
            backtester.run(&quotes)
        }
        BacktestStrategy::Lp(lp_config) => {
            let mut backtester = LpBacktester::new(lp_config.clone(), config.clone());
            backtester.run(&ticks)
        }
    };

    info!(
        strategy = config.strategy_name(),
        total_pnl = %result.total_pnl,
        total_return = %result.total_return_pct,
        max_drawdown = %result.max_drawdown_pct,
        "backtest complete"
    );

    Ok(result)
}

/// Run a grid backtest with ticks directly.
pub fn run_grid_backtest(
    config: &BacktestConfig,
    ticks: &[HistoricalTick],
) -> BacktestRunnerResult<BacktestResult> {
    match &config.strategy {
        BacktestStrategy::Grid(grid_config) => {
            let mut backtester = GridBacktester::new(grid_config.clone(), config.clone());
            Ok(backtester.run(ticks))
        }
        _ => Err(BacktestError::Config(
            "Expected grid strategy configuration".into(),
        )),
    }
}

/// Run an arb backtest with DEX quotes directly.
pub fn run_arb_backtest(
    config: &BacktestConfig,
    quotes: &[DexQuote],
) -> BacktestRunnerResult<BacktestResult> {
    match &config.strategy {
        BacktestStrategy::Arb(arb_config) => {
            let mut backtester = ArbBacktester::new(arb_config.clone(), config.clone());
            Ok(backtester.run(quotes))
        }
        _ => Err(BacktestError::Config(
            "Expected arb strategy configuration".into(),
        )),
    }
}

/// Run an LP backtest with ticks directly.
pub fn run_lp_backtest(
    config: &BacktestConfig,
    ticks: &[HistoricalTick],
) -> BacktestRunnerResult<BacktestResult> {
    match &config.strategy {
        BacktestStrategy::Lp(lp_config) => {
            let mut backtester = LpBacktester::new(lp_config.clone(), config.clone());
            Ok(backtester.run(ticks))
        }
        _ => Err(BacktestError::Config(
            "Expected LP strategy configuration".into(),
        )),
    }
}

/// Simulate DEX quotes from price ticks for arb backtesting.
///
/// Creates quotes from two simulated DEXes with slight price differences.
fn simulate_dex_quotes(ticks: &[HistoricalTick]) -> Vec<DexQuote> {
    use rust_decimal_macros::dec;

    let mut quotes = Vec::with_capacity(ticks.len() * 2);

    for tick in ticks {
        // Simulate two DEXes with slight price differences
        // DEX 1: slightly lower price (buy here)
        quotes.push(DexQuote {
            timestamp: tick.timestamp,
            dex: "Jupiter".into(),
            input_mint: "SOL".into(),
            output_mint: "USDC".into(),
            input_amount: dec!(1),
            output_amount: tick.price,
            price: tick.price,
        });

        // DEX 2: add random spread (sometimes higher, sometimes lower)
        // Use timestamp as pseudo-random seed for determinism
        let spread_factor = if tick.timestamp.timestamp() % 3 == 0 {
            dec!(1.002) // 0.2% higher
        } else if tick.timestamp.timestamp() % 3 == 1 {
            dec!(0.998) // 0.2% lower
        } else {
            dec!(1) // same
        };

        quotes.push(DexQuote {
            timestamp: tick.timestamp,
            dex: "Raydium".into(),
            input_mint: "SOL".into(),
            output_mint: "USDC".into(),
            input_amount: dec!(1),
            output_amount: tick.price * spread_factor,
            price: tick.price * spread_factor,
        });
    }

    quotes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BacktestConfig;
    use chrono::Utc;
    use flowpilot_core::config::{DexSource, GridType};
    use rust_decimal_macros::dec;

    fn make_grid_config() -> flowpilot_core::config::GridConfig {
        flowpilot_core::config::GridConfig {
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

    fn make_arb_config() -> flowpilot_core::config::ArbConfig {
        flowpilot_core::config::ArbConfig {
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

    fn make_ticks() -> Vec<HistoricalTick> {
        let base_time = Utc::now();
        vec![
            HistoricalTick::simple(base_time, dec!(150)),
            HistoricalTick::simple(base_time + chrono::Duration::minutes(1), dec!(140)),
            HistoricalTick::simple(base_time + chrono::Duration::minutes(2), dec!(120)),
            HistoricalTick::simple(base_time + chrono::Duration::minutes(3), dec!(140)),
            HistoricalTick::simple(base_time + chrono::Duration::minutes(4), dec!(160)),
        ]
    }

    #[test]
    fn test_run_grid_backtest() {
        let grid_config = make_grid_config();
        let backtest_config = BacktestConfig::grid(grid_config, dec!(10000));
        let ticks = make_ticks();

        let result = run_grid_backtest(&backtest_config, &ticks).unwrap();
        assert_eq!(result.initial_capital, dec!(10000));
    }

    #[test]
    fn test_run_arb_backtest() {
        let arb_config = make_arb_config();
        let backtest_config = BacktestConfig::arb(arb_config, dec!(100));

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
                output_amount: dec!(101),
                price: dec!(101),
            },
        ];

        let result = run_arb_backtest(&backtest_config, &quotes).unwrap();
        assert_eq!(result.initial_capital, dec!(100));
    }

    #[test]
    fn test_wrong_config_type_error() {
        let arb_config = make_arb_config();
        let backtest_config = BacktestConfig::arb(arb_config, dec!(100));
        let ticks = make_ticks();

        // Try to run grid backtest with arb config
        let result = run_grid_backtest(&backtest_config, &ticks);
        assert!(result.is_err());
    }

    #[test]
    fn test_simulate_dex_quotes() {
        let ticks = make_ticks();
        let quotes = simulate_dex_quotes(&ticks);

        // Should have 2 quotes per tick
        assert_eq!(quotes.len(), ticks.len() * 2);

        // Check that both DEXes are represented
        let jupiter_count = quotes.iter().filter(|q| q.dex == "Jupiter").count();
        let raydium_count = quotes.iter().filter(|q| q.dex == "Raydium").count();

        assert_eq!(jupiter_count, ticks.len());
        assert_eq!(raydium_count, ticks.len());
    }
}
