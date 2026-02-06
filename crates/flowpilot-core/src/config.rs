use rust_decimal::Decimal;
use serde::Deserialize;
use std::path::Path;

use crate::error::FlowpilotError;

#[derive(Debug, Deserialize)]
pub struct AppConfig {
    pub mode: TradingMode,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default = "default_db_path")]
    pub db_path: String,
    pub grid: Option<GridConfig>,
    pub arb: Option<ArbConfig>,
    pub lp: Option<LpConfig>,
    pub risk: RiskConfig,
    pub telegram: Option<TelegramConfig>,
    pub cex: Option<CexConfig>,
    pub solana: Option<SolanaConfig>,
}

fn default_log_level() -> String {
    "info".into()
}

fn default_db_path() -> String {
    "data/flowpilot.db".into()
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TradingMode {
    Paper,
    Live,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GridConfig {
    pub enabled: bool,
    pub pair: String,
    pub upper_price: Decimal,
    pub lower_price: Decimal,
    pub grid_count: u32,
    #[serde(default = "default_grid_type")]
    pub grid_type: GridType,
    pub total_investment: Decimal,
    pub take_profit: Option<Decimal>,
    pub stop_loss: Option<Decimal>,
}

fn default_grid_type() -> GridType {
    GridType::Arithmetic
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GridType {
    Arithmetic,
    Geometric,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ArbConfig {
    pub enabled: bool,
    pub token_pairs: Vec<String>,
    pub min_profit_bps: u32,
    pub max_trade_size_sol: Decimal,
    pub dexes: Vec<DexSource>,
    #[serde(default)]
    pub use_jito: bool,
    #[serde(default = "default_jito_tip")]
    pub jito_tip_lamports: u64,
    #[serde(default = "default_scan_interval")]
    pub scan_interval_ms: u64,
}

fn default_jito_tip() -> u64 {
    10_000
}

fn default_scan_interval() -> u64 {
    500
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DexSource {
    Jupiter,
    Raydium,
    Orca,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LpConfig {
    pub enabled: bool,
    pub pool_address: String,
    pub dex: DexSource,
    pub token_a_mint: String,
    pub token_b_mint: String,
    #[serde(default = "default_rebalance_strategy")]
    pub rebalance_strategy: RebalanceStrategyConfig,
    pub range_lower_pct: Decimal,
    pub range_upper_pct: Decimal,
    #[serde(default = "default_rebalance_threshold_pct")]
    pub rebalance_threshold_pct: Decimal,
    #[serde(default = "default_max_slippage_bps")]
    pub max_slippage_bps: u32,
    #[serde(default = "default_compound_fees")]
    pub compound_fees: bool,
    #[serde(default = "default_compound_threshold")]
    pub compound_threshold: Decimal,
    #[serde(default = "default_monitor_interval_secs")]
    pub monitor_interval_secs: u64,
}

fn default_rebalance_strategy() -> RebalanceStrategyConfig {
    RebalanceStrategyConfig::Hold
}

fn default_rebalance_threshold_pct() -> Decimal {
    Decimal::new(5, 0) // 5%
}

fn default_max_slippage_bps() -> u32 {
    50 // 0.5%
}

fn default_compound_fees() -> bool {
    true
}

fn default_compound_threshold() -> Decimal {
    Decimal::new(10, 0) // $10 minimum to compound
}

fn default_monitor_interval_secs() -> u64 {
    60
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RebalanceStrategyConfig {
    Hold,
    Rebalance,
    RangeShift,
}

#[derive(Debug, Deserialize)]
pub struct RiskConfig {
    pub max_drawdown_pct: Decimal,
    pub max_position_pct: Decimal,
    pub daily_loss_limit: Decimal,
    #[serde(default = "default_max_open_orders")]
    pub max_open_orders: u32,
    #[serde(default = "default_cooldown")]
    pub circuit_breaker_cooldown_secs: u64,
}

fn default_max_open_orders() -> u32 {
    50
}

fn default_cooldown() -> u64 {
    300
}

#[derive(Debug, Deserialize)]
pub struct TelegramConfig {
    pub bot_token: String,
    pub chat_id: i64,
    #[serde(default = "default_true")]
    pub alert_on_trade: bool,
    #[serde(default = "default_true")]
    pub alert_on_error: bool,
    #[serde(default = "default_report_hour")]
    pub daily_report_hour_utc: u8,
}

fn default_true() -> bool {
    true
}

fn default_report_hour() -> u8 {
    0
}

#[derive(Debug, Clone, Deserialize)]
pub struct CexConfig {
    pub api_key: String,
    pub secret_key: String,
    #[serde(default)]
    pub testnet: bool,
    #[serde(default = "default_recv_window")]
    pub recv_window: u64,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_ws_url")]
    pub ws_url: String,
}

fn default_recv_window() -> u64 {
    5000
}

fn default_base_url() -> String {
    "https://api.crypto.com/exchange/v1".into()
}

fn default_ws_url() -> String {
    "wss://stream.crypto.com/exchange/v1/market".into()
}

#[derive(Debug, Deserialize)]
pub struct SolanaConfig {
    pub rpc_url: String,
    pub ws_url: Option<String>,
    pub keypair_path: String,
    #[serde(default = "default_jito_url")]
    pub jito_block_engine_url: String,
    #[serde(default = "default_commitment")]
    pub commitment: String,
}

fn default_jito_url() -> String {
    "https://mainnet.block-engine.jito.wtf".into()
}

fn default_commitment() -> String {
    "confirmed".into()
}

impl AppConfig {
    /// Load config from a TOML file path, with environment variable interpolation.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, FlowpilotError> {
        // Load .env if present; give a helpful hint when missing
        if dotenvy::dotenv().is_err() && !Path::new(".env").exists() {
            eprintln!(
                "hint: no .env file found. Copy .env.example to .env and fill in your secrets:\n  \
                 cp .env.example .env"
            );
        }

        let content = std::fs::read_to_string(path.as_ref()).map_err(|e| {
            FlowpilotError::Config(format!(
                "failed to read config file {}: {}",
                path.as_ref().display(),
                e
            ))
        })?;

        // Interpolate environment variables: ${VAR_NAME} -> env value
        let interpolated = Self::interpolate_env(&content)?;

        let config: AppConfig = toml::from_str(&interpolated)?;
        config.validate()?;
        Ok(config)
    }

    /// Replace ${VAR_NAME} patterns with environment variable values.
    fn interpolate_env(content: &str) -> Result<String, FlowpilotError> {
        let mut result = content.to_string();
        let re_pattern = "${";

        while let Some(start) = result.find(re_pattern) {
            let after_start = start + 2;
            let end = result[after_start..]
                .find('}')
                .ok_or_else(|| FlowpilotError::Config("unclosed ${} in config".into()))?
                + after_start;

            let var_name = &result[after_start..end];
            let var_value = std::env::var(var_name).map_err(|_| {
                FlowpilotError::MissingEnvVar(format!(
                    "{var_name} (add {var_name}=<value> to your .env file)"
                ))
            })?;

            result = format!("{}{}{}", &result[..start], var_value, &result[end + 1..]);
        }

        Ok(result)
    }

    fn validate(&self) -> Result<(), FlowpilotError> {
        if let Some(grid) = &self.grid
            && grid.enabled
        {
            if grid.lower_price >= grid.upper_price {
                return Err(FlowpilotError::Config(
                    "grid lower_price must be less than upper_price".into(),
                ));
            }
            if grid.grid_count < 2 {
                return Err(FlowpilotError::Config("grid_count must be at least 2".into()));
            }
            if grid.total_investment <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "total_investment must be positive".into(),
                ));
            }
        }

        if let Some(arb) = &self.arb
            && arb.enabled
            && arb.token_pairs.is_empty()
        {
            return Err(FlowpilotError::Config(
                "arb requires at least one token pair".into(),
            ));
        }

        if let Some(lp) = &self.lp
            && lp.enabled
        {
            if lp.pool_address.is_empty() {
                return Err(FlowpilotError::Config(
                    "lp requires a pool_address".into(),
                ));
            }
            if lp.token_a_mint.is_empty() || lp.token_b_mint.is_empty() {
                return Err(FlowpilotError::Config(
                    "lp requires both token_a_mint and token_b_mint".into(),
                ));
            }
            if lp.range_lower_pct >= lp.range_upper_pct {
                return Err(FlowpilotError::Config(
                    "lp range_lower_pct must be less than range_upper_pct".into(),
                ));
            }
            if lp.range_lower_pct < Decimal::ZERO || lp.range_upper_pct > Decimal::ONE_HUNDRED {
                return Err(FlowpilotError::Config(
                    "lp range percentages must be between 0 and 100".into(),
                ));
            }
            if lp.max_slippage_bps > 1000 {
                return Err(FlowpilotError::Config(
                    "lp max_slippage_bps cannot exceed 1000 (10%)".into(),
                ));
            }
        }

        if self.risk.max_drawdown_pct <= Decimal::ZERO
            || self.risk.max_drawdown_pct > Decimal::ONE_HUNDRED
        {
            return Err(FlowpilotError::Config(
                "max_drawdown_pct must be between 0 and 100".into(),
            ));
        }

        // Non-fatal warnings for suboptimal configs
        if let Some(grid) = &self.grid {
            if grid.enabled && grid.grid_count < 5 {
                eprintln!(
                    "warning: grid_count={} is low; consider at least 5 levels for meaningful grid spacing",
                    grid.grid_count
                );
            }
            if grid.enabled {
                let range = grid.upper_price - grid.lower_price;
                let per_level = if grid.grid_count > 0 {
                    grid.total_investment / Decimal::from(grid.grid_count)
                } else {
                    Decimal::ZERO
                };
                let avg_price = (grid.upper_price + grid.lower_price) / Decimal::TWO;
                if avg_price > Decimal::ZERO && per_level / avg_price < Decimal::new(1, 4) {
                    eprintln!(
                        "warning: total_investment={} may be too small for {} grid levels across range {}..{}",
                        grid.total_investment, grid.grid_count, grid.lower_price, grid.upper_price
                    );
                }
                let _ = range; // used above via per_level calculation
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_interpolate_env() {
        // SAFETY: test runs single-threaded; no other thread reads this var
        unsafe { std::env::set_var("TEST_FLOWPILOT_KEY", "secret123") };
        let input = "api_key = \"${TEST_FLOWPILOT_KEY}\"";
        let result = AppConfig::interpolate_env(input).unwrap();
        assert_eq!(result, "api_key = \"secret123\"");
        unsafe { std::env::remove_var("TEST_FLOWPILOT_KEY") };
    }

    #[test]
    fn test_interpolate_env_missing_var() {
        let input = "api_key = \"${DEFINITELY_MISSING_VAR_12345}\"";
        let result = AppConfig::interpolate_env(input);
        assert!(result.is_err());
    }

    #[test]
    fn test_trading_mode_deserialize() {
        let toml_str = r#"mode = "paper""#;
        #[derive(Deserialize)]
        struct W {
            mode: TradingMode,
        }
        let w: W = toml::from_str(toml_str).unwrap();
        assert_eq!(w.mode, TradingMode::Paper);
    }
}
