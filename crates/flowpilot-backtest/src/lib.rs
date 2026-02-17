//! Unified backtesting framework for flowpilot trading strategies.
//!
//! This crate provides a unified backtesting infrastructure for all flowpilot strategies:
//! grid trading, DEX arbitrage, and LP position management. It handles historical data loading,
//! strategy simulation, and performance metric calculation.
//!
//! # Main Types
//!
//! - [`HistoricalDataSource`](data_source::HistoricalDataSource): Trait for loading historical market data
//! - [`CsvDataSource`](data_source::CsvDataSource): CSV file implementation of data source
//! - [`JitoBundleSimulator`](jito_sim::JitoBundleSimulator): Simulates Jito bundle success/failure
//! - [`GridBacktester`](grid::GridBacktester): Grid strategy backtester
//! - [`ArbBacktester`](arb::ArbBacktester): Arbitrage strategy backtester with Jito simulation
//! - [`LpBacktester`](lp::LpBacktester): LP position backtester with IL tracking
//! - [`BacktestResult`](result::BacktestResult): Unified backtest results with performance metrics
//! - [`BacktestConfig`](config::BacktestConfig): Configuration for backtest runs
//!
//! # Architecture
//!
//! ```text
//! BacktestRunner
//!     |-- HistoricalDataSource (CsvDataSource, future: DatabaseSource)
//!     |-- Strategy Backtester (GridBacktester, ArbBacktester, LpBacktester)
//!     |-- JitoBundleSimulator (for arb strategy)
//!     `-- BacktestResult (unified metrics)
//! ```
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_backtest::{BacktestConfig, CsvDataSource, run_backtest};
//! use flowpilot_core::config::GridConfig;
//! use rust_decimal_macros::dec;
//!
//! let grid_config = GridConfig { /* ... */ };
//! let config = BacktestConfig::grid(grid_config, dec!(10000));
//! let data_source = CsvDataSource::from_file("prices.csv")?;
//! let result = run_backtest(&config, &data_source)?;
//!
//! println!("Total P&L: {}", result.total_pnl);
//! println!("Sharpe Ratio: {}", result.sharpe_ratio);
//! println!("Max Drawdown: {}%", result.max_drawdown_pct);
//! ```

#![allow(missing_docs)]

pub mod arb;
pub mod config;
pub mod data_source;
pub mod grid;
pub mod jito_sim;
pub mod lp;
pub mod result;
mod runner;

pub use arb::ArbBacktester;
pub use config::{BacktestConfig, BacktestStrategy, JitoBacktestConfig, LpBacktestSettings};
pub use data_source::{
    Candle, CsvDataSource, DataSourceError, DataSourceResult, DexQuote, HistoricalDataSource,
    HistoricalTick, LpTick,
};
pub use grid::GridBacktester;
pub use jito_sim::{
    BundleSimResult, JitoBundleSimulator, JitoSimConfig, lamports_to_sol, sol_to_lamports,
};
pub use lp::LpBacktester;
pub use result::{
    ArbMetrics, BacktestResult, EquityPoint, GridMetrics, LpMetrics, StrategyMetrics,
};
pub use runner::{
    BacktestError, BacktestRunnerResult, run_arb_backtest, run_backtest, run_grid_backtest,
    run_lp_backtest,
};
