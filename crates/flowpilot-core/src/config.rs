//! Application configuration types for Flowpilot.
//!
//! This module defines all configuration structs used throughout the platform,
//! including strategy configs (Grid, Arb, LP, DCA), risk management, notification
//! channels, and exchange connections.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::error::FlowpilotError;

/// Root application configuration loaded from TOML files.
///
/// This struct aggregates all subsystem configurations and is the primary
/// entry point for loading settings. Supports environment variable interpolation
/// using `${VAR_NAME}` syntax.
///
/// ## Required Fields
/// - `mode`: Trading mode (`paper` or `live`)
/// - `risk`: Risk management settings (always required)
///
/// ## Optional Strategy Sections
/// - `grid`: Grid trading configuration
/// - `arb`: Arbitrage configuration
/// - `lp`: Liquidity provider configuration
/// - `dca`: Dollar-cost averaging configuration
///
/// ## Example TOML
/// ```toml
/// mode = "paper"
/// log_level = "info"
/// db_path = "data/flowpilot.db"
///
/// [risk]
/// max_drawdown_pct = "10.0"
/// max_position_pct = "25.0"
/// daily_loss_limit_usd = "500.0"
/// ```
#[derive(Debug, Deserialize)]
pub struct AppConfig {
    /// Trading mode (paper simulation or live trading).
    pub mode: TradingMode,
    /// Logging level for application output.
    #[serde(default = "default_log_level")]
    pub log_level: String,
    /// SQLite database file path.
    #[serde(default = "default_db_path")]
    pub db_path: String,
    /// Grid trading strategy configuration.
    pub grid: Option<GridConfig>,
    /// Arbitrage strategy configuration.
    pub arb: Option<ArbConfig>,
    /// Liquidity provider strategy configuration.
    pub lp: Option<LpConfig>,
    /// Dollar-cost averaging strategy configuration.
    pub dca: Option<DcaConfig>,
    /// Risk management settings.
    pub risk: RiskConfig,
    /// Telegram notification configuration.
    pub telegram: Option<TelegramConfig>,
    /// CEX exchange adapter configuration.
    pub cex: Option<CexConfig>,
    /// Solana RPC and wallet configuration.
    pub solana: Option<SolanaConfig>,
    /// REST API and WebSocket server configuration.
    pub web: Option<WebConfig>,
    /// Alpha signal-driven trading strategy configuration.
    pub alpha: Option<AlphaConfig>,
    /// Edge trading strategy configuration (on-chain exits, multi-source scoring).
    pub edge: Option<EdgeConfig>,
}

fn default_log_level() -> String {
    "info".into()
}

fn default_db_path() -> String {
    "data/flowpilot.db".into()
}

/// Trading mode selector.
///
/// Determines whether the application executes real trades or simulates them.
/// Paper mode uses the same code paths but substitutes a simulated exchange.
///
/// ## Variants
/// - `Paper`: Simulated trading with no real orders. Safe for testing.
/// - `Live`: Real trading with actual funds. Use with caution.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TradingMode {
    /// Simulated trading mode. No real orders are placed.
    Paper,
    /// Live trading mode. Real orders with real funds.
    Live,
}

/// Configuration for grid trading strategy.
///
/// Grid trading places buy and sell orders at regular price intervals within
/// a defined range, profiting from price oscillations. Orders are placed in
/// a "grid" pattern between the lower and upper price bounds.
///
/// ## Parameters
/// - `pair`: Trading pair (e.g., "SOL/USDC"). Required.
/// - `upper_price`: Top of the grid range. Required.
/// - `lower_price`: Bottom of the grid range. Must be < upper_price. Required.
/// - `grid_count`: Number of grid levels. Range: 2-100. Required.
/// - `grid_type`: Arithmetic (equal spacing) or Geometric (percentage spacing). Default: Arithmetic.
/// - `total_investment_usd`: Total capital to deploy across the grid. Must be > 0. Required.
/// - `take_profit_price`: Close all positions if price reaches this level. Optional.
/// - `stop_loss_price`: Close all positions if price falls to this level. Optional.
///
/// ## Validation
/// - lower_price must be < upper_price
/// - grid_count must be >= 2
/// - total_investment_usd must be > 0
///
/// ## Example TOML
/// ```toml
/// [grid]
/// enabled = true
/// pair = "SOL/USDC"
/// upper_price = "150.00"
/// lower_price = "100.00"
/// grid_count = 10
/// grid_type = "arithmetic"
/// total_investment_usd = "1000.00"
/// take_profit_price = "200.00"
/// stop_loss_price = "80.00"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridConfig {
    /// Whether grid trading is enabled.
    pub enabled: bool,
    /// Trading pair in "BASE/QUOTE" format (e.g., "SOL/USDC").
    pub pair: String,
    /// Upper price boundary of the grid range.
    /// All grid levels are placed between lower_price and this value.
    pub upper_price: Decimal,
    /// Lower price boundary of the grid range.
    /// Must be less than upper_price.
    pub lower_price: Decimal,
    /// Number of grid levels to create.
    /// Minimum is 2; recommended 5+ for meaningful grid spacing.
    pub grid_count: u32,
    /// Grid spacing algorithm.
    /// Default: Arithmetic (equal price intervals).
    #[serde(default = "default_grid_type")]
    pub grid_type: GridType,
    /// Total capital (USD) to deploy across all grid levels.
    /// Must be positive. Divided evenly among grid levels.
    pub total_investment_usd: Decimal,
    /// Optional take-profit price. Strategy exits all positions when reached.
    pub take_profit_price: Option<Decimal>,
    /// Optional stop-loss price. Strategy exits all positions when reached.
    pub stop_loss_price: Option<Decimal>,
}

fn default_grid_type() -> GridType {
    GridType::Arithmetic
}

/// Grid spacing algorithm for grid trading.
///
/// Determines how price levels are distributed across the grid range.
///
/// ## Variants
/// - `Arithmetic`: Equal price intervals. Best for stable, range-bound markets.
/// - `Geometric`: Equal percentage intervals. Better for volatile markets.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GridType {
    /// Equal price intervals between grid levels.
    /// Example: 100, 110, 120, 130, 140 (10 unit spacing).
    Arithmetic,
    /// Equal percentage intervals between grid levels.
    /// Example: 100, 110, 121, 133.1, 146.4 (10% spacing).
    Geometric,
}

/// Configuration for arbitrage trading strategy.
///
/// Arbitrage exploits price differences between DEXes on Solana. The scanner
/// monitors configured token pairs across multiple DEXes and executes trades
/// when profit exceeds the minimum threshold.
///
/// ## Parameters
/// - `token_pairs`: List of token pairs to monitor (e.g., ["SOL/USDC", "RAY/SOL"]). Required.
/// - `min_profit_bps`: Minimum profit in basis points to execute. Range: 1-1000. Required.
/// - `max_trade_size_sol`: Maximum trade size in SOL equivalent. Required.
/// - `dexes`: DEXes to scan (jupiter, raydium, orca). Required.
/// - `use_jito`: Use Jito bundles for MEV protection. Default: false.
/// - `jito_tip_lamports`: Tip for Jito bundles. Default: 10000.
/// - `scan_interval_ms`: Milliseconds between scans. Default: 500.
/// - `use_multi_hop`: Enable 3+ leg arbitrage cycles. Default: false.
/// - `max_hops`: Maximum legs in multi-hop cycles. Range: 2-4. Default: 3.
///
/// ## Validation
/// - token_pairs must not be empty when enabled
///
/// ## Example TOML
/// ```toml
/// [arb]
/// enabled = true
/// token_pairs = ["SOL/USDC", "RAY/SOL", "RAY/USDC"]
/// min_profit_bps = 10
/// max_trade_size_sol = "5.0"
/// dexes = ["jupiter", "raydium", "orca"]
/// use_jito = true
/// jito_tip_lamports = 15000
/// scan_interval_ms = 250
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbConfig {
    /// Whether arbitrage strategy is enabled.
    pub enabled: bool,
    /// Token pairs to monitor for arbitrage opportunities.
    /// Format: "BASE/QUOTE" (e.g., "SOL/USDC").
    pub token_pairs: Vec<String>,
    /// Minimum profit threshold in basis points (1 bps = 0.01%).
    /// Trades below this threshold are skipped.
    pub min_profit_bps: u32,
    /// Maximum trade size in SOL equivalent.
    /// Limits exposure per trade.
    pub max_trade_size_sol: Decimal,
    /// DEXes to scan for price differences.
    /// More DEXes = more opportunities but higher latency.
    pub dexes: Vec<DexSource>,
    /// Whether to use Jito bundles for MEV protection.
    /// Recommended for live trading to prevent frontrunning.
    #[serde(default)]
    pub use_jito: bool,
    /// Tip amount in lamports when using Jito bundles.
    /// Higher tips = faster inclusion but lower profit.
    /// Default: 10000 lamports.
    #[serde(default = "default_jito_tip")]
    pub jito_tip_lamports: u64,
    /// Milliseconds between arbitrage scans.
    /// Lower = more responsive but higher RPC load.
    /// Default: 500ms.
    #[serde(default = "default_scan_interval")]
    pub scan_interval_ms: u64,
    /// Enable multi-hop arbitrage (3+ leg cycles through multiple tokens).
    /// Finds opportunities like SOL -> RAY -> USDC -> SOL.
    #[serde(default)]
    pub use_multi_hop: bool,
    /// Maximum number of hops in a multi-hop arbitrage cycle.
    /// Range: 2-4. Higher values find more opportunities but increase
    /// gas costs and slippage risk.
    /// Default: 3.
    #[serde(default = "default_max_hops")]
    pub max_hops: usize,
    /// Tokens to include in multi-hop graph (mint addresses).
    /// Leave empty to derive from token_pairs.
    #[serde(default)]
    pub multi_hop_tokens: Vec<String>,
}

fn default_jito_tip() -> u64 {
    10_000
}

fn default_scan_interval() -> u64 {
    500
}

fn default_max_hops() -> usize {
    3
}

/// Supported DEX sources for trading on Solana.
///
/// Each DEX has different characteristics for liquidity, fees, and features.
///
/// ## Variants
/// - `Jupiter`: Aggregator that routes through multiple DEXes for best price.
/// - `Raydium`: AMM with concentrated liquidity pools.
/// - `Orca`: Whirlpools AMM with concentrated liquidity.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DexSource {
    /// Jupiter aggregator - routes through multiple DEXes.
    Jupiter,
    /// Raydium AMM - concentrated liquidity pools.
    Raydium,
    /// Orca Whirlpools - concentrated liquidity AMM.
    Orca,
}

