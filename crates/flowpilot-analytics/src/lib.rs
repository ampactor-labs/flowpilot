//! Analytics and tax reporting for the flowpilot trading platform.
//!
//! This crate provides tools for tax lot tracking, performance metrics calculation,
//! and trade data export. Key capabilities:
//!
//! - Tax lot tracking with FIFO, LIFO, HIFO, and Specific ID methods via [`TaxCalculator`]
//! - Performance metrics (Sharpe, Sortino, max drawdown, etc.) via [`MetricsCalculator`]
//! - Trade export to CSV and JSON via [`TradeExporter`]
//!
//! ## Architecture
//!
//! ```text
//! TaxCalculator
//!     ├── TaxLot storage (acquisitions/disposals)
//!     ├── Cost basis tracking per asset
//!     └── Realized gain/loss calculation
//!
//! MetricsCalculator
//!     ├── Return series analysis
//!     ├── Risk-adjusted metrics
//!     └── Win rate and profit factor
//!
//! TradeExporter
//!     ├── CSV export (Form 8949 compatible)
//!     └── JSON export (structured data)
//! ```
//!
//! ## Usage
//!
//! ```rust,ignore
//! use flowpilot_analytics::{TaxCalculator, TaxMethod, MetricsCalculator};
//! use rust_decimal_macros::dec;
//!
//! // Tax lot tracking
//! let mut tax_calc = TaxCalculator::new(TaxMethod::Fifo);
//! tax_calc.record_acquisition("SOL", dec!(10), dec!(100), timestamp)?;
//! tax_calc.record_disposal("SOL", dec!(5), dec!(150), timestamp)?;
//! let report = tax_calc.generate_tax_report(2024)?;
//!
//! // Performance metrics
//! let metrics = MetricsCalculator::calculate(&equity_snapshots, &trades)?;
//! println!("Sharpe Ratio: {}", metrics.sharpe_ratio);
//! ```

#![allow(missing_docs)]

pub mod export;
pub mod metrics;
pub mod tax;

pub use export::TradeExporter;
pub use metrics::{MetricsCalculator, PerformanceMetrics};
pub use tax::{TaxCalculator, TaxLot, TaxMethod, TaxReport};
