//! Backtest configuration types.
//!
//! Defines configuration structures for running backtests across different strategies.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use flowpilot_core::config::{ArbConfig, GridConfig, LpConfig};

/// Which strategy to backtest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BacktestStrategy {
    Grid(GridConfig),
    Arb(ArbConfig),
    Lp(LpConfig),
}

/// Configuration for running a backtest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BacktestConfig {
    /// Strategy configuration.
    pub strategy: BacktestStrategy,

    /// Initial capital for the backtest.
    pub initial_capital: Decimal,

    /// Start time for the backtest (optional, uses data start if not set).
    pub start_time: Option<DateTime<Utc>>,

    /// End time for the backtest (optional, uses data end if not set).
    pub end_time: Option<DateTime<Utc>>,

    /// Simulated trading fees in basis points.
    #[serde(default = "default_fee_bps")]
    pub fee_bps: Decimal,

    /// Simulated slippage in basis points.
    #[serde(default = "default_slippage_bps")]
    pub slippage_bps: Decimal,

    /// Enable detailed logging during backtest.
    #[serde(default)]
    pub verbose: bool,

    /// Jito simulation settings (for arb strategy).
    pub jito_config: Option<JitoBacktestConfig>,

    /// LP-specific settings.
    pub lp_settings: Option<LpBacktestSettings>,
}

fn default_fee_bps() -> Decimal {
    dec!(10) // 0.1% default fee
}

fn default_slippage_bps() -> Decimal {
    dec!(5) // 0.05% default slippage
}

/// Jito-specific backtest configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JitoBacktestConfig {
    /// Base tip amount in lamports.
    pub base_tip_lamports: u64,

    /// Simulated bundle inclusion rate (0.0 to 1.0).
    #[serde(default = "default_inclusion_rate")]
    pub inclusion_rate: f64,

    /// Enable deterministic simulation for reproducibility.
    #[serde(default = "default_true")]
    pub deterministic: bool,

    /// Random seed for deterministic simulation.
    #[serde(default = "default_seed")]
    pub seed: u64,
}

fn default_inclusion_rate() -> f64 {
    0.85
}

fn default_true() -> bool {
    true
}

fn default_seed() -> u64 {
    42
}

impl Default for JitoBacktestConfig {
    fn default() -> Self {
        Self {
            base_tip_lamports: 10_000,
            inclusion_rate: default_inclusion_rate(),
            deterministic: true,
            seed: 42,
        }
    }
}

/// LP-specific backtest settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpBacktestSettings {
    /// Include impermanent loss calculations.
    #[serde(default = "default_true")]
    pub track_il: bool,

    /// Simulate fee compounding.
    #[serde(default)]
    pub compound_fees: bool,

    /// Compounding interval in seconds.
    #[serde(default = "default_compound_interval")]
    pub compound_interval_secs: u64,

    /// Simulate rebalancing when out of range.
    #[serde(default)]
    pub simulate_rebalance: bool,

    /// Gas cost per rebalance in quote token.
    #[serde(default = "default_rebalance_cost")]
    pub rebalance_gas_cost: Decimal,
}

fn default_compound_interval() -> u64 {
    86400 // Daily
}

fn default_rebalance_cost() -> Decimal {
    dec!(0.5) // 0.5 SOL equivalent
}

impl Default for LpBacktestSettings {
    fn default() -> Self {
        Self {
            track_il: true,
            compound_fees: false,
            compound_interval_secs: default_compound_interval(),
            simulate_rebalance: false,
            rebalance_gas_cost: default_rebalance_cost(),
        }
    }
}

impl BacktestConfig {
    /// Create a grid strategy backtest config.
    pub fn grid(grid_config: GridConfig, initial_capital: Decimal) -> Self {
        Self {
            strategy: BacktestStrategy::Grid(grid_config),
            initial_capital,
            start_time: None,
            end_time: None,
            fee_bps: default_fee_bps(),
            slippage_bps: default_slippage_bps(),
            verbose: false,
            jito_config: None,
            lp_settings: None,
        }
    }

    /// Create an arb strategy backtest config.
    pub fn arb(arb_config: ArbConfig, initial_capital: Decimal) -> Self {
        Self {
            strategy: BacktestStrategy::Arb(arb_config),
            initial_capital,
            start_time: None,
            end_time: None,
            fee_bps: default_fee_bps(),
            slippage_bps: default_slippage_bps(),
            verbose: false,
            jito_config: Some(JitoBacktestConfig::default()),
            lp_settings: None,
        }
    }