/// Configuration for liquidity provider (LP) strategy.
///
/// Manages concentrated liquidity positions on Solana DEXes, monitoring for
/// range exits, impermanent loss, and automatic rebalancing.
///
/// ## Parameters
/// - `pool_address`: On-chain address of the LP pool. Required.
/// - `dex`: DEX protocol (orca, raydium). Required.
/// - `token_a_mint`: Mint address of first token. Required.
/// - `token_b_mint`: Mint address of second token. Required.
/// - `range_lower_pct`: Lower bound of position range as % from current price. Required.
/// - `range_upper_pct`: Upper bound of position range as % from current price. Required.
/// - `rebalance_strategy`: How to handle out-of-range positions. Default: Hold.
/// - `rebalance_threshold_pct`: % deviation to trigger rebalance. Default: 5%.
/// - `max_slippage_bps`: Maximum slippage for swaps. Range: 0-1000. Default: 50.
/// - `compound_fees`: Auto-compound earned fees. Default: true.
/// - `compound_threshold_usd`: Minimum fee value to compound in USD. Default: $10.
/// - `monitor_interval_secs`: Seconds between position checks. Default: 60.
/// - `auto_exit`: Configuration for automatic IL-triggered exits. Optional.
///
/// ## Validation
/// - pool_address must not be empty
/// - token_a_mint and token_b_mint must not be empty
/// - range_lower_pct must be < range_upper_pct
/// - range percentages must be between 0 and 100
/// - max_slippage_bps cannot exceed 1000 (10%)
///
/// ## Example TOML
/// ```toml
/// [lp]
/// enabled = true
/// pool_address = "HJPjoWUrhoZzkNfRpHuieeFk9WcZWjwy6PBjZ81ngndJ"
/// dex = "orca"
/// token_a_mint = "So11111111111111111111111111111111111111112"
/// token_b_mint = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"
/// range_lower_pct = "10.0"
/// range_upper_pct = "10.0"
/// rebalance_strategy = "range_shift"
/// compound_fees = true
/// compound_threshold_usd = "25.00"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpConfig {
    /// Whether LP strategy is enabled.
    pub enabled: bool,
    /// On-chain address of the liquidity pool.
    pub pool_address: String,
    /// DEX protocol hosting the pool.
    pub dex: DexSource,
    /// Mint address of the first token in the pair.
    pub token_a_mint: String,
    /// Mint address of the second token in the pair.
    pub token_b_mint: String,
    /// Strategy for handling out-of-range positions.
    /// Default: Hold (do nothing).
    #[serde(default = "default_rebalance_strategy")]
    pub rebalance_strategy: RebalanceStrategyConfig,
    /// Lower bound of position range as percentage below current price.
    /// E.g., 10.0 means 10% below current price.
    pub range_lower_pct: Decimal,
    /// Upper bound of position range as percentage above current price.
    /// E.g., 10.0 means 10% above current price.
    pub range_upper_pct: Decimal,
    /// Percentage deviation from target range to trigger rebalance.
    /// Default: 5%.
    #[serde(default = "default_rebalance_threshold_pct")]
    pub rebalance_threshold_pct: Decimal,
    /// Maximum slippage for swap transactions in basis points.
    /// Range: 0-1000 (0% to 10%). Default: 50 (0.5%).
    #[serde(default = "default_max_slippage_bps")]
    pub max_slippage_bps: u32,
    /// Whether to automatically compound earned fees back into position.
    /// Default: true.
    #[serde(default = "default_compound_fees")]
    pub compound_fees: bool,
    /// Minimum accumulated fee value (in USD) before compounding.
    /// Prevents compounding tiny amounts. Default: $10.
    #[serde(default = "default_compound_threshold")]
    pub compound_threshold_usd: Decimal,
    /// Seconds between position monitoring checks.
    /// Lower = more responsive but higher RPC load. Default: 60.
    #[serde(default = "default_monitor_interval_secs")]
    pub monitor_interval_secs: u64,
    /// Auto-exit configuration for automatic position closure on IL breach.
    /// Optional; disabled if not specified.
    #[serde(default)]
    pub auto_exit: Option<LpAutoExitConfig>,
    /// Performance fee configuration for LP-as-a-Service.
    #[serde(default)]
    pub performance_fee: Option<PerformanceFeeConfig>,
}

/// Configuration for performance-based fees.
///
/// Instead of SaaS subscription tiers, charges a percentage of net yield
/// (fees earned minus IL) during fee collection events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceFeeConfig {
    /// Fee rate (e.g., 0.10 = 10%).
    pub fee_rate: Decimal,
    /// Service wallet public key (base58) to receive fees.
    pub service_wallet: String,
    /// Skip fee transfer if calculated amount is below this dust threshold.
    pub min_fee_amount: Decimal,
    /// If false, only charge when net yield > 0 (fees > IL).
    pub charge_during_il: bool,
}

impl Default for PerformanceFeeConfig {
    fn default() -> Self {
        Self {
            fee_rate: rust_decimal_macros::dec!(0.10),
            service_wallet: String::new(),
            min_fee_amount: rust_decimal_macros::dec!(0.001),
            charge_during_il: false,
        }
    }
}

/// Configuration for automatic LP position exit on IL threshold breach.
///
/// # WARNING: DANGEROUS FEATURE
///
/// Auto-exit will automatically close positions when IL exceeds thresholds.
/// This realizes impermanent loss permanently and cannot be undone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpAutoExitConfig {
    /// Master enable switch. Default is false.
    #[serde(default)]
    pub enabled: bool,
    /// IL ratio threshold for auto-exit (e.g., -0.20 = 20% IL).
    /// Must be negative and more severe than -0.15.
    #[serde(default = "default_auto_exit_il_threshold")]
    pub il_exit_threshold: Decimal,
    /// Net loss threshold for auto-exit (e.g., -0.25 = 25% loss).
    /// Must be negative.
    #[serde(default = "default_auto_exit_net_loss_threshold")]
    pub net_loss_exit_threshold: Decimal,
    /// If true, require Telegram confirmation before closing.
    #[serde(default = "default_true")]
    pub require_confirmation: bool,
    /// Timeout in seconds for confirmation (default 300s = 5 min).
    #[serde(default = "default_auto_exit_timeout")]
    pub confirmation_timeout_secs: u64,
    /// Cooldown between auto-exit attempts per position (default 600s).
    #[serde(default = "default_auto_exit_cooldown")]
    pub cooldown_secs: u64,
    /// Maximum auto-exits per day (0 = unlimited, default 3).
    #[serde(default = "default_auto_exit_daily_limit")]
    pub daily_exit_limit: u32,
    /// Position IDs to exclude from auto-exit.
    #[serde(default)]
    pub excluded_positions: Vec<String>,
}

fn default_auto_exit_il_threshold() -> Decimal {
    Decimal::new(-20, 2) // -20% IL
}

fn default_auto_exit_net_loss_threshold() -> Decimal {
    Decimal::new(-25, 2) // -25% net loss
}

fn default_auto_exit_timeout() -> u64 {
    300 // 5 minutes
}

fn default_auto_exit_cooldown() -> u64 {
    600 // 10 minutes
}

fn default_auto_exit_daily_limit() -> u32 {
    3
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

/// Strategy for handling LP positions that go out of range.
///
/// When price moves outside the position's range, the position stops earning
/// fees. This setting controls how to respond.
///
/// ## Variants
/// - `Hold`: Do nothing; wait for price to return to range.
/// - `Rebalance`: Close position and open new one at current price.
/// - `RangeShift`: Shift the range bounds to recenter around current price.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RebalanceStrategyConfig {
    /// Do nothing when out of range. Wait for price to return.
    /// Lowest cost but may miss fee opportunities.
    Hold,
    /// Close the position and open a new one centered at current price.
    /// Realizes any impermanent loss but restarts fee earning.
    Rebalance,
    /// Shift the range bounds to recenter around current price.
    /// May require token swaps to rebalance holdings.
    RangeShift,
}

/// Configuration for Dollar-Cost Averaging (DCA) strategy.
///
/// DCA spreads investment over time by making regular purchases at fixed intervals,
/// reducing the impact of volatility on the average purchase price.
#[derive(Debug, Clone, Deserialize)]
pub struct DcaConfig {
    /// Whether this strategy is enabled.
    pub enabled: bool,
    /// Trading pair in "BASE/QUOTE" format (e.g., "SOL/USDC").
    pub pair: String,
    /// Amount in USD to purchase each interval.
    pub purchase_amount_usd: Decimal,
    /// Seconds between each DCA purchase (minimum 60).
    pub interval_secs: u64,
    /// Seed budget in USD. Strategy stops when exhausted.
    pub seed_budget_usd: Decimal,
    /// Maximum price (USD) to execute a purchase. Skip if price exceeds this.
    pub max_price_usd: Option<Decimal>,
    /// Minimum price (USD) to execute a purchase. Skip if price is below this.
    pub min_price_usd: Option<Decimal>,
    /// Whether to use Jito bundles for MEV protection.
    #[serde(default)]
    pub use_jito: bool,
    /// Tip amount in lamports when using Jito bundles.
    #[serde(default = "default_dca_jito_tip")]
    pub jito_tip_lamports: u64,
}

fn default_dca_jito_tip() -> u64 {
    10_000
}

/// Configuration for risk management and circuit breakers.
///
/// The RiskGate checks these limits before every order placement. If any limit
/// is breached, the order is rejected and a circuit breaker may be triggered.
///
/// ## Parameters
/// - `max_drawdown_pct`: Maximum portfolio drawdown before halting. Range: 0-100. Required.
/// - `max_position_pct`: Maximum single position as % of portfolio. Range: 0-100. Required.
/// - `daily_loss_limit_usd`: Maximum daily loss in USD. Required.
/// - `max_open_orders`: Maximum concurrent open orders. Default: 50.
/// - `circuit_breaker_cooldown_secs`: Cooldown after circuit breaker trips. Default: 300.
///
/// ## Validation
/// - max_drawdown_pct must be between 0 and 100
///
/// ## Example TOML
/// ```toml
/// [risk]
/// max_drawdown_pct = "15.0"
/// max_position_pct = "25.0"
/// daily_loss_limit_usd = "500.0"
/// max_open_orders = 100
/// circuit_breaker_cooldown_secs = 600
/// ```
#[derive(Debug, Deserialize)]
pub struct RiskConfig {
    /// Maximum portfolio drawdown percentage before halting all trading.
    /// Range: 0-100. E.g., 15.0 means halt at 15% drawdown from peak.
    pub max_drawdown_pct: Decimal,
    /// Maximum single position size as percentage of total portfolio.
    /// Range: 0-100. Prevents over-concentration in one asset.
    pub max_position_pct: Decimal,
    /// Maximum allowed loss per day in USD.
    /// Trading halts when daily losses exceed this limit.
    pub daily_loss_limit_usd: Decimal,
    /// Maximum number of concurrent open orders across all strategies.
    /// Default: 50. Higher values may increase exchange rate limits.
    #[serde(default = "default_max_open_orders")]
    pub max_open_orders: u32,
    /// Seconds to wait after circuit breaker trips before resuming.
    /// Default: 300 (5 minutes).
    #[serde(default = "default_cooldown")]
    pub circuit_breaker_cooldown_secs: u64,
}

fn default_max_open_orders() -> u32 {
    50
}

fn default_cooldown() -> u64 {
    300
}

/// Configuration for Telegram bot notifications.
///
/// Enables trade alerts, error notifications, and daily P&L reports via Telegram.
/// Requires a bot token from @BotFather and the target chat ID.
///
/// ## Parameters
/// - `bot_token`: Telegram bot API token from @BotFather. Required.
/// - `chat_id`: Target chat/channel ID for messages. Required.
/// - `alert_on_trade`: Send notification for each trade. Default: true.
/// - `alert_on_error`: Send notification on errors. Default: true.
/// - `daily_report_hour_utc`: Hour (0-23 UTC) to send daily P&L report. Default: 0.
///
/// ## Example TOML
/// ```toml
/// [telegram]
/// bot_token = "${TELEGRAM_BOT_TOKEN}"
/// chat_id = -1001234567890
/// alert_on_trade = true
/// alert_on_error = true
/// daily_report_hour_utc = 8
/// ```
#[derive(Debug, Deserialize)]
pub struct TelegramConfig {
    /// Telegram bot API token from @BotFather.
    /// Use environment variable interpolation: "${TELEGRAM_BOT_TOKEN}".
    pub bot_token: String,
    /// Chat ID to send messages to.
    /// Use @userinfobot or @getidsbot to find your chat ID.
    /// Negative IDs for groups/channels, positive for direct messages.
    pub chat_id: i64,
    /// Whether to send a notification for each executed trade.
    /// Default: true.
    #[serde(default = "default_true")]
    pub alert_on_trade: bool,
    /// Whether to send a notification when errors occur.
    /// Default: true.
    #[serde(default = "default_true")]
    pub alert_on_error: bool,
    /// Hour of day (0-23 UTC) to send daily P&L summary.
    /// Default: 0 (midnight UTC).
    #[serde(default = "default_report_hour")]
    pub daily_report_hour_utc: u8,
}

fn default_true() -> bool {
    true
}

fn default_report_hour() -> u8 {
    0
}

/// Configuration for Discord webhook notifications.
#[derive(Debug, Clone, Deserialize)]
pub struct DiscordConfig {
    /// Whether Discord notifications are active.
    #[serde(default)]
    pub enabled: bool,
    /// Discord webhook URL.
    pub webhook_url: Option<String>,
    /// Embed color for info alerts (decimal). Default: 3447003 (blue).
    #[serde(default = "default_discord_color_info")]
    pub color_info: u32,
    /// Embed color for warning alerts. Default: 16776960 (yellow).
    #[serde(default = "default_discord_color_warning")]
    pub color_warning: u32,
    /// Embed color for critical alerts. Default: 15158332 (red).
    #[serde(default = "default_discord_color_critical")]
    pub color_critical: u32,
    /// User/role ID to @mention on critical alerts.
    pub mention_on_critical: Option<String>,
    /// Bot username shown in Discord.
    #[serde(default = "default_discord_username")]
    pub username: String,
    /// Bot avatar URL.
    pub avatar_url: Option<String>,
}

fn default_discord_color_info() -> u32 {
    3447003 // Blue (#3498DB)
}

fn default_discord_color_warning() -> u32 {
    16776960 // Yellow (#FFFF00)
}

fn default_discord_color_critical() -> u32 {
    15158332 // Red (#E74C3C)
}

fn default_discord_username() -> String {
    "Flowpilot".into()
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            color_info: default_discord_color_info(),
            color_warning: default_discord_color_warning(),
            color_critical: default_discord_color_critical(),
            mention_on_critical: None,
            username: default_discord_username(),
            avatar_url: None,
        }
    }
}

/// Configuration for Slack webhook notifications.
#[derive(Debug, Clone, Deserialize)]
pub struct SlackConfig {
    /// Whether Slack notifications are active.
    #[serde(default)]
    pub enabled: bool,
    /// Slack incoming webhook URL.
    pub webhook_url: Option<String>,
    /// Channel override (optional, webhook default used if not set).
    pub channel: Option<String>,
    /// Bot username shown in Slack.
    #[serde(default = "default_slack_username")]
    pub username: String,
    /// Emoji icon for the bot.
    #[serde(default = "default_slack_icon_emoji")]
    pub icon_emoji: String,
    /// Whether to use @channel on critical alerts.
    #[serde(default)]
    pub mention_channel_on_critical: bool,
}

fn default_slack_username() -> String {
    "Flowpilot".into()
}

fn default_slack_icon_emoji() -> String {
    ":chart_with_upwards_trend:".into()
}

impl Default for SlackConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            channel: None,
            username: default_slack_username(),
            icon_emoji: default_slack_icon_emoji(),
            mention_channel_on_critical: false,
        }
    }
}

/// Preset webhook formats for common integrations.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WebhookPreset {
    /// PagerDuty Events API v2.
    PagerDuty,
    /// Datadog Events API.
    Datadog,
    /// Custom JSON payload using template.
    #[default]
    Custom,
}

/// Severity filter for webhook routing.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum WebhookSeverityFilter {
    /// Info level and above (default).
    #[default]
    Info,
    /// Warning level and critical severity.
    Warning,
    /// Critical severity only.
    Critical,
}

/// Configuration for generic webhook notifications.
#[derive(Debug, Clone, Deserialize)]
pub struct WebhookConfig {
    /// Whether this webhook is active.
    #[serde(default)]
    pub enabled: bool,
    /// Webhook endpoint URL.
    pub url: Option<String>,
    /// Preset format to use.
    #[serde(default)]
    pub preset: WebhookPreset,
    /// PagerDuty routing key (required for PagerDuty preset).
    pub routing_key: Option<String>,
    /// Datadog API key (required for Datadog preset).
    pub api_key: Option<String>,
    /// Custom HTTP headers.
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
    /// Custom JSON template for Custom preset.
    pub template: Option<String>,
    /// Minimum severity to trigger this webhook.
    #[serde(default)]
    pub min_severity: WebhookSeverityFilter,
    /// Source identifier for the alert.
    #[serde(default = "default_webhook_source")]
    pub source: String,
}

fn default_webhook_source() -> String {
    "flowpilot".into()
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: None,
            preset: WebhookPreset::Custom,
            routing_key: None,
            api_key: None,
            headers: std::collections::HashMap::new(),
            template: None,
            min_severity: WebhookSeverityFilter::Info,
            source: default_webhook_source(),
        }
    }
}

/// Configuration for all notification channels.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct NotificationsConfig {
    /// Discord webhook configuration.
    #[serde(default)]
    pub discord: DiscordConfig,
    /// Slack webhook configuration.
    #[serde(default)]
    pub slack: SlackConfig,
    /// Generic webhooks (PagerDuty, Datadog, custom).
    #[serde(default)]
    pub webhooks: Vec<WebhookConfig>,
}

/// Configuration for centralized exchange (CEX) connections.
///
/// Used for grid trading strategies that execute on centralized exchanges.
/// Currently supports Crypto.com Exchange API.
///
/// ## Parameters
/// - `api_key`: Exchange API key. Required.
/// - `secret_key`: Exchange API secret. Required.
/// - `testnet`: Use testnet/sandbox environment. Default: false.
/// - `recv_window_ms`: Request validity window in milliseconds. Default: 5000.
/// - `base_url`: REST API base URL. Default: Crypto.com production.
/// - `ws_url`: WebSocket URL for market data. Default: Crypto.com production.
///
/// ## Security
/// - Store credentials in .env file and use interpolation: "${CEX_API_KEY}"
/// - Never commit API keys to version control
///
/// ## Example TOML
/// ```toml
/// [cex]
/// api_key = "${CEX_API_KEY}"
/// secret_key = "${CEX_SECRET_KEY}"
/// testnet = false
/// recv_window_ms = 5000
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct CexConfig {
    /// Exchange API key for authentication.
    /// Use environment variable interpolation: "${CEX_API_KEY}".
    pub api_key: String,
    /// Exchange API secret for request signing.
    /// Use environment variable interpolation: "${CEX_SECRET_KEY}".
    pub secret_key: String,
    /// Whether to use testnet/sandbox environment.
    /// Default: false (production).
    #[serde(default)]
    pub testnet: bool,
    /// Request validity window in milliseconds.
    /// Requests older than this are rejected. Default: 5000ms.
    #[serde(default = "default_recv_window")]
    pub recv_window_ms: u64,
    /// REST API base URL.
    /// Default: `https://api.crypto.com/exchange/v1`.
    #[serde(default = "default_base_url")]
    pub base_url: String,
    /// WebSocket URL for real-time market data.
    /// Default: "wss://stream.crypto.com/exchange/v1/market".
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

/// Configuration for the web server (REST API + WebSocket).
///
/// Enables HTTP API and real-time WebSocket connections for external integrations.
///
/// ## Parameters
/// - `host`: Host address to bind to. Default: "127.0.0.1".
/// - `port`: Port to listen on. Default: 8080.
/// - `jwt_secret`: Secret key for JWT token signing/verification. Required for auth.
/// - `token_expiry_secs`: JWT token expiry duration in seconds. Default: 3600.
/// - `cors_enabled`: Enable CORS for cross-origin requests. Default: true.
///
/// ## Security
/// - Use a strong, random jwt_secret in production
/// - Store jwt_secret in .env and use interpolation: "${JWT_SECRET}"
/// - Consider binding to 127.0.0.1 and using a reverse proxy for production
///
/// ## Example TOML
/// ```toml
/// [web]
/// host = "127.0.0.1"
/// port = 8080
/// jwt_secret = "${JWT_SECRET}"
/// token_expiry_secs = 3600
/// cors_enabled = true
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct WebConfig {
    /// Host address to bind to.
    /// Default: "127.0.0.1" (localhost only).
    #[serde(default = "default_web_host")]
    pub host: String,
    /// Port to listen on.
    /// Default: 8080.
    #[serde(default = "default_web_port")]
    pub port: u16,
    /// JWT secret for token signing/verification.
    /// Use a strong, random string in production.
    pub jwt_secret: Option<String>,
    /// Token expiry duration in seconds.
    /// Default: 3600 (1 hour).
    #[serde(default = "default_token_expiry")]
    pub token_expiry_secs: u64,
    /// Enable CORS for cross-origin requests.
    /// Default: true (for development convenience).
    #[serde(default = "default_cors_enabled")]
    pub cors_enabled: bool,
}

fn default_web_host() -> String {
    "127.0.0.1".into()
}

fn default_web_port() -> u16 {
    8080
}

fn default_token_expiry() -> u64 {
    3600
}

fn default_cors_enabled() -> bool {
    true
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            host: default_web_host(),
            port: default_web_port(),
            jwt_secret: None,
            token_expiry_secs: default_token_expiry(),
            cors_enabled: default_cors_enabled(),
        }
    }
}