    /// Create an LP strategy backtest config.
    pub fn lp(lp_config: LpConfig, initial_capital: Decimal) -> Self {
        Self {
            strategy: BacktestStrategy::Lp(lp_config),
            initial_capital,
            start_time: None,
            end_time: None,
            fee_bps: default_fee_bps(),
            slippage_bps: default_slippage_bps(),
            verbose: false,
            jito_config: None,
            lp_settings: Some(LpBacktestSettings::default()),
        }
    }

    /// Set the time range for the backtest.
    pub fn with_time_range(mut self, start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        self.start_time = Some(start);
        self.end_time = Some(end);
        self
    }

    /// Set custom fee basis points.
    pub fn with_fee_bps(mut self, fee_bps: Decimal) -> Self {
        self.fee_bps = fee_bps;
        self
    }

    /// Set custom slippage basis points.
    pub fn with_slippage_bps(mut self, slippage_bps: Decimal) -> Self {
        self.slippage_bps = slippage_bps;
        self
    }

    /// Enable verbose logging.
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Set Jito configuration.
    pub fn with_jito_config(mut self, config: JitoBacktestConfig) -> Self {
        self.jito_config = Some(config);
        self
    }

    /// Set LP settings.
    pub fn with_lp_settings(mut self, settings: LpBacktestSettings) -> Self {
        self.lp_settings = Some(settings);
        self
    }

    /// Get the strategy name.
    pub fn strategy_name(&self) -> &'static str {
        match &self.strategy {
            BacktestStrategy::Grid(_) => "grid",
            BacktestStrategy::Arb(_) => "arb",
            BacktestStrategy::Lp(_) => "lp",
        }
    }

    /// Calculate fee as a multiplier (e.g., 10 bps = 0.001).
    pub fn fee_multiplier(&self) -> Decimal {
        self.fee_bps / dec!(10000)
    }

    /// Calculate slippage as a multiplier.
    pub fn slippage_multiplier(&self) -> Decimal {
        self.slippage_bps / dec!(10000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowpilot_core::config::{DexSource, GridType};

    fn sample_grid_config() -> GridConfig {
        GridConfig {
            enabled: true,
            pair: "BTC/USDT".into(),
            upper_price: dec!(50000),
            lower_price: dec!(40000),
            grid_count: 10,
            grid_type: GridType::Arithmetic,
            total_investment_usd: dec!(10000),
            take_profit_price: None,
            stop_loss_price: None,
        }
    }

    fn sample_arb_config() -> ArbConfig {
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

    #[test]
    fn test_grid_config() {
        let config = BacktestConfig::grid(sample_grid_config(), dec!(10000));

        assert_eq!(config.strategy_name(), "grid");
        assert_eq!(config.initial_capital, dec!(10000));
        assert!(config.jito_config.is_none());
        assert!(config.lp_settings.is_none());
    }

    #[test]
    fn test_arb_config() {
        let config = BacktestConfig::arb(sample_arb_config(), dec!(100));

        assert_eq!(config.strategy_name(), "arb");
        assert!(config.jito_config.is_some());
    }

    #[test]
    fn test_fee_multiplier() {
        let config = BacktestConfig::grid(sample_grid_config(), dec!(10000)).with_fee_bps(dec!(25));

        assert_eq!(config.fee_multiplier(), dec!(0.0025));
    }

    #[test]
    fn test_slippage_multiplier() {
        let config =
            BacktestConfig::grid(sample_grid_config(), dec!(10000)).with_slippage_bps(dec!(10));

        assert_eq!(config.slippage_multiplier(), dec!(0.001));
    }

    #[test]
    fn test_time_range() {
        let start = Utc::now();
        let end = start + chrono::Duration::days(30);

        let config =
            BacktestConfig::grid(sample_grid_config(), dec!(10000)).with_time_range(start, end);

        assert_eq!(config.start_time, Some(start));
        assert_eq!(config.end_time, Some(end));
    }

    #[test]
    fn test_jito_config_defaults() {
        let jito = JitoBacktestConfig::default();

        assert_eq!(jito.base_tip_lamports, 10_000);
        assert!(jito.deterministic);
        assert_eq!(jito.seed, 42);
    }

    #[test]
    fn test_lp_settings_defaults() {
        let settings = LpBacktestSettings::default();

        assert!(settings.track_il);
        assert!(!settings.compound_fees);
        assert!(!settings.simulate_rebalance);
    }

    #[test]
    fn test_with_verbose() {
        let config = BacktestConfig::grid(sample_grid_config(), dec!(10000)).with_verbose(true);

        assert!(config.verbose);
    }
}