/// Configuration for Solana blockchain connection.
///
/// Required for arbitrage and LP strategies that operate on Solana DEXes.
/// Includes RPC endpoints, wallet keypair, and Jito integration.
///
/// ## Parameters
/// - `rpc_url`: Solana RPC endpoint URL. Required.
/// - `ws_url`: WebSocket URL for subscriptions. Optional; derived from rpc_url if omitted.
/// - `keypair_path`: Path to wallet keypair JSON file. Required.
/// - `jito_block_engine_url`: Jito block engine URL. Default: mainnet.
/// - `commitment`: Transaction commitment level. Default: "confirmed".
///
/// ## Security
/// - Never commit keypair files to version control
/// - Use appropriate file permissions (chmod 600) on keypair files
///
/// ## Example TOML
/// ```toml
/// [solana]
/// rpc_url = "https://api.mainnet-beta.solana.com"
/// ws_url = "wss://api.mainnet-beta.solana.com"
/// keypair_path = "/path/to/keypair.json"
/// commitment = "confirmed"
/// jito_block_engine_url = "https://mainnet.block-engine.jito.wtf"
/// ```
#[derive(Debug, Deserialize)]
pub struct SolanaConfig {
    /// Solana RPC endpoint URL.
    /// Use a reliable RPC provider for production (Helius, Triton, etc.).
    pub rpc_url: String,
    /// WebSocket URL for real-time subscriptions.
    /// If omitted, derived from rpc_url by replacing https with wss.
    pub ws_url: Option<String>,
    /// Path to the wallet keypair JSON file.
    /// This wallet will sign and pay for all transactions.
    pub keypair_path: String,
    /// Jito block engine URL for MEV-protected transactions.
    /// Default: `https://mainnet.block-engine.jito.wtf`.
    #[serde(default = "default_jito_url")]
    pub jito_block_engine_url: String,
    /// Transaction commitment level.
    /// Options: "processed", "confirmed", "finalized".
    /// Default: "confirmed" (good balance of speed and reliability).
    #[serde(default = "default_commitment")]
    pub commitment: String,
}

fn default_jito_url() -> String {
    "https://mainnet.block-engine.jito.wtf".into()
}

fn default_commitment() -> String {
    "confirmed".into()
}

/// Configuration for the signal-driven alpha trading strategy.
///
/// Scans Jupiter/DexScreener for trending tokens, checks safety via Tokensafe,
/// and executes swaps via Jupiter Ultra API. Designed for micro-capital portfolios ($20+).
#[derive(Debug, Clone, Deserialize)]
pub struct AlphaConfig {
    /// Whether the alpha strategy is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Seconds between scanning cycles.
    #[serde(default = "default_alpha_scan_interval")]
    pub scan_interval_secs: u64,
    /// Maximum simultaneous open positions.
    #[serde(default = "default_alpha_max_positions")]
    pub max_positions: usize,
    /// USD amount per position.
    #[serde(default = "default_alpha_position_size")]
    pub position_size_usd: Decimal,
    /// Seed USD budget.
    #[serde(default = "default_alpha_seed_budget")]
    pub seed_budget_usd: Decimal,
    /// Minimum liquidity in USD.
    #[serde(default = "default_alpha_min_liquidity")]
    pub min_liquidity_usd: f64,
    /// Minimum 24h volume in USD.
    #[serde(default = "default_alpha_min_volume")]
    pub min_volume_24h: f64,
    /// Minimum 1h price change (%).
    #[serde(default = "default_alpha_min_price_change")]
    pub min_price_change_1h: f64,
    /// Maximum Tokensafe risk score (0-100).
    #[serde(default = "default_alpha_max_risk_score")]
    pub max_risk_score: u32,
    /// Trailing stop-loss percentage from peak.
    #[serde(default = "default_alpha_trailing_stop")]
    pub trailing_stop_pct: Decimal,
    /// Take-profit percentage.
    #[serde(default = "default_alpha_take_profit")]
    pub take_profit_pct: Decimal,
    /// Maximum hours to hold a position.
    #[serde(default = "default_alpha_max_age")]
    pub max_position_age_hours: u64,
    /// Tokensafe API base URL.
    #[serde(default = "default_alpha_tokensafe_url")]
    pub tokensafe_url: String,
    /// Jupiter API key (optional; uses lite-api without).
    pub jupiter_api_key: Option<String>,
    /// Position data directory.
    #[serde(default = "default_alpha_data_dir")]
    pub data_dir: String,
    /// Whether Tokensafe safety checks are enabled.
    /// When false, safety gate is bypassed (suitable for paper mode / when Tokensafe is unavailable).
    #[serde(default = "default_true")]
    pub tokensafe_enabled: bool,
}

fn default_alpha_scan_interval() -> u64 {
    300
}
fn default_alpha_max_positions() -> usize {
    4
}
fn default_alpha_position_size() -> Decimal {
    rust_decimal_macros::dec!(5.00)
}
fn default_alpha_seed_budget() -> Decimal {
    rust_decimal_macros::dec!(20.00)
}
fn default_alpha_min_liquidity() -> f64 {
    10_000.0
}
fn default_alpha_min_volume() -> f64 {
    5_000.0
}
fn default_alpha_min_price_change() -> f64 {
    2.0
}
fn default_alpha_max_risk_score() -> u32 {
    30
}
fn default_alpha_trailing_stop() -> Decimal {
    rust_decimal_macros::dec!(15.0)
}
fn default_alpha_take_profit() -> Decimal {
    rust_decimal_macros::dec!(100.0)
}
fn default_alpha_max_age() -> u64 {
    48
}
fn default_alpha_tokensafe_url() -> String {
    "http://localhost:3000".into()
}
fn default_alpha_data_dir() -> String {
    "data".into()
}

/// Configuration for the edge trading strategy.
///
/// On-chain limit orders (Jupiter Trigger API) for exits, multi-source signal
/// scoring, triple safety gate, graduated take-profit tiers, and optional
/// copy trading from smart-money wallets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeConfig {
    /// Whether the edge strategy is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,

    // ── Scanning ──
    /// Seconds between scanning cycles.
    #[serde(default = "default_edge_scan_interval")]
    pub scan_interval_secs: u64,
    /// Seconds between fast ticks (price updates, trailing stops, trigger fills).
    #[serde(default = "default_edge_fast_tick_secs")]
    pub fast_tick_secs: u64,
    /// Fast ticks between Telegram portfolio summaries. 0 = disabled.
    #[serde(default = "default_edge_telegram_summary_ticks")]
    pub telegram_summary_interval_ticks: u64,
    /// Maximum simultaneous open positions (legacy; prefer target_position_usd + min/max caps).
    #[serde(default = "default_edge_max_positions")]
    pub max_positions: usize,
    /// Seed USD budget.
    #[serde(default = "default_edge_seed_budget")]
    pub seed_budget_usd: Decimal,

    // ── Dynamic Sizing ──
    /// Reinvest realized profits into effective budget.
    #[serde(default = "default_true")]
    pub compound_profits: bool,
    /// Minimum position size in USD (Jupiter Trigger API minimum is $5).
    #[serde(default = "default_edge_min_position_usd")]
    pub min_position_usd: Decimal,
    /// Maximum position size in USD.
    #[serde(default = "default_edge_max_position_usd")]
    pub max_position_usd: Decimal,
    /// Maximum percentage of pool liquidity for a single position.
    #[serde(default = "default_edge_max_position_liquidity_pct")]
    pub max_position_liquidity_pct: f64,
    /// Target USD per position; when > 0, dynamically computes max_positions.
    #[serde(default)]
    pub target_position_usd: Decimal,
    /// Minimum number of concurrent positions (floor for dynamic sizing).
    #[serde(default = "default_edge_min_positions")]
    pub min_positions: usize,
    /// Maximum number of concurrent positions (cap for dynamic sizing).
    #[serde(default = "default_edge_max_positions_cap")]
    pub max_positions_cap: usize,
    /// Minimum exit order size in USD (Jupiter Trigger API minimum).
    #[serde(default = "default_edge_min_exit_order_usd")]
    pub min_exit_order_usd: Decimal,

    // ── Signal quality ──
    /// Minimum multi-factor signal score (0.0 - 1.0) to consider a candidate.
    #[serde(default = "default_edge_min_signal_score")]
    pub min_signal_score: f64,
    /// Minimum signal score for scanner/noise sources (JupiterRecent, JupiterTopTraded,
    /// DexScreenerNewListing, DexScreenerBoosted). Higher bar than min_signal_score
    /// since these are lagging indicators that frequently surface low-quality tokens.
    #[serde(default = "default_scanner_min_signal_score")]
    pub scanner_min_signal_score: f64,
    /// Minimum liquidity in USD.
    #[serde(default = "default_edge_min_liquidity")]
    pub min_liquidity_usd: f64,
    /// Minimum 24h volume in USD.
    #[serde(default = "default_edge_min_volume")]
    pub min_volume_24h: f64,
    /// Minimum 1h price change (%).
    #[serde(default = "default_edge_min_price_change")]
    pub min_price_change_1h: f64,
    /// Maximum Tokensafe risk score (0-100).
    #[serde(default = "default_edge_max_risk_score")]
    pub max_risk_score: u32,

    // ── Exit strategy (on-chain Trigger orders) ──
    /// Trailing stop-loss percentage from peak.
    #[serde(default = "default_edge_trailing_stop")]
    pub trailing_stop_pct: Decimal,
    /// Wider trailing stop for PumpFunGraduated positions (post-graduation dump tolerance).
    #[serde(default = "default_edge_pumpfun_trailing_stop")]
    pub pumpfun_trailing_stop_pct: Decimal,
    /// Take-profit tier 1: sell 33% at this % gain.
    #[serde(default = "default_edge_tp1")]
    pub take_profit_tier1_pct: Decimal,
    /// Take-profit tier 2: sell 50% of remainder at this % gain.
    #[serde(default = "default_edge_tp2")]
    pub take_profit_tier2_pct: Decimal,
    /// Take-profit tier 3: sell all remaining at this % gain.
    #[serde(default = "default_edge_tp3")]
    pub take_profit_tier3_pct: Decimal,
    /// Pump.fun token TP tier 1 — faster profit-locking for volatile pump graduates.
    #[serde(default = "default_pump_tp1")]
    pub pump_take_profit_tier1_pct: Decimal,
    /// Pump.fun token TP tier 2.
    #[serde(default = "default_pump_tp2")]
    pub pump_take_profit_tier2_pct: Decimal,
    /// Pump.fun token TP tier 3.
    #[serde(default = "default_pump_tp3")]
    pub pump_take_profit_tier3_pct: Decimal,
    /// Fee buffer percentage added to TP thresholds to ensure net profit after fees.
    #[serde(default = "default_tp_fee_buffer_pct")]
    pub tp_fee_buffer_pct: Decimal,
    /// Maximum hours to hold a position before force-closing.
    #[serde(default = "default_edge_max_age")]
    pub max_position_age_hours: u64,
    /// Hard stop-loss: force-sell if price drops this % below entry. 0 = disabled.
    #[serde(default = "default_edge_hard_stop_loss")]
    pub hard_stop_loss_pct: Decimal,
    /// Hour (0-23 UTC) to send daily P&L summary. Set to 255 to disable.
    #[serde(default = "default_edge_daily_summary_hour")]
    pub daily_summary_hour_utc: u8,

    // ── Risk ──
    /// Circuit breaker: halt new entries at this % portfolio drawdown.
    #[serde(default = "default_edge_circuit_breaker")]
    pub circuit_breaker_pct: Decimal,
    /// Slippage for normal entries and take-profit exits (bps).
    #[serde(default = "default_edge_slippage_entry")]
    pub slippage_entry_bps: u16,
    /// Slippage for trailing stop and normal exits (bps).
    #[serde(default = "default_edge_slippage_exit")]
    pub slippage_exit_bps: u16,
    /// Slippage for emergency exits: hard stop, age expired, force-sell, gas topup (bps).
    #[serde(default = "default_edge_slippage_emergency")]
    pub slippage_emergency_bps: u16,
    /// Slippage for on-chain trigger orders (Jupiter Trigger API) in bps.
    #[serde(default = "default_edge_trigger_slippage")]
    pub trigger_slippage_bps: u16,
    /// Hours until trigger orders auto-expire. 0 = never expire.
    #[serde(default = "default_edge_trigger_expiry")]
    pub trigger_order_expiry_hours: u64,
    /// Minimum Shield severity that blocks entry: "warn", "error", or "danger".
    #[serde(default = "default_edge_shield_block_severity")]
    pub shield_block_severity: String,

    // ── Copy trading ──
    /// Enable copy trading from smart-money wallets.
    #[serde(default)]
    pub copy_trade_enabled: bool,
    /// Smart-money wallet addresses to copy.
    #[serde(default)]
    pub copy_wallets: Vec<String>,
    /// Fixed USD amount per copy-trade signal.
    #[serde(default = "default_edge_copy_amount")]
    pub copy_fixed_amount_usd: Decimal,
    /// Enable dynamic wallet discovery from kolscan.io leaderboard.
    #[serde(default)]
    pub wallet_discovery_enabled: bool,
    /// Number of top KOL wallets to follow from the leaderboard.
    #[serde(default = "default_wallet_discovery_top_n")]
    pub wallet_discovery_top_n: usize,
    /// How often (hours) to refresh the wallet list from kolscan.io.
    #[serde(default = "default_wallet_discovery_refresh_hours")]
    pub wallet_discovery_refresh_hours: u64,

    // ── Safety ──
    /// Minimum token age in hours (reject tokens younger than this).
    #[serde(default = "default_edge_min_token_age_hours")]
    pub min_token_age_hours: f64,
    /// Absolute floor SOL balance — halt everything if below this.
    #[serde(default = "default_edge_min_sol_reserve")]
    pub min_sol_reserve: Decimal,
    /// Enable automatic USDC → SOL gas top-up when balance drops below dynamic threshold.
    #[serde(default)]
    pub gas_topup_enabled: bool,
    /// Estimated SOL cost per swap transaction (base + priority fees).
    #[serde(default = "default_edge_est_sol_per_trade")]
    pub est_sol_per_trade: Decimal,
    /// Number of trades' worth of SOL to trigger gas topup.
    /// Topup fires when balance < est_sol_per_trade * this value.
    #[serde(default = "default_edge_gas_topup_runway")]
    pub gas_topup_runway_trades: u32,

    // ── Mode ──
    /// Paper trading mode — derived from top-level `mode` field.
    ///
    /// Do NOT set this in `[edge]` TOML — it is overwritten by
    /// `AppConfig::sync_paper_mode()` during config load. The top-level
    /// `mode = "paper"` or `mode = "live"` is the single source of truth.
    /// Default: true (safe fallback if sync is somehow skipped).
    #[serde(default = "default_true")]
    pub paper_mode: bool,

    // ── APIs ──
    /// Jupiter API key (optional; uses lite-api without).
    pub jupiter_api_key: Option<String>,
    /// Helius API key (for copy trading / enhanced transactions).
    pub helius_api_key: Option<String>,
    /// Position data directory.
    #[serde(default = "default_edge_data_dir")]
    pub data_dir: String,

    // ── Jito + Speed Layer ──
    /// Whether Jito bundle execution is enabled for pump.fun entries.
    #[serde(default)]
    pub jito_enabled: bool,
    /// Base Jito tip in lamports (0.0001 SOL = 100_000 lamports).
    #[serde(default = "default_jito_tip_lamports")]
    pub jito_tip_lamports: u64,
    /// Maximum Jito retries before falling back to Jupiter Ultra.
    #[serde(default = "default_jito_max_retries")]
    pub jito_max_retries: u32,
    /// Scout buy amount in USD for pump.fun candidates.
    #[serde(default = "default_scout_buy_usd")]
    pub scout_buy_usd: Decimal,

    // ── On-Chain Intelligence ──
    /// Whether dev wallet intelligence is enabled.
    #[serde(default = "default_true")]
    pub dev_intel_enabled: bool,
    /// Whether holder concentration analysis is enabled.
    #[serde(default = "default_true")]
    pub holder_intel_enabled: bool,
    /// Maximum creator deployments in 24h before rejecting.
    #[serde(default = "default_max_creator_deploys")]
    pub max_creator_deploys_24h: u32,
    /// Maximum top-1 holder percentage before rejecting.
    #[serde(default = "default_max_top1_holder_pct")]
    pub max_top1_holder_pct: f64,

    // ── Smart exits ──
    /// Minutes without reaching stagnation_exit_threshold_pct before force-exit. 0 = disabled.
    #[serde(default = "default_edge_stagnation_after_mins")]
    pub stagnation_exit_after_mins: u64,
    /// Minimum P&L% required to avoid stagnation exit.
    #[serde(default = "default_edge_stagnation_threshold")]
    pub stagnation_exit_threshold_pct: Decimal,
    /// Fast stagnation for PumpFunGraduated positions (seconds). 0 = use normal timer.
    /// Pump tokens that haven't gained `stagnation_exit_threshold_pct` within this window
    /// are statistically dead. Default: 180 (3 minutes).
    #[serde(default = "default_scout_stagnation_secs")]
    pub scout_stagnation_secs: u64,

    // ── Quick profit exit ──
    /// Minimum % gain to trigger immediate exit. 0 = disabled (default: 15.0).
    #[serde(default = "default_quick_profit_pct")]
    pub quick_profit_pct: Decimal,
    /// Minimum position age (seconds) before quick profit activates (default: 120).
    #[serde(default = "default_quick_profit_min_age_secs")]
    pub quick_profit_min_age_secs: u64,

    // ── Helius Enhanced WebSocket ──
    /// Enable Helius Enhanced WS for real-time copy wallet monitoring (default: false).
    #[serde(default)]
    pub helius_ws_enabled: bool,

    // ── Capital deployment ──
    /// Percentage of effective budget to keep liquid (not deployed). 0 = fully deploy.
    #[serde(default = "default_edge_deploy_reserve")]
    pub deploy_reserve_pct: Decimal,
    /// Maximum new entries per scan cycle.
    #[serde(default = "default_edge_max_entries")]
    pub max_entries_per_scan: usize,
    /// Cooldown (seconds) after a loss exit before dropping signal bar back to normal.
    #[serde(default = "default_edge_loss_cooldown")]
    pub loss_cooldown_secs: u64,

    // ── Fee economics ──
    /// Estimated round-trip fee in USD (entry + exit swaps). Entries where
    /// fees exceed 40% of position size are skipped. Default: $0.90.
    #[serde(default = "default_edge_est_round_trip_fee")]
    pub est_round_trip_fee_usd: Decimal,

    // ── Smart money confirmation ──
    /// Score multiplier when scanner + smart money agree. Default: 1.5.
    #[serde(default = "default_smart_money_multiplier")]
    pub smart_money_confirmation_multiplier: f64,
    /// TTL seconds for smart money cache. Default: 600 (10 min).
    #[serde(default = "default_smart_money_cache_ttl")]
    pub smart_money_cache_ttl_secs: u64,

    // ── Wallet discovery quality ──
    /// Kolscan timeframe in days (1 or 7). Default: 7 (weekly performers).
    #[serde(default = "default_wallet_discovery_timeframe")]
    pub wallet_discovery_timeframe: u32,
    /// Minimum win rate (0.0-1.0) for discovered wallets. Default: 0.50.
    #[serde(default = "default_wallet_min_win_rate")]
    pub wallet_min_win_rate: f64,

    // ── APIs (external data) ──
    /// Solana Tracker API key for structured wallet discovery.
    pub solana_tracker_api_key: Option<String>,
    /// Moralis API key for bonding curve status checks.
    pub moralis_api_key: Option<String>,

    // ── Bonding curve trading ──
    /// Enable pre-graduation bonding curve trading via PumpPortal.
    #[serde(default)]
    pub curve_trading_enabled: bool,
    /// Scout buy amount in SOL for bonding curve entries.
    #[serde(default = "default_curve_scout_buy_sol")]
    pub curve_scout_buy_sol: Decimal,
    /// Scale-in amount in SOL for confirmed bonding curve winners.
    #[serde(default = "default_curve_scale_in_sol")]
    pub curve_scale_in_sol: Decimal,
    /// Minimum buy volume (SOL) in 5-minute window to trigger entry.
    #[serde(default = "default_curve_min_velocity")]
    pub curve_min_velocity_sol_5m: f64,
    /// Minimum unique buyers in tracking window.
    #[serde(default = "default_curve_min_buyers")]
    pub curve_min_unique_buyers: u32,
    /// Maximum tokens to track simultaneously on the bonding curve.
    #[serde(default = "default_curve_max_tracked")]
    pub curve_max_tracked_tokens: usize,
    /// Tracking window in seconds for velocity computation.
    #[serde(default = "default_curve_tracking_window")]
    pub curve_tracking_window_secs: u64,
    /// Minimum bonding progress (%) to enter. Below = too early.
    #[serde(default = "default_curve_min_bonding_pct")]
    pub curve_min_bonding_pct: f64,
    /// Maximum bonding progress (%) to enter. Above = wait for Jupiter.
    #[serde(default = "default_curve_max_bonding_pct")]
    pub curve_max_bonding_pct: f64,

    // ── Bundler detection ──
    /// Maximum bundler holding percentage before rejecting a token.
    #[serde(default = "default_max_bundler_pct")]
    pub max_bundler_pct: f64,

    // ── Copy trade tuning ──
    /// Seconds between copy trade wallet polls (separate from scan interval).
    #[serde(default = "default_copy_trade_poll_interval")]
    pub copy_trade_poll_interval_secs: u64,
    /// Maximum wallets to poll per copy trade cycle (rate limit protection).
    #[serde(default = "default_copy_trade_max_wallets")]
    pub copy_trade_max_wallets_per_cycle: usize,

    // ── Dump detection ──
    /// Enable real-time dump detection on held positions.
    #[serde(default = "default_true")]
    pub dump_detect_enabled: bool,
    /// Single sell > this % of pool liquidity triggers emergency exit.
    #[serde(default = "default_dump_sell_threshold")]
    pub dump_sell_threshold_pct: f64,
    /// Window (seconds) for dump pattern detection (3+ sells from same wallet).
    #[serde(default = "default_dump_pattern_window")]
    pub dump_pattern_window_secs: u64,

    // ── Scout hardening ──
    /// Pre-screen scout entries with intel before buying (default: true).
    /// Set false at Tier 2+ budgets where speed > accuracy.
    #[serde(default = "default_true")]
    pub scout_pre_screen: bool,

    // ── Adaptive feedback ──
    /// Progressive position reduction during session drawdowns (default: true).
    #[serde(default = "default_true")]
    pub adaptive_drawdown_scaling: bool,
    /// Kelly criterion position sizing from rolling trade history (default: true).
    /// Safety guard: only activates after `kelly_min_trades` closed trades.
    #[serde(default = "default_true")]
    pub kelly_enabled: bool,
    /// Minimum closed trades before Kelly activates (default: 10).
    #[serde(default = "default_kelly_min_trades")]
    pub kelly_min_trades: u32,
    /// Adaptive wallet ranking by cumulative P&L (default: true).
    /// Safety guard: only activates after `adaptive_wallet_min_entries` entries per wallet.
    #[serde(default = "default_true")]
    pub adaptive_wallets: bool,
    /// Minimum wallet entries before ranking applies (default: 3).
    #[serde(default = "default_adaptive_wallet_min_entries")]
    pub adaptive_wallet_min_entries: u32,
    /// Adaptive source quality weighting (default: true).
    /// Safety guard: only activates after `adaptive_source_min_trades` trades per source.
    #[serde(default = "default_true")]
    pub adaptive_source_weights: bool,
    /// Minimum trades per source before weight adjusts (default: 20).
    #[serde(default = "default_adaptive_source_min_trades")]
    pub adaptive_source_min_trades: u32,

    // ── Wave analysis ──
    /// Enable trade-stream wave analysis for entry timing and exit tightening (default: false).
    ///
    /// When enabled, the strategy subscribes to PumpPortal token trade streams per
    /// mint, observes buyer cohort composition and volume acceleration, and uses
    /// that signal to gate entries and tighten trailing stops. Graceful degradation:
    /// if PumpPortal disconnects, trailing stop continues at time-decay tiers.
    #[serde(default)]
    pub wave_analysis_enabled: bool,
    /// Seconds to observe the trade stream before making an entry decision (default: 5).
    ///
    /// Two 2.5-second samples measure volume acceleration. Short enough to not
    /// miss the pump; long enough to see initial sniper vs organic cohort split.
    #[serde(default = "default_wave_observation_secs")]
    pub wave_observation_secs: u64,
    /// Minimum KOL percentage to allow entry (default: 15.0).
    ///
    /// If fewer than this percentage of observed buyers are classified as smart money
    /// (known copy-wallets or proven winners), the entry is skipped.
    #[serde(default = "default_wave_min_kol_pct")]
    pub wave_min_kol_pct: f64,
    /// Maximum sniper percentage before skipping entry (default: 60.0).
    ///
    /// If more than this percentage of observed buyers are classified as snipers
    /// (first 10 buyers in the buy sequence), the entry is skipped.
    #[serde(default = "default_wave_max_sniper_pct")]
    pub wave_max_sniper_pct: f64,

    // ── Micro-budget scanner mode ──
    /// Skip established-token endpoints (Jupiter organic/top/recent), focus on
    /// fresh micro-cap tokens with high upside potential (default: false).
    #[serde(default)]
    pub scanner_micro_mode: bool,
    /// Maximum market cap (USD) for scanner candidates in micro mode (default: 500K).
    #[serde(default = "default_scanner_max_mcap")]
    pub scanner_max_mcap_usd: f64,
    /// Maximum token age (hours) for scanner candidates in micro mode (default: 2.0).
    #[serde(default = "default_scanner_max_age_hours")]
    pub scanner_max_age_hours: f64,
    /// Slots exclusively reserved for Tier 1 signals (graduates + copy trades).
    /// Scanner candidates can only fill slots beyond this reservation (default: 3).
    #[serde(default = "default_tier1_reserved_slots")]
    pub tier1_reserved_slots: usize,
}

impl EdgeConfig {
    /// Compute optimal position sizing based on available budget.
    /// Returns (target_position_usd, max_positions).
    ///
    /// When `target_position_usd > 0`, uses that directly (explicit override).
    /// Otherwise falls back to budget-based tiers:
    /// - <$100: target = min_position_usd ($5), slots = budget / target
    /// - $100-$500: target = $10, slots = budget / target
    /// - $500-$2000: target = $20, slots = budget / target
    /// - $2000+: target = $50, slots = budget / target
    ///
    /// Slots are clamped to \[min_positions, max_positions_cap\].
    /// Deploy reserve is subtracted before calculating slots.
    pub fn auto_scale_positions(&self, budget_usd: Decimal) -> (Decimal, usize) {
        use rust_decimal::prelude::ToPrimitive;
        use rust_decimal_macros::dec;

        let target = if self.target_position_usd > Decimal::ZERO {
            self.target_position_usd
        } else if budget_usd < dec!(100) {
            self.min_position_usd
        } else if budget_usd < dec!(500) {
            dec!(10)
        } else if budget_usd < dec!(2000) {
            dec!(20)
        } else {
            dec!(50)
        };

        // Ensure worst-case exit (hard stop) still clears min_exit_order_usd.
        // E.g. hard_stop=15%, min_exit=$5 → min entry = $5 / 0.85 = $5.88
        let worst_case_pct = dec!(1) - self.hard_stop_loss_pct / dec!(100);
        let min_viable_entry = if worst_case_pct > Decimal::ZERO {
            (self.min_exit_order_usd / worst_case_pct).ceil()
        } else {
            self.min_exit_order_usd
        };
        let target = target.max(min_viable_entry);

        let reserve = budget_usd * self.deploy_reserve_pct / dec!(100);
        let deployable = (budget_usd - reserve).max(Decimal::ZERO);
        let raw_slots = if target > Decimal::ZERO {
            (deployable / target).to_u64().unwrap_or(1) as usize
        } else {
            1
        };
        let slots = raw_slots.clamp(self.min_positions, self.max_positions_cap);

        (target, slots)
    }
}

fn default_edge_scan_interval() -> u64 {
    60
}
fn default_edge_max_positions() -> usize {
    4
}
fn default_edge_seed_budget() -> Decimal {
    rust_decimal_macros::dec!(50.00)
}
fn default_edge_min_signal_score() -> f64 {
    0.3
}
fn default_scanner_min_signal_score() -> f64 {
    0.70
}
fn default_edge_min_liquidity() -> f64 {
    10_000.0
}
fn default_edge_min_volume() -> f64 {
    5_000.0
}
fn default_edge_min_price_change() -> f64 {
    2.0
}
fn default_edge_max_risk_score() -> u32 {
    30
}
fn default_edge_trailing_stop() -> Decimal {
    rust_decimal_macros::dec!(10.0)
}
fn default_edge_pumpfun_trailing_stop() -> Decimal {
    rust_decimal_macros::dec!(15.0)
}
fn default_edge_tp1() -> Decimal {
    rust_decimal_macros::dec!(20.0)
}
fn default_edge_tp2() -> Decimal {
    rust_decimal_macros::dec!(50.0)
}
fn default_edge_tp3() -> Decimal {
    rust_decimal_macros::dec!(200.0)
}
fn default_pump_tp1() -> Decimal {
    rust_decimal_macros::dec!(50)
}
fn default_pump_tp2() -> Decimal {
    rust_decimal_macros::dec!(150)
}
fn default_pump_tp3() -> Decimal {
    rust_decimal_macros::dec!(400)
}
fn default_tp_fee_buffer_pct() -> Decimal {
    rust_decimal_macros::dec!(3)
}
fn default_edge_max_age() -> u64 {
    48
}
fn default_edge_hard_stop_loss() -> Decimal {
    rust_decimal_macros::dec!(15.0)
}
fn default_edge_daily_summary_hour() -> u8 {
    0
}
fn default_edge_circuit_breaker() -> Decimal {
    rust_decimal_macros::dec!(25.0)
}
fn default_edge_slippage_entry() -> u16 {
    100
}
fn default_edge_slippage_exit() -> u16 {
    200
}
fn default_edge_slippage_emergency() -> u16 {
    500
}
fn default_edge_trigger_slippage() -> u16 {
    200
}
fn default_edge_trigger_expiry() -> u64 {
    24
}
fn default_edge_shield_block_severity() -> String {
    "warn".to_string()
}
fn default_edge_copy_amount() -> Decimal {
    rust_decimal_macros::dec!(5.00)
}
fn default_wallet_discovery_top_n() -> usize {
    10
}
fn default_wallet_discovery_refresh_hours() -> u64 {
    4
}

fn default_edge_data_dir() -> String {
    "data/edge".into()
}
fn default_edge_fast_tick_secs() -> u64 {
    2
}
fn default_edge_telegram_summary_ticks() -> u64 {
    150 // 150 × 2s = 5 min
}
fn default_edge_min_position_usd() -> Decimal {
    rust_decimal_macros::dec!(20.00)
}
fn default_edge_max_position_usd() -> Decimal {
    rust_decimal_macros::dec!(500.00)
}
fn default_edge_max_position_liquidity_pct() -> f64 {
    2.0
}
fn default_edge_min_positions() -> usize {
    2
}
fn default_edge_max_positions_cap() -> usize {
    20
}
fn default_edge_min_exit_order_usd() -> Decimal {
    rust_decimal_macros::dec!(10.00)
}
fn default_edge_min_token_age_hours() -> f64 {
    0.25
}
fn default_edge_min_sol_reserve() -> Decimal {
    dec!(0.01)
}
fn default_edge_est_sol_per_trade() -> Decimal {
    dec!(0.005)
}
fn default_edge_gas_topup_runway() -> u32 {
    5
}
fn default_edge_stagnation_after_mins() -> u64 {
    30
}
fn default_edge_stagnation_threshold() -> Decimal {
    rust_decimal_macros::dec!(3.0)
}
fn default_scout_stagnation_secs() -> u64 {
    180
}
fn default_quick_profit_pct() -> Decimal {
    rust_decimal_macros::dec!(15.0)
}
fn default_quick_profit_min_age_secs() -> u64 {
    120
}
fn default_edge_deploy_reserve() -> Decimal {
    rust_decimal_macros::dec!(10.0)
}
fn default_edge_max_entries() -> usize {
    2
}
fn default_edge_loss_cooldown() -> u64 {
    120
}
fn default_jito_tip_lamports() -> u64 {
    100_000 // 0.0001 SOL
}
fn default_jito_max_retries() -> u32 {
    3
}
fn default_scout_buy_usd() -> Decimal {
    rust_decimal_macros::dec!(5.00)
}
fn default_max_creator_deploys() -> u32 {
    25
}
fn default_max_top1_holder_pct() -> f64 {
    40.0
}
fn default_edge_est_round_trip_fee() -> Decimal {
    rust_decimal_macros::dec!(1.50)
}
fn default_smart_money_multiplier() -> f64 {
    1.5
}
fn default_smart_money_cache_ttl() -> u64 {
    600
}
fn default_wallet_discovery_timeframe() -> u32 {
    7
}
fn default_wallet_min_win_rate() -> f64 {
    0.50
}
fn default_curve_scout_buy_sol() -> Decimal {
    dec!(0.005)
}
fn default_curve_scale_in_sol() -> Decimal {
    dec!(0.03)
}
fn default_curve_min_velocity() -> f64 {
    0.5
}
fn default_curve_min_buyers() -> u32 {
    3
}
fn default_curve_max_tracked() -> usize {
    50
}
fn default_curve_tracking_window() -> u64 {
    300
}
fn default_curve_min_bonding_pct() -> f64 {
    15.0
}
fn default_curve_max_bonding_pct() -> f64 {
    50.0
}
fn default_dump_sell_threshold() -> f64 {
    5.0
}
fn default_dump_pattern_window() -> u64 {
    60
}
fn default_max_bundler_pct() -> f64 {
    15.0
}
fn default_copy_trade_poll_interval() -> u64 {
    60
}
fn default_copy_trade_max_wallets() -> usize {
    5
}
fn default_kelly_min_trades() -> u32 {
    10
}
fn default_adaptive_wallet_min_entries() -> u32 {
    3
}
fn default_adaptive_source_min_trades() -> u32 {
    20
}
/// 5s observation: two 2.5s samples for acceleration. Short enough to not
/// miss the pump, long enough to see initial cohort composition.
fn default_wave_observation_secs() -> u64 {
    5
}
fn default_wave_min_kol_pct() -> f64 {
    15.0
}
fn default_wave_max_sniper_pct() -> f64 {
    60.0
}
fn default_scanner_max_mcap() -> f64 {
    500_000.0
}
fn default_scanner_max_age_hours() -> f64 {
    2.0
}
fn default_tier1_reserved_slots() -> usize {
    3
}

impl AppConfig {
    /// Sync `EdgeConfig.paper_mode` from `AppConfig.mode`.
    ///
    /// `AppConfig.mode` is the single source of truth for paper vs live.
    /// Call after deserialization and after any CLI override of `mode`.
    pub fn sync_paper_mode(&mut self) {
        if let Some(ref mut edge) = self.edge {
            edge.paper_mode = matches!(self.mode, TradingMode::Paper);
        }
    }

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

        let mut config: AppConfig = toml::from_str(&interpolated)?;
        // Single source of truth: AppConfig.mode drives edge paper_mode.
        // Any paper_mode value in [edge] TOML is overwritten here.
        config.sync_paper_mode();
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
                return Err(FlowpilotError::Config(
                    "grid_count must be at least 2".into(),
                ));
            }
            if grid.total_investment_usd <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "total_investment_usd must be positive".into(),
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
                return Err(FlowpilotError::Config("lp requires a pool_address".into()));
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

        if let Some(dca) = &self.dca
            && dca.enabled
        {
            if dca.purchase_amount_usd <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "dca purchase_amount_usd must be positive".into(),
                ));
            }
            if dca.interval_secs < 60 {
                return Err(FlowpilotError::Config(
                    "dca interval_secs must be at least 60".into(),
                ));
            }
            if dca.seed_budget_usd < dca.purchase_amount_usd {
                return Err(FlowpilotError::Config(
                    "dca seed_budget_usd must be >= purchase_amount_usd".into(),
                ));
            }
            if let (Some(min), Some(max)) = (dca.min_price_usd, dca.max_price_usd)
                && min >= max
            {
                return Err(FlowpilotError::Config(
                    "dca min_price_usd must be less than max_price_usd".into(),
                ));
            }
        }

        if let Some(alpha) = &self.alpha
            && alpha.enabled
        {
            if alpha.position_size_usd <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "alpha position_size_usd must be positive".into(),
                ));
            }
            if alpha.seed_budget_usd < alpha.position_size_usd {
                return Err(FlowpilotError::Config(
                    "alpha seed_budget_usd must be >= position_size_usd".into(),
                ));
            }
            if alpha.max_positions == 0 {
                return Err(FlowpilotError::Config(
                    "alpha max_positions must be > 0".into(),
                ));
            }
            if alpha.scan_interval_secs < 60 {
                return Err(FlowpilotError::Config(
                    "alpha scan_interval_secs must be at least 60".into(),
                ));
            }
            if alpha.max_risk_score > 100 {
                return Err(FlowpilotError::Config(
                    "alpha max_risk_score must be 0-100".into(),
                ));
            }
            if alpha.trailing_stop_pct <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "alpha trailing_stop_pct must be positive".into(),
                ));
            }
            if alpha.take_profit_pct <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "alpha take_profit_pct must be positive".into(),
                ));
            }
        }

        if let Some(edge) = &self.edge
            && edge.enabled
        {
            if edge.seed_budget_usd <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "edge seed_budget_usd must be positive".into(),
                ));
            }
            if edge.max_positions == 0 {
                return Err(FlowpilotError::Config(
                    "edge max_positions must be > 0".into(),
                ));
            }
            if edge.scan_interval_secs < 10 {
                return Err(FlowpilotError::Config(
                    "edge scan_interval_secs must be at least 10".into(),
                ));
            }
            if edge.max_risk_score > 100 {
                return Err(FlowpilotError::Config(
                    "edge max_risk_score must be 0-100".into(),
                ));
            }
            if !(0.0..=1.0).contains(&edge.min_signal_score) {
                return Err(FlowpilotError::Config(
                    "edge min_signal_score must be between 0.0 and 1.0".into(),
                ));
            }
            if !(0.0..=1.0).contains(&edge.scanner_min_signal_score) {
                return Err(FlowpilotError::Config(
                    "edge scanner_min_signal_score must be between 0.0 and 1.0".into(),
                ));
            }
            if edge.pump_take_profit_tier1_pct <= Decimal::ZERO
                || edge.pump_take_profit_tier2_pct <= Decimal::ZERO
                || edge.pump_take_profit_tier3_pct <= Decimal::ZERO
            {
                return Err(FlowpilotError::Config(
                    "edge pump_take_profit tiers must all be positive".into(),
                ));
            }
            if edge.pump_take_profit_tier1_pct >= edge.pump_take_profit_tier2_pct
                || edge.pump_take_profit_tier2_pct >= edge.pump_take_profit_tier3_pct
            {
                return Err(FlowpilotError::Config(
                    "edge pump_take_profit tiers must be tier1 < tier2 < tier3".into(),
                ));
            }
            if edge.trailing_stop_pct <= Decimal::ZERO
                || edge.trailing_stop_pct >= Decimal::ONE_HUNDRED
            {
                return Err(FlowpilotError::Config(
                    "edge trailing_stop_pct must be between 0 and 100 (exclusive)".into(),
                ));
            }
            if edge.take_profit_tier1_pct <= Decimal::ZERO
                || edge.take_profit_tier2_pct <= Decimal::ZERO
                || edge.take_profit_tier3_pct <= Decimal::ZERO
            {
                return Err(FlowpilotError::Config(
                    "edge take_profit tiers must all be positive".into(),
                ));
            }
            if edge.take_profit_tier1_pct >= edge.take_profit_tier2_pct
                || edge.take_profit_tier2_pct >= edge.take_profit_tier3_pct
            {
                return Err(FlowpilotError::Config(
                    "edge take_profit tiers must be tier1 < tier2 < tier3".into(),
                ));
            }
            if edge.circuit_breaker_pct <= Decimal::ZERO
                || edge.circuit_breaker_pct > Decimal::ONE_HUNDRED
            {
                return Err(FlowpilotError::Config(
                    "edge circuit_breaker_pct must be between 0 and 100".into(),
                ));
            }
            if edge.slippage_entry_bps > 1000
                || edge.slippage_exit_bps > 1000
                || edge.slippage_emergency_bps > 1000
            {
                return Err(FlowpilotError::Config(
                    "edge slippage tiers cannot exceed 1000 (10%)".into(),
                ));
            }
            if edge.trigger_slippage_bps > 1000 {
                return Err(FlowpilotError::Config(
                    "edge trigger_slippage_bps cannot exceed 1000 (10%)".into(),
                ));
            }
            if !matches!(
                edge.shield_block_severity.as_str(),
                "warn" | "error" | "danger"
            ) {
                return Err(FlowpilotError::Config(format!(
                    "edge shield_block_severity must be \"warn\", \"error\", or \"danger\", got \"{}\"",
                    edge.shield_block_severity
                )));
            }
            if edge.slippage_entry_bps > edge.slippage_exit_bps
                || edge.slippage_exit_bps > edge.slippage_emergency_bps
            {
                return Err(FlowpilotError::Config(
                    "edge slippage must be entry <= exit <= emergency".into(),
                ));
            }
            // Dynamic sizing validation
            if edge.min_position_usd <= Decimal::ZERO {
                return Err(FlowpilotError::Config(
                    "edge min_position_usd must be positive".into(),
                ));
            }
            if edge.min_position_usd > edge.max_position_usd {
                return Err(FlowpilotError::Config(
                    "edge min_position_usd must be <= max_position_usd".into(),
                ));
            }
            if edge.min_positions < 1 || edge.min_positions > edge.max_positions_cap {
                return Err(FlowpilotError::Config(
                    "edge min_positions must be >= 1 and <= max_positions_cap".into(),
                ));
            }
            if edge.min_exit_order_usd < rust_decimal_macros::dec!(5.0) {
                return Err(FlowpilotError::Config(
                    "edge min_exit_order_usd must be >= 5.0 (Jupiter hard minimum)".into(),
                ));
            }
            if edge.min_token_age_hours < 0.0 {
                return Err(FlowpilotError::Config(
                    "edge min_token_age_hours must be >= 0".into(),
                ));
            }
            if edge.deploy_reserve_pct < Decimal::ZERO
                || edge.deploy_reserve_pct > Decimal::ONE_HUNDRED
            {
                return Err(FlowpilotError::Config(
                    "edge deploy_reserve_pct must be between 0 and 100".into(),
                ));
            }
            if edge.max_position_age_hours == 0 {
                return Err(FlowpilotError::Config(
                    "edge max_position_age_hours must be >= 1".into(),
                ));
            }
            if edge.max_position_liquidity_pct <= 0.0 {
                return Err(FlowpilotError::Config(
                    "edge max_position_liquidity_pct must be positive".into(),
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
        if self.risk.max_position_pct <= Decimal::ZERO
            || self.risk.max_position_pct > Decimal::ONE_HUNDRED
        {
            return Err(FlowpilotError::Config(
                "max_position_pct must be between 0 and 100".into(),
            ));
        }
        if self.risk.daily_loss_limit_usd <= Decimal::ZERO {
            return Err(FlowpilotError::Config(
                "daily_loss_limit_usd must be positive".into(),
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
                    grid.total_investment_usd / Decimal::from(grid.grid_count)
                } else {
                    Decimal::ZERO
                };
                let avg_price = (grid.upper_price + grid.lower_price) / Decimal::TWO;
                if avg_price > Decimal::ZERO && per_level / avg_price < Decimal::new(1, 4) {
                    eprintln!(
                        "warning: total_investment_usd={} may be too small for {} grid levels across range {}..{}",
                        grid.total_investment_usd,
                        grid.grid_count,
                        grid.lower_price,
                        grid.upper_price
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

    // ── Edge config validation tests ──

    fn make_valid_edge_app_config() -> AppConfig {
        use rust_decimal_macros::dec;
        AppConfig {
            mode: TradingMode::Paper,
            log_level: "info".into(),
            db_path: "data/test.db".into(),
            grid: None,
            arb: None,
            lp: None,
            dca: None,
            risk: RiskConfig {
                max_drawdown_pct: dec!(25.0),
                max_position_pct: dec!(50.0),
                daily_loss_limit_usd: dec!(20.0),
                max_open_orders: 50,
                circuit_breaker_cooldown_secs: 300,
            },
            telegram: None,
            cex: None,
            solana: None,
            web: None,
            alpha: None,
            edge: Some(EdgeConfig {
                enabled: true,
                scan_interval_secs: 300,
                fast_tick_secs: 15,
                telegram_summary_interval_ticks: 20,
                max_positions: 4,
                seed_budget_usd: dec!(100.00),
                compound_profits: true,
                min_position_usd: dec!(5.00),
                max_position_usd: dec!(500.00),
                max_position_liquidity_pct: 2.0,
                target_position_usd: dec!(5.00),
                min_positions: 2,
                max_positions_cap: 20,
                min_exit_order_usd: dec!(5.00),
                min_signal_score: 0.3,
                scanner_min_signal_score: 0.70,
                min_liquidity_usd: 10_000.0,
                min_volume_24h: 5_000.0,
                min_price_change_1h: 2.0,
                max_risk_score: 30,
                trailing_stop_pct: dec!(15.0),
                pumpfun_trailing_stop_pct: dec!(20.0),
                take_profit_tier1_pct: dec!(30.0),
                take_profit_tier2_pct: dec!(80.0),
                take_profit_tier3_pct: dec!(200.0),
                pump_take_profit_tier1_pct: dec!(50),
                pump_take_profit_tier2_pct: dec!(150),
                pump_take_profit_tier3_pct: dec!(400),
                tp_fee_buffer_pct: dec!(3),
                max_position_age_hours: 48,
                hard_stop_loss_pct: dec!(20.0),
                daily_summary_hour_utc: 0,
                circuit_breaker_pct: dec!(25.0),
                slippage_entry_bps: 100,
                slippage_exit_bps: 200,
                slippage_emergency_bps: 500,
                trigger_slippage_bps: 200,
                trigger_order_expiry_hours: 24,
                shield_block_severity: "warn".to_string(),
                copy_trade_enabled: false,
                copy_wallets: vec![],
                copy_fixed_amount_usd: dec!(5.00),
                wallet_discovery_enabled: false,
                wallet_discovery_top_n: 10,
                wallet_discovery_refresh_hours: 4,
                min_token_age_hours: 1.0,
                min_sol_reserve: dec!(0.01),
                gas_topup_enabled: false,
                est_sol_per_trade: dec!(0.005),
                gas_topup_runway_trades: 5,
                paper_mode: true,
                jupiter_api_key: None,
                helius_api_key: None,
                data_dir: "data/edge".into(),
                jito_enabled: true,
                jito_tip_lamports: 100_000,
                jito_max_retries: 3,
                scout_buy_usd: dec!(2.0),
                dev_intel_enabled: true,
                holder_intel_enabled: true,
                max_creator_deploys_24h: 5,
                max_top1_holder_pct: 30.0,
                stagnation_exit_after_mins: 120,
                stagnation_exit_threshold_pct: rust_decimal_macros::dec!(5.0),
                deploy_reserve_pct: rust_decimal_macros::dec!(10.0),
                max_entries_per_scan: default_edge_max_entries(),
                loss_cooldown_secs: default_edge_loss_cooldown(),
                est_round_trip_fee_usd: dec!(1.50),
                smart_money_confirmation_multiplier: 1.5,
                smart_money_cache_ttl_secs: 600,
                wallet_discovery_timeframe: 7,
                wallet_min_win_rate: 0.50,
                solana_tracker_api_key: None,
                moralis_api_key: None,
                curve_trading_enabled: false,
                curve_scout_buy_sol: dec!(0.005),
                curve_scale_in_sol: dec!(0.03),
                curve_min_velocity_sol_5m: 0.5,
                curve_min_unique_buyers: 3,
                curve_max_tracked_tokens: 50,
                curve_tracking_window_secs: 300,
                curve_min_bonding_pct: 15.0,
                curve_max_bonding_pct: 50.0,
                dump_detect_enabled: true,
                dump_sell_threshold_pct: 5.0,
                dump_pattern_window_secs: 60,
                max_bundler_pct: 30.0,
                copy_trade_poll_interval_secs: 60,
                copy_trade_max_wallets_per_cycle: 5,
                adaptive_drawdown_scaling: true,
                kelly_enabled: false,
                kelly_min_trades: 10,
                adaptive_wallets: false,
                adaptive_wallet_min_entries: 3,
                adaptive_source_weights: false,
                adaptive_source_min_trades: 20,
                scout_pre_screen: true,
                wave_analysis_enabled: false,
                wave_observation_secs: 5,
                wave_min_kol_pct: 15.0,
                wave_max_sniper_pct: 60.0,
                scanner_micro_mode: false,
                scanner_max_mcap_usd: 500_000.0,
                scanner_max_age_hours: 2.0,
                tier1_reserved_slots: 3,
                quick_profit_pct: dec!(15.0),
                scout_stagnation_secs: 180,
                quick_profit_min_age_secs: 120,
                helius_ws_enabled: false,
            }),
        }
    }

    #[test]
    fn edge_valid_config_passes() {
        let cfg = make_valid_edge_app_config();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn edge_min_position_above_max_rejected() {
        let mut cfg = make_valid_edge_app_config();
        cfg.edge.as_mut().unwrap().min_position_usd = rust_decimal_macros::dec!(600.00);
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn edge_min_positions_above_cap_rejected() {
        let mut cfg = make_valid_edge_app_config();
        cfg.edge.as_mut().unwrap().min_positions = 25;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn edge_min_exit_order_below_jupiter_minimum_rejected() {
        let mut cfg = make_valid_edge_app_config();
        cfg.edge.as_mut().unwrap().min_exit_order_usd = rust_decimal_macros::dec!(4.99);
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn edge_tp_tiers_not_ascending_rejected() {
        let mut cfg = make_valid_edge_app_config();
        let edge = cfg.edge.as_mut().unwrap();
        edge.take_profit_tier1_pct = rust_decimal_macros::dec!(100.0);
        edge.take_profit_tier2_pct = rust_decimal_macros::dec!(80.0);
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn edge_trailing_stop_at_100_rejected() {
        let mut cfg = make_valid_edge_app_config();
        cfg.edge.as_mut().unwrap().trailing_stop_pct = rust_decimal_macros::dec!(100.0);
        assert!(cfg.validate().is_err());
    }
}
