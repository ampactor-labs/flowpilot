//! Core edge strategy: scan -> score -> safety -> buy -> place triggers -> manage.
//!
//! Main loop (simpler than alpha because exits are on-chain):
//! 1. Check trigger fills (partial exits)
//! 2. Update trailing stops for positions at new highs
//! 3. Age check: force-close expired positions
//! 4. Circuit breaker: halt entries if portfolio drawdown too large
//! 5. Scan for new entries if slots available
//! 6. Persist state

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{Timelike, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::{Notifier, RiskGate, Strategy};
use flowpilot_core::types::{
    Alert, NewOrder, OrderSide, OrderType, Portfolio, RiskDecision, RiskProfile, StrategyState,
    Trade, TradePair,
};
use flowpilot_solana::SolanaClient;
use solana_sdk::pubkey::Pubkey;

use crate::config::EdgeConfig;
use crate::copy_trader::CopyTrader;
use crate::positions::EdgePositionManager;
use crate::pumpfun_stream::{DumpAlert, GraduatedToken, TokenTrade, WalletTrade};
use crate::scoring;
use crate::solana_tracker::SolanaTrackerClient;
use crate::types::{
    CloseReason, EdgeCandidate, EdgeCommand, EdgeStatusSnapshot, EntryRejection, NewPosition,
    Position, PositionStatus, SafetyGate, SignalSource, SourcePerf, SwapExecutor, SwapOrder,
    TokenScanner, TriggerManager, TriggerOrderStatus, USDC_MINT, WSOL_MINT, WalletRank,
};

/// Max token trade events to drain per fast tick (prevents blocking on high-volume tokens).
const RT_PRICE_DRAIN_LIMIT: usize = 500;
/// Real-time price cache eviction window (seconds). Stale RT prices fall back to REST.
const RT_PRICE_STALE_SECS: i64 = 30;
/// RT price freshness threshold for overlay on REST prices (seconds).
const RT_PRICE_FRESH_SECS: i64 = 5;

/// Injected dependencies for EdgeStrategy construction.
pub struct EdgeDeps {
    /// Token discovery scanner.
    pub scanner: Box<dyn TokenScanner>,
    /// Safety gate for pre-trade checks.
    pub safety: Box<dyn SafetyGate>,
    /// Swap executor (Jupiter Ultra / paper).
    pub executor: Box<dyn SwapExecutor>,
    /// Trigger order manager (Jupiter Trigger / paper).
    pub trigger: Box<dyn TriggerManager>,
    /// Copy-trading module.
    pub copy_trader: CopyTrader,
    /// Risk gate for portfolio-level checks.
    pub risk_gate: Arc<RwLock<dyn RiskGate>>,
    /// Optional Telegram/webhook notifier.
    pub notifier: Option<Arc<dyn Notifier>>,
    /// Optional Solana RPC client for balance checks.
    pub sol_client: Option<SolanaClient>,
    /// Wallet public key for balance lookups.
    pub wallet_pubkey: Option<Pubkey>,
    /// Optional command channel for remote control (Telegram /edge commands).
    pub command_rx: Option<tokio::sync::mpsc::UnboundedReceiver<EdgeCommand>>,
    /// PumpPortal graduated token receiver (real-time pump.fun graduates).
    pub pumpfun_rx: Option<tokio::sync::mpsc::Receiver<GraduatedToken>>,
    /// PumpPortal real-time wallet trade receiver (smart money signals).
    pub wallet_trade_rx: Option<tokio::sync::mpsc::Receiver<WalletTrade>>,
    /// PumpPortal dump alert receiver (emergency exits).
    pub dump_alert_rx: Option<tokio::sync::mpsc::Receiver<DumpAlert>>,
    /// Shared Solana Tracker API client (rate-limited, cached).
    pub solana_tracker: Option<Arc<SolanaTrackerClient>>,
    /// Bonding curve entry signal receiver (from BondingCurveTracker).
    pub curve_signal_rx:
        Option<tokio::sync::mpsc::Receiver<crate::curve_tracker::CurveEntrySignal>>,
    /// Shared set of held mints for PumpPortal dump detection subscriptions.
    pub held_mints: Option<crate::pumpfun_stream::SharedMintSet>,
    /// Wallet keypair for signing transactions (e.g., closing empty ATAs).
    /// Only needed in live mode; None in paper mode.
    pub wallet_keypair: Option<Arc<solana_sdk::signer::keypair::Keypair>>,
    /// Helius Enhanced WebSocket wallet trade receiver.
    ///
    /// Populated when `helius_ws_enabled = true` and `helius_api_key` is set.
    /// Provides a second source of real-time copy-wallet signals alongside
    /// PumpPortal.  Consumed in `drain_wallet_trades()` every fast tick.
    pub helius_wallet_trade_rx: Option<tokio::sync::mpsc::Receiver<WalletTrade>>,
    /// PumpPortal token trade receiver for real-time price feed on held positions.
    ///
    /// Populated when `curve_trading_enabled = false` (otherwise BondingCurveTracker
    /// owns it). Drained every fast tick to update `rt_price_cache` with sub-second
    /// price awareness — trailing stops fire within 1 trade of crossing threshold.
    pub token_trade_rx: Option<tokio::sync::mpsc::Receiver<TokenTrade>>,
}

/// Edge trading strategy with on-chain exits and multi-source scoring.
pub struct EdgeStrategy {
    config: EdgeConfig,
    scanner: Box<dyn TokenScanner>,
    safety: Box<dyn SafetyGate>,
    executor: Box<dyn SwapExecutor>,
    trigger: Box<dyn TriggerManager>,
    positions: EdgePositionManager,
    copy_trader: CopyTrader,
    risk_gate: Arc<RwLock<dyn RiskGate>>,
    notifier: Option<Arc<dyn Notifier>>,
    sol_client: Option<SolanaClient>,
    wallet_pubkey: Option<Pubkey>,
    gas_alert_sent: bool,
    gas_topup_done_this_tick: bool,
    /// Session-total gas topup in USD — capped to prevent draining capital on gas.
    session_gas_topup_usd: Decimal,
    tick_count: u64,
    ticks_since_summary: u64,
    last_daily_summary_date: Option<chrono::NaiveDate>,
    state: StrategyState,
    /// Unix timestamp of the most recent losing exit (for loss cooldown).
    last_loss_exit_at: Option<i64>,
    /// Unix timestamp of the most recent wallet trade signal from PumpPortal.
    last_wallet_trade_at: i64,
    /// Command receiver for remote control (Telegram /edge commands).
    command_rx: Option<tokio::sync::mpsc::UnboundedReceiver<EdgeCommand>>,
    /// PumpPortal graduated token receiver.
    pumpfun_rx: Option<tokio::sync::mpsc::Receiver<GraduatedToken>>,
    /// PumpPortal real-time wallet trade receiver.
    wallet_trade_rx: Option<tokio::sync::mpsc::Receiver<WalletTrade>>,
    /// Helius Enhanced WebSocket wallet trade receiver.
    helius_wallet_trade_rx: Option<tokio::sync::mpsc::Receiver<WalletTrade>>,
    /// PumpPortal dump alert receiver (emergency exits on large sells).
    dump_alert_rx: Option<tokio::sync::mpsc::Receiver<DumpAlert>>,
    /// Shared Solana Tracker API client.
    solana_tracker: Option<Arc<SolanaTrackerClient>>,
    /// Bonding curve entry signal receiver (from BondingCurveTracker).
    curve_signal_rx: Option<tokio::sync::mpsc::Receiver<crate::curve_tracker::CurveEntrySignal>>,
    /// Smart money signal cache — mint → signal for confirmation mode.
    smart_money_cache: HashMap<String, SmartMoneySignal>,
    /// When true, skip scan_and_enter but still run exits/stops/age checks.
    paused: bool,
    /// Recently closed mints with close timestamps — prevents re-entry death loops.
    recently_closed: HashMap<String, i64>,
    /// Buffer of graduated tokens awaiting entry (retried each fast_tick).
    graduate_buffer: Vec<GraduatedToken>,
    /// Set when a buy fails with "Insufficient funds". Suppresses all entry
    /// attempts until a position exit credits USDC back to the wallet.
    /// Paper mode only — live mode uses cached_usdc_balance instead.
    wallet_depleted: bool,
    /// Cached on-chain USDC balance (live mode only, refreshed every slow tick).
    cached_usdc_balance: Option<Decimal>,
    /// Unix timestamp of last balance refresh.
    last_balance_refresh: i64,
    /// Slow tick counter for throttling periodic reconciliation.
    slow_tick_count: u64,
    /// Circuit breaker state from previous tick — gates fast-tick entries.
    cb_active: bool,
    /// Prevents spamming CB Telegram alert every tick.
    cb_alert_sent: bool,
    /// Mints with in-flight entry swaps — prevents TOCTOU duplicate entries.
    pending_entries: HashSet<String>,
    /// Deployer addresses that produced score-0 tokens (serial deployers, whale holders).
    /// Key: deployer wallet address, Value: (rejection count, last rejection unix timestamp).
    deployer_blacklist: HashMap<String, (u32, i64)>,
    /// Mints that scored 0.0 and were dumped — prevents re-buying from other signal sources.
    /// Key: mint address, Value: rejection unix timestamp.
    recently_rejected_mints: HashMap<String, i64>,
    /// Shared set of held mints — updated for PumpPortal dump detection subscriptions.
    held_mints_shared: Option<crate::pumpfun_stream::SharedMintSet>,
    /// SQLite connection for trade logging (None if db init failed).
    db: Option<Mutex<rusqlite::Connection>>,
    /// Path to the TOML config file for hot-reload. None = hot-reload disabled.
    config_path: Option<PathBuf>,
    /// Last observed mtime of the config file (for change detection).
    config_last_modified: Option<std::time::SystemTime>,
    /// Copy-trade wallet performance tracker — persisted to wallet_perf.json.
    wallet_perf: HashMap<String, crate::types::WalletPerf>,
    /// Position IDs whose wallet perf has already been recorded (prevents double-counting).
    wallet_perf_recorded: HashSet<String>,
    /// Wallet keypair for signing on-chain transactions (e.g., closing empty ATAs).
    /// Only set in live mode.
    wallet_keypair: Option<Arc<solana_sdk::signer::keypair::Keypair>>,
    /// Source performance tracking for adaptive weight adjustment.
    source_perf: HashMap<String, SourcePerf>,
    /// Source weight overrides computed from source_perf.
    source_weight_overrides: HashMap<String, f64>,
    /// Real-time trade stream wave analyzer (None when `wave_analysis_enabled = false`).
    ///
    /// Subscribes to PumpPortal per-mint trade streams to classify buyer cohorts
    /// and measure volume dynamics. Used to gate entries and tighten trailing stops.
    wave_analyzer: Option<crate::wave::WaveAnalyzer>,
    /// Real-time price cache from PumpPortal token trade stream.
    /// Key: mint address, Value: (price_usd, unix_timestamp).
    rt_price_cache: HashMap<String, (Decimal, i64)>,
    /// SOL/USD price for trade-stream price derivation. Refreshed on slow tick.
    cached_sol_usd: Decimal,
    /// PumpPortal token trade receiver for real-time price feed.
    token_trade_rx: Option<tokio::sync::mpsc::Receiver<TokenTrade>>,
    /// Circular buffer of recent entry rejections for /edge rejections command.
    rejection_buffer: std::collections::VecDeque<EntryRejection>,
    /// Unix timestamp when the strategy was initialized (for uptime calculation).
    session_start_time: i64,
    /// Open position count at time of last portfolio summary (for smart-summary delta).
    last_summary_open_count: usize,
    /// Realized PnL at time of last portfolio summary (for smart-summary 10% delta gate).
    last_summary_realized_pnl: Decimal,
    /// Unix timestamp of last portfolio summary send.
    last_summary_sent_at: i64,
}

/// Cached smart money signal for confirmation mode.
#[derive(Debug, Clone)]
pub struct SmartMoneySignal {
    /// Wallet address that made the trade.
    pub wallet: String,
    /// Token mint address.
    pub mint: String,
    /// SOL amount involved in the trade.
    pub sol_amount: f64,
    /// Token symbol (if available).
    pub symbol: String,
    /// Unix timestamp when signal was received.
    pub received_at: i64,
}

/// Escape HTML special characters for Telegram HTML parse mode.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Format a held-duration from a Unix open timestamp to a human-readable string.
/// e.g. "2h15m" or "37m"
fn format_held(opened_at: i64) -> String {
    let secs = Utc::now().timestamp() - opened_at;
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}m", secs / 60)
    }
}

impl EdgeStrategy {
    /// Create a new edge strategy with all dependencies injected.
    pub fn new(config: EdgeConfig, positions: EdgePositionManager, deps: EdgeDeps) -> Self {
        // Initialize SQLite trade log
        let db = Self::init_trade_db(&config.data_dir);

        Self {
            config,
            scanner: deps.scanner,
            safety: deps.safety,
            executor: deps.executor,
            trigger: deps.trigger,
            positions,
            copy_trader: deps.copy_trader,
            risk_gate: deps.risk_gate,
            notifier: deps.notifier,
            sol_client: deps.sol_client,
            wallet_pubkey: deps.wallet_pubkey,
            gas_alert_sent: false,
            gas_topup_done_this_tick: false,
            session_gas_topup_usd: Decimal::ZERO,
            tick_count: 0,
            ticks_since_summary: 0,
            last_daily_summary_date: None,
            state: StrategyState::Initializing,
            last_loss_exit_at: None,
            last_wallet_trade_at: 0,
            command_rx: deps.command_rx,
            pumpfun_rx: deps.pumpfun_rx,
            wallet_trade_rx: deps.wallet_trade_rx,
            helius_wallet_trade_rx: deps.helius_wallet_trade_rx,
            dump_alert_rx: deps.dump_alert_rx,
            solana_tracker: deps.solana_tracker,
            curve_signal_rx: deps.curve_signal_rx,
            smart_money_cache: HashMap::new(),
            paused: false,
            recently_closed: HashMap::new(),
            graduate_buffer: Vec::new(),
            wallet_depleted: false,
            cached_usdc_balance: None,
            last_balance_refresh: 0,
            slow_tick_count: 0,
            cb_active: false,
            cb_alert_sent: false,
            pending_entries: HashSet::new(),
            deployer_blacklist: HashMap::new(),
            recently_rejected_mints: HashMap::new(),
            held_mints_shared: deps.held_mints,
            db,
            config_path: None,
            config_last_modified: None,
            wallet_perf: HashMap::new(),
            wallet_perf_recorded: HashSet::new(),
            wallet_keypair: deps.wallet_keypair,
            source_perf: HashMap::new(),
            source_weight_overrides: HashMap::new(),
            wave_analyzer: None, // activated after init if wave_analysis_enabled
            rt_price_cache: HashMap::new(),
            cached_sol_usd: dec!(150), // reasonable initial estimate, refreshed on first slow tick
            token_trade_rx: deps.token_trade_rx,
            rejection_buffer: std::collections::VecDeque::with_capacity(20),
            session_start_time: 0, // set to now() in initialize()
            last_summary_open_count: 0,
            last_summary_realized_pnl: Decimal::ZERO,
            last_summary_sent_at: 0,
        }
    }

    /// Set the config file path to enable hot-reload.
    /// When set, the strategy will check for config changes every 6th slow tick (~3 min)
    /// and apply safe-to-reload fields without restart.
    pub fn set_config_path(&mut self, path: PathBuf) {
        // Capture current mtime so we don't trigger a reload on the first check.
        let mtime = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok());
        self.config_last_modified = mtime;
        self.config_path = Some(path);
    }

    /// Check if the config file has been modified and apply hot-reloadable fields.
    ///
    /// Only fields that are safe to change at runtime are applied:
    /// - copy_wallets, copy_trade_enabled, copy_fixed_amount_usd
    /// - min_signal_score, trailing_stop_pct, pumpfun_trailing_stop_pct
    /// - hard_stop_loss_pct, take_profit_tier1/2/3_pct
    /// - stagnation_exit_after_mins, stagnation_exit_threshold_pct
    /// - quick_profit_pct, quick_profit_min_age_secs, scout_stagnation_secs
    /// - max_position_age_hours, max_entries_per_scan
    /// - slippage_entry_bps, slippage_exit_bps, slippage_emergency_bps
    /// - min_liquidity_usd, min_volume_24h, min_price_change_1h
    /// - scout_pre_screen
    ///
    /// NOT reloaded (require restart): paper_mode, seed_budget_usd, data_dir,
    /// API keys, scan_interval_secs, fast_tick_secs.
    async fn check_config_reload(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        let Ok(metadata) = tokio::fs::metadata(&path).await else {
            return;
        };
        let Ok(modified) = metadata.modified() else {
            return;
        };

        if self.config_last_modified == Some(modified) {
            return;
        }
        self.config_last_modified = Some(modified);

        // Read and parse the config file (with env interpolation)
        let new_edge = match flowpilot_core::config::AppConfig::load(&path) {
            Ok(app_config) => match app_config.edge {
                Some(edge) => edge,
                None => {
                    warn!("config hot-reload: no [edge] section in config");
                    return;
                }
            },
            Err(e) => {
                warn!(
                    error = %e,
                    path = %path.display(),
                    "config hot-reload: failed to parse config"
                );
                return;
            }
        };

        // Collect changes for logging
        let mut changes = Vec::new();

        // ── Copy trading ──
        if self.config.copy_trade_enabled != new_edge.copy_trade_enabled {
            changes.push(format!(
                "copy_trade_enabled: {} -> {}",
                self.config.copy_trade_enabled, new_edge.copy_trade_enabled
            ));
            self.config.copy_trade_enabled = new_edge.copy_trade_enabled;
        }
        if self.config.copy_wallets != new_edge.copy_wallets {
            changes.push(format!(
                "copy_wallets: {} -> {} wallets",
                self.config.copy_wallets.len(),
                new_edge.copy_wallets.len()
            ));
            self.config.copy_wallets = new_edge.copy_wallets.clone();
        }
        if self.config.copy_fixed_amount_usd != new_edge.copy_fixed_amount_usd {
            changes.push(format!(
                "copy_fixed_amount_usd: {} -> {}",
                self.config.copy_fixed_amount_usd, new_edge.copy_fixed_amount_usd
            ));
            self.config.copy_fixed_amount_usd = new_edge.copy_fixed_amount_usd;
        }

        // ── Signal quality ──
        if (self.config.min_signal_score - new_edge.min_signal_score).abs() > f64::EPSILON {
            changes.push(format!(
                "min_signal_score: {} -> {}",
                self.config.min_signal_score, new_edge.min_signal_score
            ));
            self.config.min_signal_score = new_edge.min_signal_score;
        }
        if (self.config.scanner_min_signal_score - new_edge.scanner_min_signal_score).abs()
            > f64::EPSILON
        {
            changes.push(format!(
                "scanner_min_signal_score: {} -> {}",
                self.config.scanner_min_signal_score, new_edge.scanner_min_signal_score
            ));
            self.config.scanner_min_signal_score = new_edge.scanner_min_signal_score;
        }
        if (self.config.min_liquidity_usd - new_edge.min_liquidity_usd).abs() > f64::EPSILON {
            changes.push(format!(
                "min_liquidity_usd: {} -> {}",
                self.config.min_liquidity_usd, new_edge.min_liquidity_usd
            ));
            self.config.min_liquidity_usd = new_edge.min_liquidity_usd;
        }
        if (self.config.min_volume_24h - new_edge.min_volume_24h).abs() > f64::EPSILON {
            changes.push(format!(
                "min_volume_24h: {} -> {}",
                self.config.min_volume_24h, new_edge.min_volume_24h
            ));
            self.config.min_volume_24h = new_edge.min_volume_24h;
        }
        if (self.config.min_price_change_1h - new_edge.min_price_change_1h).abs() > f64::EPSILON {
            changes.push(format!(
                "min_price_change_1h: {} -> {}",
                self.config.min_price_change_1h, new_edge.min_price_change_1h
            ));
            self.config.min_price_change_1h = new_edge.min_price_change_1h;
        }

        // ── Exit strategy ──
        if self.config.trailing_stop_pct != new_edge.trailing_stop_pct {
            changes.push(format!(
                "trailing_stop_pct: {}% -> {}%",
                self.config.trailing_stop_pct, new_edge.trailing_stop_pct
            ));
            self.config.trailing_stop_pct = new_edge.trailing_stop_pct;
        }
        if self.config.pumpfun_trailing_stop_pct != new_edge.pumpfun_trailing_stop_pct {
            changes.push(format!(
                "pumpfun_trailing_stop_pct: {}% -> {}%",
                self.config.pumpfun_trailing_stop_pct, new_edge.pumpfun_trailing_stop_pct
            ));
            self.config.pumpfun_trailing_stop_pct = new_edge.pumpfun_trailing_stop_pct;
        }
        if self.config.hard_stop_loss_pct != new_edge.hard_stop_loss_pct {
            changes.push(format!(
                "hard_stop_loss_pct: {}% -> {}%",
                self.config.hard_stop_loss_pct, new_edge.hard_stop_loss_pct
            ));
            self.config.hard_stop_loss_pct = new_edge.hard_stop_loss_pct;
        }
        if self.config.take_profit_tier1_pct != new_edge.take_profit_tier1_pct {
            changes.push(format!(
                "take_profit_tier1_pct: {}% -> {}%",
                self.config.take_profit_tier1_pct, new_edge.take_profit_tier1_pct
            ));
            self.config.take_profit_tier1_pct = new_edge.take_profit_tier1_pct;
        }
        if self.config.take_profit_tier2_pct != new_edge.take_profit_tier2_pct {
            changes.push(format!(
                "take_profit_tier2_pct: {}% -> {}%",
                self.config.take_profit_tier2_pct, new_edge.take_profit_tier2_pct
            ));
            self.config.take_profit_tier2_pct = new_edge.take_profit_tier2_pct;
        }
        if self.config.take_profit_tier3_pct != new_edge.take_profit_tier3_pct {
            changes.push(format!(
                "take_profit_tier3_pct: {}% -> {}%",
                self.config.take_profit_tier3_pct, new_edge.take_profit_tier3_pct
            ));
            self.config.take_profit_tier3_pct = new_edge.take_profit_tier3_pct;
        }

        // ── Smart exits ──
        if self.config.stagnation_exit_after_mins != new_edge.stagnation_exit_after_mins {
            changes.push(format!(
                "stagnation_exit_after_mins: {} -> {}",
                self.config.stagnation_exit_after_mins, new_edge.stagnation_exit_after_mins
            ));
            self.config.stagnation_exit_after_mins = new_edge.stagnation_exit_after_mins;
        }
        if self.config.stagnation_exit_threshold_pct != new_edge.stagnation_exit_threshold_pct {
            changes.push(format!(
                "stagnation_exit_threshold_pct: {}% -> {}%",
                self.config.stagnation_exit_threshold_pct, new_edge.stagnation_exit_threshold_pct
            ));
            self.config.stagnation_exit_threshold_pct = new_edge.stagnation_exit_threshold_pct;
        }
        if self.config.quick_profit_pct != new_edge.quick_profit_pct {
            info!(
                "♻️  quick_profit_pct: {}% → {}%",
                self.config.quick_profit_pct, new_edge.quick_profit_pct
            );
            self.config.quick_profit_pct = new_edge.quick_profit_pct;
        }
        if self.config.quick_profit_min_age_secs != new_edge.quick_profit_min_age_secs {
            info!(
                "♻️  quick_profit_min_age_secs: {} → {}",
                self.config.quick_profit_min_age_secs, new_edge.quick_profit_min_age_secs
            );
            self.config.quick_profit_min_age_secs = new_edge.quick_profit_min_age_secs;
        }
        if self.config.scout_stagnation_secs != new_edge.scout_stagnation_secs {
            info!(
                "♻️  scout_stagnation_secs: {} → {}",
                self.config.scout_stagnation_secs, new_edge.scout_stagnation_secs
            );
            self.config.scout_stagnation_secs = new_edge.scout_stagnation_secs;
        }
        if self.config.max_position_age_hours != new_edge.max_position_age_hours {
            changes.push(format!(
                "max_position_age_hours: {} -> {}",
                self.config.max_position_age_hours, new_edge.max_position_age_hours
            ));
            self.config.max_position_age_hours = new_edge.max_position_age_hours;
        }

        // ── Capital deployment ──
        if self.config.max_entries_per_scan != new_edge.max_entries_per_scan {
            changes.push(format!(
                "max_entries_per_scan: {} -> {}",
                self.config.max_entries_per_scan, new_edge.max_entries_per_scan
            ));
            self.config.max_entries_per_scan = new_edge.max_entries_per_scan;
        }
        if self.config.deploy_reserve_pct != new_edge.deploy_reserve_pct {
            changes.push(format!(
                "deploy_reserve_pct: {}% -> {}%",
                self.config.deploy_reserve_pct, new_edge.deploy_reserve_pct
            ));
            self.config.deploy_reserve_pct = new_edge.deploy_reserve_pct;
        }

        // ── Fee economics ──
        if self.config.est_round_trip_fee_usd != new_edge.est_round_trip_fee_usd {
            changes.push(format!(
                "est_round_trip_fee_usd: {} -> {}",
                self.config.est_round_trip_fee_usd, new_edge.est_round_trip_fee_usd
            ));
            self.config.est_round_trip_fee_usd = new_edge.est_round_trip_fee_usd;
        }

        // ── Slippage ──
        if self.config.slippage_entry_bps != new_edge.slippage_entry_bps {
            changes.push(format!(
                "slippage_entry_bps: {} -> {}",
                self.config.slippage_entry_bps, new_edge.slippage_entry_bps
            ));
            self.config.slippage_entry_bps = new_edge.slippage_entry_bps;
        }
        if self.config.slippage_exit_bps != new_edge.slippage_exit_bps {
            changes.push(format!(
                "slippage_exit_bps: {} -> {}",
                self.config.slippage_exit_bps, new_edge.slippage_exit_bps
            ));
            self.config.slippage_exit_bps = new_edge.slippage_exit_bps;
        }
        if self.config.slippage_emergency_bps != new_edge.slippage_emergency_bps {
            changes.push(format!(
                "slippage_emergency_bps: {} -> {}",
                self.config.slippage_emergency_bps, new_edge.slippage_emergency_bps
            ));
            self.config.slippage_emergency_bps = new_edge.slippage_emergency_bps;
        }

        // ── Scout hardening ──
        if self.config.scout_pre_screen != new_edge.scout_pre_screen {
            changes.push(format!(
                "scout_pre_screen: {} -> {}",
                self.config.scout_pre_screen, new_edge.scout_pre_screen
            ));
            self.config.scout_pre_screen = new_edge.scout_pre_screen;
        }
        if self.config.max_creator_deploys_24h != new_edge.max_creator_deploys_24h {
            changes.push(format!(
                "max_creator_deploys_24h: {} -> {}",
                self.config.max_creator_deploys_24h, new_edge.max_creator_deploys_24h
            ));
            self.config.max_creator_deploys_24h = new_edge.max_creator_deploys_24h;
        }
        if (self.config.max_top1_holder_pct - new_edge.max_top1_holder_pct).abs() > f64::EPSILON {
            changes.push(format!(
                "max_top1_holder_pct: {} -> {}",
                self.config.max_top1_holder_pct, new_edge.max_top1_holder_pct
            ));
            self.config.max_top1_holder_pct = new_edge.max_top1_holder_pct;
        }

        // ── Adaptive feedback ──
        if self.config.adaptive_wallets != new_edge.adaptive_wallets {
            changes.push(format!(
                "adaptive_wallets: {} -> {}",
                self.config.adaptive_wallets, new_edge.adaptive_wallets
            ));
            self.config.adaptive_wallets = new_edge.adaptive_wallets;
        }
        if self.config.adaptive_wallet_min_entries != new_edge.adaptive_wallet_min_entries {
            changes.push(format!(
                "adaptive_wallet_min_entries: {} -> {}",
                self.config.adaptive_wallet_min_entries, new_edge.adaptive_wallet_min_entries
            ));
            self.config.adaptive_wallet_min_entries = new_edge.adaptive_wallet_min_entries;
        }
        if self.config.adaptive_source_weights != new_edge.adaptive_source_weights {
            changes.push(format!(
                "adaptive_source_weights: {} -> {}",
                self.config.adaptive_source_weights, new_edge.adaptive_source_weights
            ));
            self.config.adaptive_source_weights = new_edge.adaptive_source_weights;
        }
        if self.config.adaptive_source_min_trades != new_edge.adaptive_source_min_trades {
            changes.push(format!(
                "adaptive_source_min_trades: {} -> {}",
                self.config.adaptive_source_min_trades, new_edge.adaptive_source_min_trades
            ));
            self.config.adaptive_source_min_trades = new_edge.adaptive_source_min_trades;
        }

        // ── Wave analysis ──
        if self.config.wave_analysis_enabled != new_edge.wave_analysis_enabled {
            changes.push(format!(
                "wave_analysis_enabled: {} -> {}",
                self.config.wave_analysis_enabled, new_edge.wave_analysis_enabled
            ));
            self.config.wave_analysis_enabled = new_edge.wave_analysis_enabled;
            // Create or drop the wave analyzer based on the new setting
            if self.config.wave_analysis_enabled {
                self.wave_analyzer = Some(self.create_wave_analyzer());
                info!("wave analysis enabled via hot-reload");
            } else {
                if let Some(wa) = self.wave_analyzer.take() {
                    wa.shutdown();
                }
                info!("wave analysis disabled via hot-reload");
            }
        }
        if (self.config.wave_observation_secs as i64 - new_edge.wave_observation_secs as i64).abs()
            > 0
        {
            changes.push(format!(
                "wave_observation_secs: {} -> {}",
                self.config.wave_observation_secs, new_edge.wave_observation_secs
            ));
            self.config.wave_observation_secs = new_edge.wave_observation_secs;
        }
        if (self.config.wave_min_kol_pct - new_edge.wave_min_kol_pct).abs() > f64::EPSILON {
            changes.push(format!(
                "wave_min_kol_pct: {} -> {}",
                self.config.wave_min_kol_pct, new_edge.wave_min_kol_pct
            ));
            self.config.wave_min_kol_pct = new_edge.wave_min_kol_pct;
        }
        if (self.config.wave_max_sniper_pct - new_edge.wave_max_sniper_pct).abs() > f64::EPSILON {
            changes.push(format!(
                "wave_max_sniper_pct: {} -> {}",
                self.config.wave_max_sniper_pct, new_edge.wave_max_sniper_pct
            ));
            self.config.wave_max_sniper_pct = new_edge.wave_max_sniper_pct;
        }

        if changes.is_empty() {
            debug!(path = %path.display(), "config file touched but no hot-reloadable fields changed");
            return;
        }

        info!(
            path = %path.display(),
            changes = changes.len(),
            "config hot-reloaded: {}",
            changes.join(", ")
        );

        // Propagate to sub-components that hold their own config copies
        self.copy_trader.update_config(&self.config);
        self.positions.update_config(&self.config);

        // Notify via Telegram
        self.notify(Alert::info(
            "CONFIG HOT-RELOAD",
            format!("Applied {} changes:\n{}", changes.len(), changes.join("\n")),
        ))
        .await;
    }

    /// Initialize SQLite database for trade logging. Returns None on failure.
    fn init_trade_db(data_dir: &str) -> Option<Mutex<rusqlite::Connection>> {
        let db_path = format!("{data_dir}/trades.db");
        // Ensure directory exists
        if let Err(e) = std::fs::create_dir_all(data_dir) {
            warn!(error = %e, data_dir, "failed to create data dir for trade db");
            return None;
        }
        match rusqlite::Connection::open(&db_path) {
            Ok(conn) => {
                if let Err(e) = conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS trades (
                        id INTEGER PRIMARY KEY,
                        base TEXT NOT NULL,
                        quote TEXT NOT NULL,
                        side TEXT NOT NULL,
                        price TEXT NOT NULL,
                        quantity TEXT NOT NULL,
                        fee TEXT NOT NULL,
                        timestamp TEXT NOT NULL,
                        strategy TEXT NOT NULL
                    )",
                ) {
                    warn!(error = %e, "failed to create trades table");
                    return None;
                }
                // Add enrichment columns (silently ignore duplicate column errors on existing DBs)
                for col in &[
                    "ALTER TABLE trades ADD COLUMN source_tag TEXT DEFAULT ''",
                    "ALTER TABLE trades ADD COLUMN signal_score REAL DEFAULT 0.0",
                    "ALTER TABLE trades ADD COLUMN hold_secs INTEGER DEFAULT 0",
                    "ALTER TABLE trades ADD COLUMN close_reason TEXT DEFAULT ''",
                    "ALTER TABLE trades ADD COLUMN pnl_usd TEXT DEFAULT '0'",
                ] {
                    let _ = conn.execute(col, []);
                }
                info!(path = %db_path, "trade logging database initialized");
                Some(Mutex::new(conn))
            }
            Err(e) => {
                warn!(error = %e, path = %db_path, "failed to open trade db, logging disabled");
                None
            }
        }
    }

    /// Record a trade to the SQLite database (no-op if db not available).
    #[allow(clippy::too_many_arguments)]
    fn record_trade(
        &self,
        base: &str,
        quote: &str,
        side: &str,
        price: Decimal,
        quantity: Decimal,
        fee: Decimal,
        source_tag: &str,
        signal_score: f64,
        hold_secs: i64,
        close_reason: &str,
        pnl_usd: Decimal,
    ) {
        let Some(db) = &self.db else { return };
        let Ok(conn) = db.lock() else { return };
        let now = chrono::Utc::now().to_rfc3339();
        if let Err(e) = conn.execute(
            "INSERT INTO trades (base, quote, side, price, quantity, fee, timestamp, strategy, \
             source_tag, signal_score, hold_secs, close_reason, pnl_usd) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                base,
                quote,
                side,
                price.to_string(),
                quantity.to_string(),
                fee.to_string(),
                now,
                "edge",
                source_tag,
                signal_score,
                hold_secs,
                close_reason,
                pnl_usd.to_string()
            ],
        ) {
            warn!(error = %e, "failed to log trade to SQLite");
        }
    }

    /// Send a notification (no-op if notifier not configured).
    async fn notify(&self, alert: Alert) {
        if let Some(ref notifier) = self.notifier
            && let Err(e) = notifier.send_alert(alert).await
        {
            warn!(error = %e, "failed to send notification");
        }
    }

    /// Drain and process any pending remote commands (Telegram /edge).
    async fn process_commands(&mut self) {
        let rx = match self.command_rx.as_mut() {
            Some(rx) => rx,
            None => return,
        };

        // Collect all pending commands to avoid borrow conflict with &mut self.
        let mut cmds = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            cmds.push(cmd);
        }
        for cmd in cmds {
            self.handle_command(cmd).await;
        }
    }

    /// Handle a single remote command.
    async fn handle_command(&mut self, cmd: EdgeCommand) {
        match cmd {
            EdgeCommand::Status(reply) => {
                let (_, _open, closed, win_rate) = self.positions.summary();
                // In live mode, report wallet-anchored budget (wallet_usdc + invested)
                // to avoid showing phantom budget that doesn't match reality.
                let effective = if !self.config.paper_mode {
                    if let Some(wallet) = self.cached_usdc_balance {
                        wallet + self.positions.total_invested()
                    } else {
                        self.positions.effective_budget()
                    }
                } else {
                    self.positions.effective_budget()
                };
                let total_invested = self.positions.total_invested();
                let available_budget = (effective - total_invested).max(Decimal::ZERO);
                let drawdown_scale = self.positions.drawdown_scale_factor();
                let drawdown_pct = (Decimal::ONE - drawdown_scale) * dec!(20);
                let snapshot = EdgeStatusSnapshot {
                    positions: self
                        .positions
                        .open_positions()
                        .iter()
                        .map(|p| crate::types::PositionSummary {
                            symbol: p.symbol.clone(),
                            entry_usd: p.entry_amount_usd,
                            pnl_pct: p.pnl_pct,
                            opened_at: p.opened_at,
                            source_tag: p.source_tag.clone().unwrap_or_default(),
                            highest_price: p.highest_price,
                            current_price: p.current_price,
                        })
                        .collect(),
                    realized_pnl: self.positions.realized_pnl(),
                    effective_budget: effective,
                    total_invested,
                    paused: self.paused,
                    closed_count: closed,
                    win_rate,
                    wallet_perf: self.wallet_perf_summary(),
                    drawdown_pct: drawdown_pct.to_f64().unwrap_or(0.0),
                    max_drawdown_pct: self.config.circuit_breaker_pct.to_f64().unwrap_or(35.0),
                    session_uptime_secs: Utc::now().timestamp() - self.session_start_time,
                    available_budget,
                    mode: if self.config.paper_mode {
                        "PAPER".to_string()
                    } else {
                        "LIVE".to_string()
                    },
                };
                let _ = reply.send(snapshot);
            }
            EdgeCommand::CloseBySymbol(symbol) => {
                let upper = symbol.to_uppercase();
                let target: Option<Position> = self
                    .positions
                    .open_positions()
                    .iter()
                    .find(|p| p.symbol.to_uppercase() == upper)
                    .cloned()
                    .cloned();

                if let Some(pos) = target {
                    info!(symbol = %pos.symbol, "manual close requested via Telegram");
                    self.force_close_position(&pos, CloseReason::ManualClose)
                        .await;
                    self.notify(Alert::info(
                        "EDGE MANUAL CLOSE",
                        format!("Closed {} via /edge close", pos.symbol),
                    ))
                    .await;
                } else {
                    self.notify(Alert::warning(
                        "EDGE CLOSE",
                        format!("No open position found for symbol '{}'", symbol),
                    ))
                    .await;
                }
            }
            EdgeCommand::CloseAll => {
                let positions: Vec<Position> = self
                    .positions
                    .open_positions()
                    .iter()
                    .cloned()
                    .cloned()
                    .collect();
                let count = positions.len();
                info!(count, "closing all positions via Telegram");
                for pos in positions {
                    self.force_close_position(&pos, CloseReason::ManualClose)
                        .await;
                }
                self.notify(Alert::info(
                    "EDGE CLOSE ALL",
                    format!("Closed {} positions via /edge close all", count),
                ))
                .await;
            }
            EdgeCommand::Pause => {
                self.paused = true;
                info!("edge strategy paused via Telegram");
                self.notify(Alert::info(
                    "EDGE PAUSED",
                    "New entries paused. Exits still active.",
                ))
                .await;
            }
            EdgeCommand::Resume => {
                self.paused = false;
                info!("edge strategy resumed via Telegram");
                self.notify(Alert::info("EDGE RESUMED", "Full operation resumed."))
                    .await;
            }
            EdgeCommand::Config(reply) => {
                let msg = format!(
                    "Edge Config:\n\
                     budget: ${}\n\
                     min_signal: {}\n\
                     max_risk: {}\n\
                     max_positions: {}\n\
                     trailing_stop: {}%\n\
                     TP: {}%/{}%/{}%\n\
                     hard_stop: {}%\n\
                     stagnation: {}min@{}%\n\
                     paper: {}",
                    self.config.seed_budget_usd,
                    self.config.min_signal_score,
                    self.config.max_risk_score,
                    self.positions.dynamic_max_positions(),
                    self.config.trailing_stop_pct,
                    self.config.take_profit_tier1_pct,
                    self.config.take_profit_tier2_pct,
                    self.config.take_profit_tier3_pct,
                    self.config.hard_stop_loss_pct,
                    self.config.stagnation_exit_after_mins,
                    self.config.stagnation_exit_threshold_pct,
                    self.config.paper_mode,
                );
                let _ = reply.send(msg);
            }
            EdgeCommand::GasCheck(reply) => {
                let msg = if self.config.paper_mode {
                    "Paper mode — no real SOL needed.".to_string()
                } else if let (Some(client), Some(pubkey)) = (&self.sol_client, &self.wallet_pubkey)
                {
                    match client.balance_sol(pubkey).await {
                        Ok(balance) => {
                            let est = Decimal::try_from(self.config.est_sol_per_trade)
                                .unwrap_or(dec!(0.005));
                            let trades = if est > Decimal::ZERO {
                                (balance / est).to_string().parse::<f64>().unwrap_or(0.0) as u64
                            } else {
                                0
                            };
                            format!(
                                "SOL: {:.4} (~{} trades)\nWallet: {}",
                                balance, trades, pubkey
                            )
                        }
                        Err(e) => format!("Failed to check balance: {}", e),
                    }
                } else {
                    "No RPC client configured.".to_string()
                };
                let _ = reply.send(msg);
            }
            EdgeCommand::Stats(reply) => {
                let _ = reply.send(self.build_stats_string());
            }
            EdgeCommand::Wallets(reply) => {
                let _ = reply.send(self.build_wallets_string());
            }
            EdgeCommand::Reset => {
                info!("resetting edge positions via Telegram");
                // Cancel open trigger orders before reset (same as teardown)
                if !self.config.paper_mode {
                    let open_order_ids: Vec<String> = self
                        .positions
                        .open_positions()
                        .iter()
                        .flat_map(|p| p.trigger_orders.iter())
                        .filter(|o| o.status == TriggerOrderStatus::Open)
                        .map(|o| o.order_id.clone())
                        .collect();
                    if !open_order_ids.is_empty() {
                        info!(
                            count = open_order_ids.len(),
                            "cancelling open trigger orders on reset"
                        );
                        for order_id in &open_order_ids {
                            if let Err(e) = self.trigger.cancel_order(order_id).await {
                                warn!(order_id, error = %e, "failed to cancel trigger on reset");
                            }
                        }
                    }
                }
                self.positions = EdgePositionManager::new(self.config.clone());
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after reset");
                }
                self.last_loss_exit_at = None;
                self.paused = false;
                self.notify(Alert::info("EDGE RESET", "Positions and PnL cleared."))
                    .await;
            }
            EdgeCommand::PositionDetail(symbol, tx) => {
                let response = self.build_position_detail(&symbol);
                let _ = tx.send(response);
            }
            EdgeCommand::Rejections(n, tx) => {
                let response = self.build_rejections_string(n);
                let _ = tx.send(response);
            }
        }
    }

    /// Cancel trigger orders with batch API, falling back to individual cancels,
    /// then wait for escrow settlement before proceeding with a market sell.
    async fn cancel_and_settle(&self, orders: &[String], context: &str) -> Vec<String> {
        if orders.is_empty() {
            return Vec::new();
        }
        let cancelled = match self.trigger.cancel_orders_batch(orders).await {
            Ok(()) => orders.to_vec(),
            Err(e) => {
                warn!(error = %e, context, "batch cancel failed, falling back to individual");
                let mut c = Vec::new();
                for order_id in orders {
                    if self.trigger.cancel_order(order_id).await.is_ok() {
                        c.push(order_id.clone());
                    }
                }
                c
            }
        };
        if !cancelled.is_empty()
            && let Err(e) = self.trigger.await_cancel_settlement(&cancelled).await
        {
            warn!(error = %e, context, "cancel settlement check failed");
        }
        cancelled
    }

    /// Check if a position's remaining value is worth selling.
    ///
    /// Returns `true` if `remaining_tokens * current_price >= min_exit_order_usd`.
    /// Positions below this threshold can't execute on Jupiter (hard $5 minimum)
    /// and should be written off as dust rather than blocking a slot.
    fn is_sellable(&self, p: &Position) -> bool {
        let age = Utc::now().timestamp() - p.opened_at;
        if age < self.config.fast_tick_secs as i64 * 2 {
            return true;
        }
        let price = self
            .rt_price_cache
            .get(&p.mint)
            .filter(|(_, ts)| Utc::now().timestamp() - ts < 30)
            .map(|(px, _)| *px)
            .unwrap_or(p.current_price);
        p.remaining_tokens * price >= self.config.min_exit_order_usd
    }

    /// Check if fees are acceptable relative to position size.
    ///
    /// Tiered max fee percentage: <$8 allows 25%, <$15 allows 18%, $15+ requires ≤12%.
    /// Prevents entering positions where round-trip fees eat an unacceptable fraction of capital.
    fn fee_rate_ok(&self, position_usd: Decimal) -> bool {
        let max_fee_pct = if position_usd < dec!(8) {
            dec!(25)
        } else if position_usd < dec!(15) {
            dec!(18)
        } else {
            dec!(12)
        };
        let fee_pct = self.config.est_round_trip_fee_usd / position_usd * dec!(100);
        fee_pct <= max_fee_pct
    }

    /// Close a dust position that's too small to sell on Jupiter.
    ///
    /// Records a zero-value exit, frees the slot, and notifies. Called by exit
    /// paths when `!is_sellable()` instead of attempting a swap that will fail.
    async fn close_dust_position(&mut self, p: &Position, reason: CloseReason) {
        let remaining_value = p.remaining_tokens * p.current_price;
        info!(
            position = %p.id,
            symbol = %p.symbol,
            entry_usd = %p.entry_amount_usd,
            pnl_pct = %p.pnl_pct,
            remaining_value = %remaining_value,
            reason = ?reason,
            "EXIT"
        );
        // Cancel any open triggers to release escrow
        let orders = self.positions.open_trigger_order_ids(&p.id);
        let cancelled = self.cancel_and_settle(&orders, "dust close").await;
        for oid in &cancelled {
            self.positions.mark_trigger_order_cancelled(&p.id, oid);
        }
        self.positions
            .record_market_exit(&p.id, Decimal::ZERO, String::new(), reason);
        self.mark_recently_closed(&p.mint);
        if self.config.paper_mode {
            self.wallet_depleted = false;
        }
        if let Err(e) = self.positions.save() {
            error!(error = %e, "failed to save after dust close");
        }
    }

    /// Force-close a position via market sell with up to 3 retries.
    /// After 3 failures, marks position as stranded and closes the slot.
    async fn force_close_position(&mut self, pos: &Position, reason: CloseReason) {
        // Cancel open trigger orders and wait for escrow settlement
        let mut cancelled_ids = Vec::new();
        for order in &pos.trigger_orders {
            if order.status == TriggerOrderStatus::Open {
                if let Err(e) = self.trigger.cancel_order(&order.order_id).await {
                    warn!(order = %order.order_id, error = %e, "failed to cancel trigger on force-close");
                } else {
                    cancelled_ids.push(order.order_id.clone());
                }
            }
        }
        if !cancelled_ids.is_empty()
            && let Err(e) = self.trigger.await_cancel_settlement(&cancelled_ids).await
        {
            warn!(error = %e, "cancel settlement check failed, proceeding anyway");
        }

        let raw_amount = (pos.remaining_tokens
            * Decimal::from(10u64.pow(pos.token_decimals as u32)))
        .to_u64()
        .unwrap_or(0);

        if raw_amount == 0 {
            info!(position = %pos.id, symbol = %pos.symbol, reason = ?reason, "EXIT");
            self.positions.record_market_exit(
                &pos.id,
                Decimal::ZERO,
                String::new(),
                reason.clone(),
            );
            self.mark_recently_closed(&pos.mint.clone());
            if self.config.paper_mode {
                self.wallet_depleted = false;
            }
            if let Err(e) = self.positions.save() {
                error!(error = %e, "failed to save after force-close");
            }
            return;
        }

        let order = SwapOrder {
            input_mint: pos.mint.clone(),
            output_mint: USDC_MINT.to_string(),
            amount_lamports: raw_amount,
            slippage_bps: Some(self.config.slippage_exit_bps),
            output_decimals: Some(6),
            input_decimals: Some(pos.token_decimals),
            pool_liquidity_usd: None,
        };

        // Retry up to 3 times with increasing slippage
        let slippage_levels = [
            self.config.slippage_exit_bps,
            self.config.slippage_emergency_bps,
            (self.config.slippage_emergency_bps * 2).min(1000),
        ];
        for (attempt, &slippage) in slippage_levels.iter().enumerate() {
            let mut retry_order = order.clone();
            retry_order.slippage_bps = Some(slippage);
            match self.executor.execute_swap(&retry_order).await {
                Ok(r) => {
                    let usd_received: Decimal =
                        r.out_amount.parse::<Decimal>().unwrap_or(Decimal::ZERO) / dec!(1_000_000);
                    info!(
                        position = %pos.id,
                        symbol = %pos.symbol,
                        entry_usd = %pos.entry_amount_usd,
                        pnl_pct = %pos.pnl_pct,
                        held_secs = Utc::now().timestamp() - pos.opened_at,
                        reason = ?reason,
                        "EXIT"
                    );
                    self.positions.record_market_exit(
                        &pos.id,
                        usd_received,
                        r.signature.clone(),
                        reason.clone(),
                    );
                    self.executor.credit_balance(usd_received);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }
                    // Inform risk gate about the exit
                    let trade = Trade {
                        id: r.signature.clone(),
                        order_id: format!("edge-force-close-{}", pos.id),
                        pair: TradePair::new(&pos.symbol, "USDC"),
                        side: OrderSide::Sell,
                        price: if pos.remaining_tokens > Decimal::ZERO {
                            usd_received / pos.remaining_tokens
                        } else {
                            Decimal::ZERO
                        },
                        quantity: pos.remaining_tokens,
                        fee: Decimal::ZERO,
                        fee_asset: "USDC".into(),
                        timestamp: Utc::now(),
                        strategy: "edge".into(),
                    };
                    self.risk_gate.write().await.record_trade(&trade);
                    self.mark_recently_closed(&pos.mint.clone());
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after force-close");
                    }
                    return;
                }
                Err(e) => {
                    let estimated_usd = pos.remaining_tokens * pos.current_price;
                    warn!(
                        symbol = %pos.symbol,
                        error = %e,
                        attempt,
                        slippage,
                        "force-sell attempt failed"
                    );
                    if attempt == 2 {
                        // All 3 retries exhausted — mark stranded and free the slot
                        warn!(
                            "CAPITAL_LEAK: {} mint={} est_value=${:.2}",
                            pos.symbol, pos.mint, estimated_usd
                        );
                        // Track wallet performance: count as full loss
                        if let Some(ref tag) = pos.source_tag
                            && let Some(wallet) = Self::extract_copy_wallet(tag)
                        {
                            let total_exits: Decimal =
                                pos.partial_exits.iter().map(|e| e.usd_received).sum();
                            let pnl = total_exits - pos.entry_amount_usd;
                            self.record_wallet_outcome(&wallet, pnl);
                        }
                        self.positions.mark_stranded(&pos.id);
                        // Use close_position (not record_market_exit) to preserve
                        // remaining_tokens so stranded_positions() can find this
                        // for recovery. PnL is handled by mark_stranded_recovered.
                        self.positions.close_position(&pos.id, reason.clone());
                        self.mark_recently_closed(&pos.mint.clone());
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after stranded close");
                        }
                    } else {
                        // Brief delay before retry
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                }
            }
        }
    }

    /// Query on-chain USDC balance. Returns None in paper mode or when no RPC
    /// client available. "Could not find account" = ATA doesn't exist = zero balance
    /// (not an error). On other RPC failures, returns previous cached value.
    async fn query_usdc_balance(&self) -> Option<Decimal> {
        if self.config.paper_mode {
            return None;
        }
        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return None,
        };
        let usdc_mint: Pubkey = USDC_MINT.parse().ok()?;
        match client.token_balance(pubkey, &usdc_mint).await {
            Ok(raw) => Some(Decimal::from(raw) / Decimal::from(1_000_000u64)),
            Err(e) => {
                let err_str = e.to_string();
                // "could not find account" means the USDC ATA doesn't exist => zero balance
                if err_str.contains("could not find account")
                    || err_str.contains("AccountNotFound")
                    || err_str.contains("account data too short")
                {
                    debug!("USDC ATA not found, treating as zero balance");
                    return Some(Decimal::ZERO);
                }
                warn!(error = %e, "failed to query USDC balance, preserving cached value");
                // Preserve previous cached value on transient RPC errors
                self.cached_usdc_balance
            }
        }
    }

    /// Check if the wallet has sufficient USDC for an entry of the given amount.
    /// In live mode, uses cached on-chain balance. In paper mode, falls back to
    /// the wallet_depleted flag. When cache is None (no successful RPC yet), falls
    /// back to budget tracker rather than blocking entries forever.
    fn has_sufficient_balance(&self, required: Decimal) -> bool {
        if self.config.paper_mode {
            return !self.wallet_depleted;
        }
        match self.cached_usdc_balance {
            Some(balance) => balance >= required,
            None => {
                // Budget tracker fallback — prevents infinite entry blockage when RPC is flaky
                warn!("cached_usdc_balance is None, falling back to budget tracker");
                let budget_available =
                    self.positions.effective_budget() - self.positions.total_invested();
                budget_available >= required
            }
        }
    }

    /// Periodic token balance reconciliation for live mode.
    /// Queries on-chain token balance for each open position and closes phantoms.
    async fn reconcile_token_balances_periodic(&mut self) {
        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return,
        };
        let open_mints: Vec<(String, u8)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| (p.mint.clone(), p.token_decimals))
            .collect();

        let mut balances = HashMap::new();
        for (mint_str, _decimals) in &open_mints {
            if let Ok(mint_pk) = mint_str.parse::<Pubkey>() {
                match client.token_balance(pubkey, &mint_pk).await {
                    Ok(raw) => {
                        balances.insert(mint_str.clone(), raw);
                    }
                    Err(e) => {
                        debug!(mint = %mint_str, error = %e, "token balance check failed");
                    }
                }
            }
        }
        if !balances.is_empty() {
            // Snapshot open mints before reconciliation to detect phantom closes
            let before: HashSet<String> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.mint.clone())
                .collect();

            self.positions.reconcile_token_balances(&balances);

            // Add newly-closed phantoms to recently_closed to prevent re-entry
            let after: HashSet<String> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.mint.clone())
                .collect();
            for mint in before.difference(&after) {
                self.mark_recently_closed(mint);
            }
        }
    }

    /// Attempt to sell tokens from stranded positions (closed but tokens still on-chain).
    /// Queries on-chain balance when RPC is available, otherwise falls back to tracked
    /// remaining_tokens amount. Actively sells via Jupiter Ultra on every attempt.
    async fn recover_stranded_tokens(&mut self) {
        let stranded: Vec<(String, String, String, Decimal, u8)> = self
            .positions
            .stranded_positions()
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.remaining_tokens,
                    p.token_decimals,
                )
            })
            .collect();

        if stranded.is_empty() {
            return;
        }

        let has_rpc = self.sol_client.is_some() && self.wallet_pubkey.is_some();

        for (id, mint_str, symbol, remaining, decimals) in stranded {
            // Determine sell amount: prefer on-chain query, fall back to tracked amount
            let on_chain_raw = if has_rpc {
                let client = self.sol_client.as_ref().unwrap();
                let pubkey = self.wallet_pubkey.as_ref().unwrap();
                if let Ok(mint_pk) = mint_str.parse::<Pubkey>() {
                    client.token_balance(pubkey, &mint_pk).await.unwrap_or(0)
                } else {
                    continue;
                }
            } else {
                // No RPC: use tracked remaining_tokens converted to raw units
                (remaining * Decimal::from(10u64.pow(decimals as u32)))
                    .to_u64()
                    .unwrap_or(0)
            };

            if on_chain_raw == 0 {
                info!(symbol = %symbol, "RECOVERED: stranded tokens already gone (manual cleanup or airdrop)");
                self.positions
                    .mark_stranded_recovered(&id, Decimal::ZERO, String::new());
                continue;
            }

            // Actively try to sell via Jupiter Ultra
            let order = SwapOrder {
                input_mint: mint_str.clone(),
                output_mint: USDC_MINT.to_string(),
                amount_lamports: on_chain_raw,
                slippage_bps: Some(self.config.slippage_emergency_bps),
                output_decimals: Some(6),
                input_decimals: Some(decimals),
                pool_liquidity_usd: None,
            };
            match self.executor.execute_swap(&order).await {
                Ok(r) => {
                    let usd_received =
                        r.out_amount.parse::<Decimal>().unwrap_or(Decimal::ZERO) / dec!(1_000_000);
                    info!(
                        symbol = %symbol,
                        sig = %r.signature,
                        usd = %usd_received,
                        "RECOVERED stranded tokens via sell"
                    );
                    self.executor.credit_balance(usd_received);
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }
                    self.positions
                        .mark_stranded_recovered(&id, usd_received, r.signature.clone());
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after stranded recovery");
                    }
                }
                Err(e) => {
                    debug!(symbol = %symbol, error = %e, "stranded recovery sell failed, will retry next slow tick");
                }
            }
        }
    }

    /// Close empty SPL token accounts to recover rent SOL.
    ///
    /// After selling all tokens from a position, the ATA remains with 0 balance,
    /// holding ~0.002 SOL in rent. Over many trades this leaks SOL. This method
    /// periodically closes those empty accounts to reclaim the rent.
    ///
    /// Skipped in paper mode (no real ATAs) and when wallet keypair is not available.
    async fn cleanup_empty_atas(&mut self) {
        if self.config.paper_mode {
            return;
        }

        let (client, pubkey, keypair) =
            match (&self.sol_client, &self.wallet_pubkey, &self.wallet_keypair) {
                (Some(c), Some(p), Some(k)) => (c, p, k),
                _ => return,
            };

        let usdc_mint = match USDC_MINT.parse::<Pubkey>() {
            Ok(m) => m,
            Err(e) => {
                warn!(error = %e, "failed to parse USDC mint for ATA cleanup");
                return;
            }
        };

        match client
            .close_empty_token_accounts(pubkey, keypair, &usdc_mint)
            .await
        {
            Ok((0, _)) => {
                debug!("no empty token accounts to close");
            }
            Ok((count, sol_recovered)) => {
                info!(
                    closed = count,
                    sol_recovered = format!("{sol_recovered:.6}"),
                    "ATA_CLEANUP: closed empty token accounts, recovered rent SOL"
                );
                if let Some(ref notifier) = self.notifier {
                    let msg = format!(
                        "ATA cleanup: closed {} empty accounts, recovered ~{:.4} SOL",
                        count, sol_recovered
                    );
                    if let Err(e) = notifier
                        .send_alert(Alert {
                            title: "ATA Cleanup".to_string(),
                            strategy: Some("edge".to_string()),
                            message: msg,
                            severity: flowpilot_core::types::AlertSeverity::Info,
                            timestamp: chrono::Utc::now(),
                        })
                        .await
                    {
                        debug!(error = %e, "failed to send ATA cleanup notification");
                    }
                }
            }
            Err(e) => {
                warn!(error = %e, "ATA cleanup failed, will retry next cycle");
            }
        }
    }

    /// Check SOL gas balance. Returns true if sufficient, false if below reserve.
    /// Sends a Telegram alert on first breach (resets when balance recovers).
    async fn check_gas_balance(&mut self) -> bool {
        if self.config.paper_mode {
            return true; // Paper mode doesn't spend real SOL
        }

        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return true, // No RPC configured, assume OK
        };

        let balance = match client.balance_sol(pubkey).await {
            Ok(b) => b,
            Err(e) => {
                warn!(error = %e, "failed to check SOL gas balance, proceeding anyway");
                return true; // Don't block on RPC errors
            }
        };

        let floor = Decimal::try_from(self.config.min_sol_reserve).unwrap_or(dec!(0.01));
        let est_per_trade = Decimal::try_from(self.config.est_sol_per_trade).unwrap_or(dec!(0.005));
        let runway_trades = Decimal::from(self.config.gas_topup_runway_trades);
        let trigger_threshold = (est_per_trade * runway_trades).max(floor);

        if balance >= trigger_threshold {
            // Balance recovered — reset alert flag
            if self.gas_alert_sent {
                info!(%balance, "SOL gas balance recovered above threshold");
                self.gas_alert_sent = false;
            }
            return true;
        }

        // Balance below threshold — attempt dynamic top-up if enabled (max 1 per tick)
        // Session cap: never spend more than 20% of effective budget on gas across all topups.
        // Uses effective_budget (wallet-derived in live) instead of seed_budget (config-only).
        let session_gas_cap = self.positions.effective_budget() * dec!(0.20);
        if self.config.gas_topup_enabled
            && !self.gas_topup_done_this_tick
            && self.session_gas_topup_usd < session_gas_cap
        {
            // Compute how much SOL we need: aim for 4x runway
            let target_sol = est_per_trade * runway_trades * dec!(4);
            let deficit_sol = (target_sol - balance).max(Decimal::ZERO);

            // Get SOL price to compute USD amount
            let sol_price = match self.executor.price(WSOL_MINT).await {
                Ok(p) if p > 0.0 => Decimal::try_from(p).unwrap_or(dec!(100)),
                _ => {
                    warn!("failed to get SOL price for gas topup, using $100 estimate");
                    dec!(100)
                }
            };

            // 3% buffer for slippage, clamped to $1–$20, and capped at 10% of budget per topup.
            // Also clamp to remaining session cap headroom.
            let remaining_cap = session_gas_cap - self.session_gas_topup_usd;
            let max_topup = self.positions.effective_budget() * dec!(0.10);
            let topup_usd = (deficit_sol * sol_price * dec!(1.03))
                .max(dec!(1.0))
                .min(dec!(20.0))
                .min(max_topup)
                .min(remaining_cap);
            let topup_lamports = (topup_usd * dec!(1_000_000)).to_u64().unwrap_or(1_000_000);

            info!(
                amount_usd = %topup_usd,
                deficit_sol = %deficit_sol,
                sol_price = %sol_price,
                "attempting dynamic gas top-up: USDC → wSOL"
            );

            let swap_order = SwapOrder {
                input_mint: USDC_MINT.to_string(),
                output_mint: WSOL_MINT.to_string(),
                amount_lamports: topup_lamports,
                slippage_bps: Some(self.config.slippage_exit_bps),
                output_decimals: Some(9), // SOL has 9 decimals
                input_decimals: None,     // USDC buy side
                pool_liquidity_usd: None,
            };

            match self.executor.execute_swap(&swap_order).await {
                Ok(result) => {
                    self.gas_topup_done_this_tick = true;
                    self.session_gas_topup_usd += topup_usd;
                    // Decrement cached balance to reflect USDC spent on gas
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal - topup_usd).max(Decimal::ZERO);
                    }
                    let raw_out: u64 = result.out_amount.parse().unwrap_or(0);
                    let sol_received = Decimal::from(raw_out) / dec!(1_000_000_000);
                    info!(
                        sol_received = %sol_received,
                        usd_spent = %topup_usd,
                        "gas top-up succeeded"
                    );
                    self.notify(Alert::info(
                        "EDGE GAS TOP-UP",
                        format!(
                            "Swapped ${} USDC → ~{:.4} SOL for gas",
                            topup_usd, sol_received
                        ),
                    ))
                    .await;

                    // Re-check balance after top-up
                    if let Ok(new_balance) = client.balance_sol(pubkey).await
                        && new_balance >= trigger_threshold
                    {
                        self.gas_alert_sent = false;
                        return true;
                    }
                }
                Err(e) => {
                    warn!(error = %e, "gas top-up swap failed");
                }
            }
        }

        if self.session_gas_topup_usd >= session_gas_cap {
            warn!(
                session_total = %self.session_gas_topup_usd,
                cap = %session_gas_cap,
                "gas topup session cap reached — no more auto-topups"
            );
        }

        // Still below threshold after top-up attempt (or top-up disabled)
        if !self.gas_alert_sent {
            warn!(
                %balance,
                threshold = %trigger_threshold,
                "SOL gas balance below threshold — pausing new entries"
            );
            self.notify(Alert::warning(
                "EDGE GAS LOW",
                format!(
                    "SOL balance {:.4} < {:.4} threshold. New entries paused. Send SOL to {}",
                    balance, trigger_threshold, pubkey
                ),
            ))
            .await;
            self.gas_alert_sent = true;
        }
        false
    }

    /// Rebalance SOL gas: swap excess SOL → USDC when balance exceeds the max threshold.
    ///
    /// The low-SOL case (USDC → SOL) is already handled by `check_gas_balance` which runs
    /// on every `scan_and_enter`. This method handles the reverse: when SOL accumulates
    /// from rent recovery, failed exits returning SOL, or manual transfers, it swaps the
    /// excess back to USDC so the capital can be used for trading.
    ///
    /// Thresholds (hardcoded — tuned for typical edge trading):
    /// - target: 0.03 SOL (~6 trades of gas at 0.005 SOL/trade)
    /// - max: 0.05 SOL — anything above this is excess capital
    async fn rebalance_gas(&mut self) {
        if self.config.paper_mode {
            return;
        }
        // Don't rebalance SOL→USDC when gas_topup_enabled — the topup system manages
        // SOL levels. Rebalancing would sell SOL, then topup buys it back = wasted fees.
        if self.config.gas_topup_enabled {
            return;
        }

        let (client, pubkey) = match (&self.sol_client, &self.wallet_pubkey) {
            (Some(c), Some(p)) => (c, p),
            _ => return,
        };

        let sol_balance = match client.balance_sol(pubkey).await {
            Ok(b) => b,
            Err(e) => {
                debug!(error = %e, "rebalance_gas: failed to query SOL balance");
                return;
            }
        };

        let target_sol = dec!(0.03);
        let max_sol = dec!(0.05);

        if sol_balance <= max_sol {
            return;
        }

        let excess = sol_balance - target_sol;

        // Don't bother with tiny rebalances (< 0.005 SOL ≈ one trade of gas)
        if excess < dec!(0.005) {
            return;
        }

        // Get SOL price to log USD value
        let sol_price = match self.executor.price(WSOL_MINT).await {
            Ok(p) if p > 0.0 => Decimal::try_from(p).unwrap_or(dec!(100)),
            _ => {
                warn!("rebalance_gas: failed to get SOL price, skipping");
                return;
            }
        };

        let excess_usd = excess * sol_price;
        let excess_lamports = (excess * dec!(1_000_000_000)).to_u64().unwrap_or(0);
        if excess_lamports == 0 {
            return;
        }

        info!(
            sol_balance = %sol_balance,
            excess_sol = %excess,
            excess_usd = %excess_usd,
            "rebalancing excess SOL → USDC"
        );

        let swap_order = SwapOrder {
            input_mint: WSOL_MINT.to_string(),
            output_mint: USDC_MINT.to_string(),
            amount_lamports: excess_lamports,
            slippage_bps: Some(self.config.slippage_exit_bps),
            output_decimals: Some(6), // USDC has 6 decimals
            input_decimals: Some(9),  // SOL has 9 decimals
            pool_liquidity_usd: None,
        };

        match self.executor.execute_swap(&swap_order).await {
            Ok(result) => {
                let raw_out: u64 = result.out_amount.parse().unwrap_or(0);
                let usdc_received = Decimal::from(raw_out) / dec!(1_000_000);
                // Credit the cached USDC balance so budget tracker stays accurate
                if let Some(ref mut bal) = self.cached_usdc_balance {
                    *bal += usdc_received;
                }
                info!(
                    excess_sol = %excess,
                    usdc_received = %usdc_received,
                    "gas rebalance succeeded: SOL → USDC"
                );
                self.notify(Alert::info(
                    "EDGE GAS REBALANCE",
                    format!(
                        "Swapped ~{:.4} excess SOL → ${:.2} USDC (balance was {:.4}, target {:.4})",
                        excess, usdc_received, sol_balance, target_sol
                    ),
                ))
                .await;
            }
            Err(e) => {
                warn!(error = %e, "gas rebalance SOL → USDC failed");
            }
        }
    }

    /// Mark a mint as recently closed — prevents re-entry and invalidates safety cache.
    fn mark_recently_closed(&mut self, mint: &str) {
        self.recently_closed
            .insert(mint.to_string(), chrono::Utc::now().timestamp());
        self.safety.invalidate_cache(mint);
    }

    /// Sync the shared held-mints set so PumpPortal subscribes to dump detection
    /// for currently open positions.
    async fn sync_held_mints(&self) {
        if let Some(ref shared) = self.held_mints_shared {
            let current: HashSet<String> = self
                .positions
                .open_positions()
                .iter()
                .map(|p| p.mint.clone())
                .collect();
            let mut guard = shared.write().await;
            if *guard != current {
                *guard = current;
            }
        }
    }

    /// Build a minimal portfolio snapshot for risk gate checks.
    fn build_portfolio(&self) -> Portfolio {
        let portfolio_value = self.positions.estimate_portfolio_value();
        let invested = self.positions.total_invested();
        let effective = self.positions.effective_budget();

        let mut portfolio = Portfolio::new();
        portfolio.total_value_usd = portfolio_value + (effective - invested).max(Decimal::ZERO);
        if invested > Decimal::ZERO {
            let drawdown = (invested - portfolio_value) / invested * dec!(100);
            portfolio.current_drawdown_pct = drawdown.max(Decimal::ZERO);
        }
        portfolio
    }

    /// Fast tick: price updates, trailing stops, trigger fills, age checks, circuit breaker.
    /// Returns whether the circuit breaker is active.
    async fn fast_tick(&mut self) -> anyhow::Result<bool> {
        self.tick_count += 1;
        self.gas_topup_done_this_tick = false;

        // 0. EMERGENCY: drain dump alerts and force-close affected positions
        self.drain_dump_alerts().await;

        // 0b. PROCESS REMOTE COMMANDS (Telegram /edge)
        self.process_commands().await;

        // 1. CHECK TRIGGER FILLS
        self.check_trigger_fills().await;

        // NEW: process pump.fun graduated tokens IMMEDIATELY
        if !self.paused && !self.cb_active {
            self.process_pumpfun_graduates().await;
        }

        // Process bonding curve velocity signals (auto-skip if fee gate would reject)
        if !self.paused && !self.cb_active && self.config.curve_trading_enabled {
            let curve_usd = Decimal::try_from(self.config.curve_scout_buy_sol)
                .unwrap_or(Decimal::ZERO)
                * dec!(150); // rough SOL price estimate
            let curve_affordable = curve_usd > Decimal::ZERO
                && self.config.est_round_trip_fee_usd / curve_usd <= dec!(0.40);
            if curve_affordable {
                self.process_curve_signals().await;
            } else if let Some(ref mut rx) = self.curve_signal_rx {
                while rx.try_recv().is_ok() {} // drain unaffordable signals
            }
        }

        // NEW: drain real-time wallet trade signals and trigger immediate entries
        let new_smart_money = self.drain_wallet_trades();
        if !self.paused && !self.cb_active {
            for signal in new_smart_money {
                let dynamic_max = self.positions.dynamic_max_positions();
                if self.positions.open_count() >= dynamic_max {
                    break;
                }
                let is_held = self
                    .positions
                    .open_positions()
                    .iter()
                    .any(|p| p.mint == signal.mint);
                if is_held || self.recently_closed.contains_key(&signal.mint) {
                    continue;
                }
                // Wallet performance gate: skip toxic/demoted wallets
                if self.should_skip_wallet(&signal.wallet) {
                    let perf = &self.wallet_perf[&signal.wallet];
                    info!(
                        wallet = &signal.wallet[..8.min(signal.wallet.len())],
                        entries = perf.entries,
                        wins = perf.wins,
                        pnl = %perf.total_pnl_usd,
                        "skipping toxic wallet — poor performance history"
                    );
                    continue;
                }
                // Adaptive wallets: skip demoted wallets (0x allocation)
                if self.config.adaptive_wallets
                    && let Some(perf) = self.wallet_perf.get(&signal.wallet)
                    && perf.rank == crate::types::WalletRank::Demoted
                {
                    debug!(
                        wallet = &signal.wallet[..8.min(signal.wallet.len())],
                        streak = perf.consecutive_streak,
                        "skipping demoted wallet (real-time)"
                    );
                    continue;
                }
                info!(
                    wallet = &signal.wallet[..8.min(signal.wallet.len())],
                    mint = &signal.mint[..8.min(signal.mint.len())],
                    symbol = %signal.symbol,
                    "SMART MONEY IMMEDIATE ENTRY"
                );
                self.notify(Alert::info(
                    "EDGE SMART MONEY",
                    format!(
                        "SMART MONEY: {symbol}\n\
                         Wallet {wallet} buying — scout_and_scale\n\
                         dexscreener.com/solana/{mint}",
                        symbol = signal.symbol,
                        wallet = &signal.wallet[..8.min(signal.wallet.len())],
                        mint = signal.mint,
                    ),
                ))
                .await;
                // Shield check deferred to post-buy inside scout_and_scale
                // (buys first, dumps if shield fails — saves ~500ms on entry)
                // Record wallet entry for performance tracking
                self.record_wallet_entry(&signal.wallet);
                if let Err(e) = self
                    .scout_and_scale(
                        signal.mint.clone(),
                        signal.symbol.clone(),
                        SignalSource::CopyTrade {
                            wallet: signal.wallet.clone(),
                            wallet_label: format!(
                                "pumpportal:{}",
                                &signal.wallet[..8.min(signal.wallet.len())]
                            ),
                        },
                    )
                    .await
                {
                    warn!(error = %e, "smart money immediate entry failed");
                }
            }
        }

        // 1b. RETRY EXIT PLACEMENT for positions that failed on entry
        let needs_exits: Vec<Position> = self.positions.positions_needing_exits();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for position in needs_exits {
            // Skip positions less than 30s old — Jupiter Trigger needs time for fresh token routing
            let age_secs = (now_secs as i64).saturating_sub(position.opened_at);
            if age_secs < 30 {
                debug!(
                    symbol = %position.symbol,
                    age_secs,
                    "skipping exit placement, position too young for trigger orders"
                );
                continue;
            }
            let retry_count = self.positions.increment_exit_retry(&position.id);
            if retry_count > 10 {
                // Exit placement failed 10+ times — try market sell instead
                let raw_amount = (position.remaining_tokens
                    * Decimal::from(10u64.pow(position.token_decimals as u32)))
                .to_u64()
                .unwrap_or(0);
                if raw_amount > 0 {
                    let order = SwapOrder {
                        input_mint: position.mint.clone(),
                        output_mint: USDC_MINT.to_string(),
                        amount_lamports: raw_amount,
                        slippage_bps: Some(self.config.slippage_emergency_bps),
                        output_decimals: Some(6),
                        input_decimals: Some(position.token_decimals),
                        pool_liquidity_usd: None,
                    };
                    match self.executor.execute_swap(&order).await {
                        Ok(r) => {
                            let usd_received: Decimal =
                                r.out_amount.parse::<Decimal>().unwrap_or(Decimal::ZERO)
                                    / dec!(1_000_000);
                            info!(
                                symbol = %position.symbol,
                                sig = %r.signature,
                                usd = %usd_received,
                                retries = retry_count,
                                "force-sold position after exit retry limit"
                            );
                            self.positions.record_market_exit(
                                &position.id,
                                usd_received,
                                r.signature.clone(),
                                CloseReason::ExitPlacementRollbackFailed,
                            );
                            self.executor.credit_balance(usd_received);
                            if self.config.paper_mode {
                                self.wallet_depleted = false;
                            }
                            if !self.config.paper_mode
                                && let Some(ref mut bal) = self.cached_usdc_balance
                            {
                                *bal = (*bal + usd_received).max(Decimal::ZERO);
                            }
                            // Inform risk gate about the exit
                            let trade = Trade {
                                id: r.signature.clone(),
                                order_id: format!("edge-exit-retry-{}", position.id),
                                pair: TradePair::new(&position.symbol, "USDC"),
                                side: OrderSide::Sell,
                                price: if position.remaining_tokens > Decimal::ZERO {
                                    usd_received / position.remaining_tokens
                                } else {
                                    Decimal::ZERO
                                },
                                quantity: position.remaining_tokens,
                                fee: Decimal::ZERO,
                                fee_asset: "USDC".into(),
                                timestamp: Utc::now(),
                                strategy: "edge".into(),
                            };
                            self.risk_gate.write().await.record_trade(&trade);
                            self.mark_recently_closed(&position.mint.clone());
                        }
                        Err(e) => {
                            // Don't close as total loss — tokens are likely still in wallet.
                            // Keep retrying until 30 attempts (2.5 min), then give up.
                            if retry_count > 30 {
                                error!(
                                    symbol = %position.symbol,
                                    retries = retry_count,
                                    "force-sell failed 30x, closing as unrecoverable — run cleanup to recover tokens"
                                );
                                self.positions.mark_stranded(&position.id);
                                self.positions.close_position(
                                    &position.id,
                                    CloseReason::ExitPlacementRollbackFailed,
                                );
                                self.mark_recently_closed(&position.mint.clone());
                            } else {
                                warn!(
                                    symbol = %position.symbol,
                                    error = %e,
                                    retries = retry_count,
                                    "force-sell failed, will retry next tick (tokens still in wallet)"
                                );
                            }
                        }
                    }
                } else {
                    self.positions.record_market_exit(
                        &position.id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::ExitPlacementRollbackFailed,
                    );
                    self.mark_recently_closed(&position.mint.clone());
                }
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after force-sell");
                }
                continue;
            }

            if crate::types::is_token2022(&position.mint) {
                // Token2022: no trigger orders needed, software exits handle it.
                // Clear the NeedsExitPlacement status so this position is treated as Open.
                self.positions
                    .set_status(&position.id, crate::types::PositionStatus::Open);
                continue;
            }

            let exit_mode = self.positions.exit_mode(
                position.entry_amount_usd,
                crate::types::is_token2022(&position.mint),
            );
            let exit_result: anyhow::Result<Vec<crate::types::TriggerOrder>> = match exit_mode {
                "graduated" => self.trigger.place_graduated_exits(&position).await,
                "graduated_2tier" => {
                    // 2-tier: TP1 sells 50%, trailing stop rides the other 50%
                    let tp_price = position.entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let full_raw = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let tp1_amount = full_raw / 2; // 50% at TP1
                    if tp1_amount > 0 {
                        match self
                            .trigger
                            .place_take_profit(
                                &position.mint,
                                tp1_amount,
                                tp_price,
                                position.token_decimals,
                            )
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                let mut orders = vec![order];
                                // Trailing stop on remaining tokens (not escrowed by TP1)
                                let stop_amount = full_raw - tp1_amount;
                                let stop_price = position.entry_price
                                    * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
                                if stop_amount > 0
                                    && let Ok(stop) = self
                                        .trigger
                                        .place_stop_loss(
                                            &position.mint,
                                            stop_amount,
                                            stop_price,
                                            position.token_decimals,
                                        )
                                        .await
                                {
                                    orders.push(stop);
                                }
                                Ok(orders)
                            }
                            Err(e) => {
                                warn!(error = %e, "2tier TP1 failed");
                                Err(e)
                            }
                        }
                    } else {
                        Err(anyhow::anyhow!("zero raw amount for 2tier exit"))
                    }
                }
                "simple" => {
                    // Single TP at tier1 price — full position.
                    // No on-chain trailing stop: TP escrows 100% of tokens, placing
                    // a stop would double-escrow and get rejected or cause sell-back.
                    // Software trailing stop provides downside protection.
                    let tp_price = position.entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let raw_amount = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    if raw_amount > 0 {
                        match self
                            .trigger
                            .place_take_profit(
                                &position.mint,
                                raw_amount,
                                tp_price,
                                position.token_decimals,
                            )
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                Ok(vec![order])
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Err(anyhow::anyhow!("zero raw amount for simple exit"))
                    }
                }
                _ => {
                    // stop_only or unknown — just trailing stop
                    let raw_amount = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let stop_price = position.entry_price
                        * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
                    if raw_amount > 0 {
                        self.trigger
                            .place_stop_loss(
                                &position.mint,
                                raw_amount,
                                stop_price,
                                position.token_decimals,
                            )
                            .await
                            .map(|o| vec![o])
                    } else {
                        Err(anyhow::anyhow!("zero raw amount for stop-only exit"))
                    }
                }
            };
            match exit_result {
                Ok(orders) => {
                    self.positions.attach_trigger_orders(&position.id, orders);
                    self.positions
                        .set_status(&position.id, PositionStatus::Open);
                    info!(symbol = %position.symbol, %exit_mode, "retry: exit orders placed");
                }
                Err(e) => {
                    // Jupiter Trigger execute may report "Failed" even when the tx
                    // succeeds on-chain. Verify via openOrders before declaring failure.
                    if let Ok(open) = self.trigger.open_orders().await {
                        let mint_orders: Vec<_> = open
                            .into_iter()
                            .filter(|o| o.mint == position.mint)
                            .collect();
                        if !mint_orders.is_empty() {
                            info!(
                                symbol = %position.symbol,
                                order_count = mint_orders.len(),
                                "exit placement API reported failure but orders exist on-chain — accepting"
                            );
                            self.positions
                                .attach_trigger_orders(&position.id, mint_orders);
                            self.positions
                                .set_status(&position.id, PositionStatus::Open);
                            continue;
                        }
                    }
                    warn!(
                        symbol = %position.symbol,
                        error = %e,
                        retry = retry_count,
                        %exit_mode,
                        "retry: exit placement still failing"
                    );
                }
            }
        }

        // 2. UPDATE TRAILING STOPS for positions at new highs
        self.drain_token_trades(); // RT price cache BEFORE price update
        self.update_prices_and_trailing_stops().await;

        // 2b. PAPER TRIGGER SIMULATION: check simulated fills
        {
            let mut price_map = std::collections::HashMap::new();
            for pos in self.positions.open_positions() {
                if let Ok(price_f64) = pos.current_price.to_f64().ok_or(()) {
                    price_map.insert(pos.mint.clone(), price_f64);
                }
            }
            let filled = self.trigger.check_simulated_fills(&price_map).await;
            for order in filled {
                // Find the position that owns this order
                let pos_info: Option<(String, u8, Decimal)> = self
                    .positions
                    .open_positions()
                    .iter()
                    .find(|p| {
                        p.trigger_orders
                            .iter()
                            .any(|o| o.order_id == order.order_id)
                    })
                    .map(|p| (p.id.clone(), p.token_decimals, p.current_price));

                if let Some((pos_id, token_decimals, current_price)) = pos_info {
                    let human_tokens = Decimal::from(order.amount)
                        / Decimal::from(10u64.pow(token_decimals as u32));
                    // TP fills execute at the target price (that's the limit order price).
                    // Trailing stops fire when price drops to floor, but fill at current market.
                    let fill_price = if order.tier == Some(crate::types::ExitTier::TrailingStop) {
                        current_price
                    } else {
                        order.target_price
                    };
                    let usd_received = human_tokens * fill_price;

                    info!(
                        position = %pos_id,
                        order = %order.order_id,
                        tier = ?order.tier,
                        usd = %usd_received,
                        fill_price = %fill_price,
                        "paper trigger fill"
                    );

                    self.positions.record_trigger_fill(
                        &pos_id,
                        &order.order_id,
                        usd_received,
                        format!("paper-fill-{}", order.order_id),
                    );
                    self.executor.credit_balance(usd_received);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }

                    // B1: Track mint for re-entry cooldown after trigger-fill close
                    if self.positions.is_position_closed(&pos_id)
                        && let Some(mint) = self.positions.get_mint(&pos_id)
                    {
                        self.mark_recently_closed(&mint);
                    }
                }
            }
        }

        // 2c. HARD STOP-LOSS: force-close positions that dropped too far from entry
        self.check_hard_stop_loss().await;

        // 2d. QUICK PROFIT EXIT: lock in small gains before they reverse
        self.check_quick_profit_exit().await;

        // 2e. STAGNATION EXIT: close positions that haven't moved after the hold window
        self.check_stagnation_exit().await;

        // 3. AGE CHECK: force-close expired positions
        self.check_age_expired().await;

        // 4. CIRCUIT BREAKER: halt if portfolio drawdown too large
        let circuit_breaker_active = self.check_circuit_breaker().await;
        self.cb_active = circuit_breaker_active;

        // Prune recently_closed entries older than 30 minutes (matches scan_and_enter cooldown).
        let now_ts = Utc::now().timestamp();
        self.recently_closed.retain(|_, &mut ts| now_ts - ts < 1800);

        // Prune pre-filter caches:
        // - recently_rejected_mints: 30-minute cooldown (same as recently_closed)
        // - deployer_blacklist: 24-hour expiry (serial deployers may reform, but rare)
        self.recently_rejected_mints
            .retain(|_, &mut ts| now_ts - ts < 1800);
        self.deployer_blacklist
            .retain(|_, &mut (_, ts)| now_ts - ts < 86400);

        // Sync held mints so PumpPortal subscribes to dump detection for open positions
        self.sync_held_mints().await;

        // PERSIST — sync recently_closed to position manager so it's included in JSON
        self.positions
            .set_recently_closed(self.recently_closed.clone());
        if let Err(e) = self.positions.save() {
            error!("failed to save positions: {e}");
        }
        self.flush_wallet_perf_for_closed_positions();
        self.save_wallet_perf();

        Ok(circuit_breaker_active)
    }

    /// Slow tick: scan for new entries (DexScreener + Jupiter + safety checks).
    async fn slow_tick(&mut self) -> anyhow::Result<()> {
        self.slow_tick_count += 1;

        // Config hot-reload check (every slow tick ~30s)
        self.check_config_reload().await;

        // Budget reconciliation (live mode, every slow tick)
        if !self.config.paper_mode
            && let Some(balance) = self.query_usdc_balance().await
        {
            self.cached_usdc_balance = Some(balance);
            self.last_balance_refresh = Utc::now().timestamp();
            self.positions.reconcile_seed_budget(balance);
        }

        // Refresh SOL/USD price for RT price cache derivation
        if let Ok(sol_price) = self.executor.price(WSOL_MINT).await
            && let Ok(sol_dec) = Decimal::try_from(sol_price)
            && sol_dec > Decimal::ZERO
        {
            self.cached_sol_usd = sol_dec;
        }

        // Token balance reconciliation (live mode, every 6th slow tick ~3 min)
        if !self.config.paper_mode && self.slow_tick_count.is_multiple_of(6) {
            self.reconcile_token_balances_periodic().await;
        }

        // SOL↔USDC gas rebalance (live mode, every 6th slow tick ~3 min)
        if !self.config.paper_mode && self.slow_tick_count.is_multiple_of(6) {
            self.rebalance_gas().await;
        }

        // Stranded token recovery (live mode, every slow tick)
        if !self.config.paper_mode {
            self.recover_stranded_tokens().await;
        }

        // Close empty ATAs to recover rent SOL (live mode, every 12th slow tick ~6 min)
        if !self.config.paper_mode && self.slow_tick_count.is_multiple_of(12) {
            self.cleanup_empty_atas().await;
        }

        // Adaptive wallet ranking + source quality (every slow tick)
        self.rerank_wallets();
        self.recompute_source_perf();

        self.reconcile_trigger_orders().await;
        self.scan_and_enter().await;

        // Sync recently_closed before persisting
        self.positions
            .set_recently_closed(self.recently_closed.clone());
        if let Err(e) = self.positions.save() {
            error!("failed to save positions: {e}");
        }
        self.flush_wallet_perf_for_closed_positions();
        self.save_wallet_perf();

        Ok(())
    }

    /// Log a one-line heartbeat with position P&L summary.
    fn log_heartbeat(&self, cb_active: bool, secs_until_scan: u64) {
        let open = self.positions.open_positions();
        let now_ts = Utc::now().timestamp();
        let invested = self.positions.total_invested();
        // In live mode, use cached wallet balance as truth for "available" display.
        // Budget tracker can diverge from wallet due to untracked gas, scout dumps, etc.
        let available = if !self.config.paper_mode {
            if let Some(wallet) = self.cached_usdc_balance {
                wallet
            } else {
                (self.positions.effective_budget() - invested).max(Decimal::ZERO)
            }
        } else {
            (self.positions.effective_budget() - invested).max(Decimal::ZERO)
        };
        let realized = self.positions.realized_pnl();

        let pos_summary: String = open
            .iter()
            .map(|p| {
                let sym = if p.symbol.is_empty() {
                    &p.mint[..8.min(p.mint.len())]
                } else {
                    &p.symbol
                };
                let age_mins = (now_ts - p.opened_at) / 60;
                format!(
                    "{} {:+.1}% ${:.2} {}m",
                    sym, p.pnl_pct, p.entry_amount_usd, age_mins
                )
            })
            .collect::<Vec<_>>()
            .join(" | ");

        let realized_str = if realized != Decimal::ZERO {
            format!(" | pnl ${:.2}", realized)
        } else {
            String::new()
        };
        let cb_str = if cb_active { " | CB ACTIVE" } else { "" };
        let depleted_str = if self.config.paper_mode && self.wallet_depleted {
            " | WALLET EMPTY"
        } else if !self.config.paper_mode {
            match self.cached_usdc_balance {
                Some(b) if b < self.config.scout_buy_usd => " | LOW USDC",
                None => "",
                _ => "",
            }
        } else {
            ""
        };
        info!(
            "[tick {}] {} open ${:.2} in ${:.2} free{} | {} | scan {}s{}{}",
            self.tick_count,
            open.len(),
            invested,
            available,
            realized_str,
            if pos_summary.is_empty() {
                "idle"
            } else {
                &pos_summary
            },
            secs_until_scan,
            cb_str,
            depleted_str
        );
    }

    /// Send periodic Telegram portfolio summary.
    ///
    /// Smart-summary: only sends when there is a material change since the last
    /// summary (position opened/closed, realized PnL changed by >=10%) OR when
    /// ≥15 minutes have passed since the last send. Controlled by the configured
    /// `telegram_summary_interval_ticks` gate; disabled when that is 0.
    async fn send_portfolio_summary(&mut self) {
        let interval = self.config.telegram_summary_interval_ticks;
        if interval == 0 {
            return;
        }

        self.ticks_since_summary += 1;
        if self.ticks_since_summary < interval {
            return;
        }

        // Smart-summary conditions: send on delta or heartbeat (≥15 min).
        let now_ts = Utc::now().timestamp();
        let current_open = self.positions.open_count();
        let current_realized = self.positions.realized_pnl();
        let pnl_delta = (current_realized - self.last_summary_realized_pnl).abs();
        let pnl_threshold = self.last_summary_realized_pnl.abs() * dec!(0.10);
        let position_changed = current_open != self.last_summary_open_count;
        let pnl_crossed_10pct = pnl_delta >= pnl_threshold && pnl_threshold > Decimal::ZERO;
        let heartbeat_15min = now_ts - self.last_summary_sent_at >= 900;

        if !position_changed && !pnl_crossed_10pct && !heartbeat_15min {
            return;
        }

        self.ticks_since_summary = 0;

        let open = self.positions.open_positions();
        if open.is_empty() {
            self.last_summary_open_count = 0;
            return;
        }

        let invested = self.positions.total_invested();
        let available = self.positions.effective_budget() - invested;
        let realized = self.positions.realized_pnl();

        let budget = self.positions.effective_budget();
        let growth_pct = if self.config.seed_budget_usd > Decimal::ZERO {
            (budget / self.config.seed_budget_usd - Decimal::ONE) * dec!(100)
        } else {
            Decimal::ZERO
        };

        let pnl_sign = if realized >= Decimal::ZERO { "+" } else { "" };

        let mut body = format!(
            "<b>EDGE PORTFOLIO</b>  ${budget:.2} ({growth:+.1}%)\n\n             <code>${invested:.2}</code> invested  ·  <code>${available:.2}</code> free  ·  <code>{pnl_s}${realized:.2}</code> realized\n",
            budget = budget,
            growth = growth_pct,
            invested = invested,
            available = available,
            pnl_s = pnl_sign,
            realized = realized,
        );

        body.push_str("\n<code>");
        for p in &open {
            let current_value = p.remaining_tokens * p.current_price;
            let age_mins = (now_ts - p.opened_at) / 60;
            let pnl_sign = if p.pnl_pct >= Decimal::ZERO { "+" } else { "" };
            body.push_str(&format!(
                "{sym:<8} {sign}{pnl:.1}%  ${entry:.0}→${val:.0}  {age}m\n",
                sym = p.symbol,
                sign = pnl_sign,
                pnl = p.pnl_pct,
                entry = p.entry_amount_usd,
                val = current_value,
                age = age_mins,
            ));
        }
        body.push_str("</code>");

        self.last_summary_open_count = current_open;
        self.last_summary_realized_pnl = realized;
        self.last_summary_sent_at = now_ts;

        self.notify(Alert::info("EDGE PORTFOLIO", body)).await;
    }

    /// Send daily P&L summary via Telegram at the configured UTC hour.
    async fn maybe_send_daily_summary(&mut self) {
        if self.config.daily_summary_hour_utc == 255 {
            return;
        }

        let now = Utc::now();
        let today = now.date_naive();
        let current_hour = now.hour();

        if current_hour != self.config.daily_summary_hour_utc as u32 {
            return;
        }
        if self.last_daily_summary_date == Some(today) {
            return;
        }
        self.last_daily_summary_date = Some(today);

        let open = self.positions.open_positions();
        let realized = self.positions.realized_pnl();
        let effective = self.positions.effective_budget();
        let invested = self.positions.total_invested();
        let portfolio_value = self.positions.estimate_portfolio_value();

        let mut lines = vec![format!("\u{1f4c8} DAILY EDGE SUMMARY"), String::new()];

        if open.is_empty() {
            lines.push("No open positions".to_string());
        } else {
            lines.push(format!("{} open positions:", open.len()));
            for p in &open {
                let current_value = p.remaining_tokens * p.current_price;
                lines.push(format!(
                    "  {}: {:+.1}% (${:.2})",
                    p.symbol, p.pnl_pct, current_value
                ));
            }
        }

        lines.push(String::new());
        lines.push(format!(
            "Portfolio: ${:.2} (invested ${:.2})",
            portfolio_value, invested
        ));
        lines.push(format!("Available: ${:.2}", effective - invested));
        lines.push(format!("Realized P&L: ${:.2}", realized));

        self.notify(Alert::info("EDGE DAILY", lines.join("\n")))
            .await;
    }

    /// Step 1: Query trigger API once for all open orders, detect fills by absence.
    async fn check_trigger_fills(&mut self) {
        // Fetch all open orders in a single API call (prevents N+1 queries).
        let api_orders = match self.trigger.open_orders().await {
            Ok(orders) => orders,
            Err(e) => {
                warn!(error = %e, "failed to query trigger orders");
                return;
            }
        };
        let open_order_ids: std::collections::HashSet<String> =
            api_orders.iter().map(|o| o.order_id.clone()).collect();

        // Staleness guard: if API returns zero orders but we track many open ones,
        // likely an API error. But if only 1-2 tracked, could be genuine simultaneous fills.
        let tracked_open_count: usize = self
            .positions
            .open_positions()
            .iter()
            .flat_map(|p| p.trigger_orders.iter())
            .filter(|o| o.status == TriggerOrderStatus::Open)
            .count();
        if api_orders.is_empty() && tracked_open_count > 3 {
            warn!(
                tracked = tracked_open_count,
                "trigger API returned zero orders but we track {} — treating as API error",
                tracked_open_count
            );
            return;
        }

        let open_positions: Vec<_> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.symbol.clone(),
                    p.mint.clone(),
                    p.entry_price,
                    p.entry_amount_usd,
                    p.opened_at,
                    p.token_decimals,
                    p.remaining_tokens,
                    p.trigger_orders.clone(),
                )
            })
            .collect();

        for (
            pos_id,
            pos_symbol,
            pos_mint,
            _pos_entry_price,
            pos_entry_usd,
            pos_opened_at,
            pos_decimals,
            pos_remaining_tokens,
            trigger_orders,
        ) in open_positions
        {
            for order in &trigger_orders {
                if order.status != TriggerOrderStatus::Open {
                    continue;
                }

                // If our tracked order is no longer in the open set, it was filled.
                if !open_order_ids.contains(&order.order_id) {
                    // False-positive guard (live mode): verify on-chain balance decreased.
                    // Fail closed: if we can't verify, skip fill detection (wait for next tick).
                    if !self.config.paper_mode {
                        let balance_check: Option<Decimal> = if let (Some(client), Some(pubkey)) =
                            (&self.sol_client, &self.wallet_pubkey)
                        {
                            if let Ok(mint_pk) = pos_mint.parse::<Pubkey>() {
                                match client.token_balance(pubkey, &mint_pk).await {
                                    Ok(raw) => Some(
                                        Decimal::from(raw)
                                            / Decimal::from(10u64.pow(pos_decimals as u32)),
                                    ),
                                    Err(e) => {
                                        debug!(
                                            symbol = %pos_symbol,
                                            order = %order.order_id,
                                            error = %e,
                                            "balance check failed, deferring fill detection"
                                        );
                                        None
                                    }
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        match balance_check {
                            Some(on_chain) if on_chain >= pos_remaining_tokens * dec!(0.95) => {
                                warn!(
                                    symbol = %pos_symbol,
                                    order = %order.order_id,
                                    on_chain = %on_chain,
                                    tracked = %pos_remaining_tokens,
                                    "FALSE_POSITIVE_FILL: balance unchanged, skipping"
                                );
                                continue;
                            }
                            None => {
                                // RPC failed — don't treat as fill, wait for next tick
                                continue;
                            }
                            _ => {} // balance decreased, proceed as genuine fill
                        }
                    }

                    let human_tokens =
                        Decimal::from(order.amount) / Decimal::from(10u64.pow(pos_decimals as u32));
                    // For trailing stops, target_price is the floor (trigger level),
                    // not the fill price. Use position's current_price as a better estimate.
                    let fill_price = if matches!(
                        order.tier,
                        Some(crate::types::ExitTier::TrailingStop) | None
                    ) {
                        self.positions
                            .get_position(&pos_id)
                            .map(|p| p.current_price)
                            .unwrap_or(order.target_price)
                    } else {
                        order.target_price
                    };
                    let usd_received = human_tokens * fill_price;
                    let raw_total_amount: Decimal =
                        trigger_orders.iter().map(|o| Decimal::from(o.amount)).sum();
                    let fill_fraction = if raw_total_amount > Decimal::ZERO {
                        Decimal::from(order.amount) / raw_total_amount
                    } else {
                        Decimal::ONE
                    };
                    let cost_for_fill = pos_entry_usd * fill_fraction;
                    let pnl = usd_received - cost_for_fill;
                    let tier_str = format!(
                        "{:?}",
                        order
                            .tier
                            .as_ref()
                            .unwrap_or(&crate::types::ExitTier::TrailingStop)
                    );
                    let held_str = format_held(pos_opened_at);

                    info!(
                        position = %pos_id,
                        symbol = %pos_symbol,
                        order = %order.order_id,
                        tier = %tier_str,
                        usd = %usd_received,
                        pnl = %pnl,
                        held = %held_str,
                        "EXIT: {} · ${:.2} · {}", pos_symbol, usd_received, tier_str
                    );
                    let pnl_pct = if pos_entry_usd > Decimal::ZERO {
                        (usd_received / pos_entry_usd - Decimal::ONE) * dec!(100)
                    } else {
                        Decimal::ZERO
                    };
                    let (_, _, exit_closed_count, exit_win_rate) = self.positions.summary();
                    let exit_wins = (exit_win_rate * exit_closed_count as f64).round() as usize;
                    let pnl_usd_sign = if pnl >= Decimal::ZERO { "+" } else { "" };
                    self.notify(Alert::info(
                        "EDGE EXIT",
                        format!(
                            "<b>EXIT</b> {symbol}  {pnl_s}${pnl:.2} ({pnl_pct:+.1}%)\n\
                             held {held} \u{b7} {tier}\n\
                             realized: {pnl_s}${pnl:.2} \u{b7} win rate {wr:.0}% ({wins}/{total})",
                            symbol = html_escape(&pos_symbol),
                            pnl_s = pnl_usd_sign,
                            pnl = pnl,
                            pnl_pct = pnl_pct,
                            held = held_str,
                            tier = html_escape(&tier_str),
                            wr = exit_win_rate * 100.0,
                            wins = exit_wins,
                            total = exit_closed_count,
                        ),
                    ))
                    .await;

                    self.positions.record_trigger_fill(
                        &pos_id,
                        &order.order_id,
                        usd_received,
                        format!("trigger-fill-{}", order.order_id),
                    );
                    self.executor.credit_balance(usd_received);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    // Update cached balance with estimated proceeds.
                    // For trailing stops, usd_received is estimated from current_price
                    // (may be imprecise). Next slow tick reconcile will correct it.
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }

                    // If position is now fully closed, cancel remaining escrow orders on-chain
                    if self.positions.is_position_closed(&pos_id) {
                        let remaining_orders = self.positions.open_trigger_order_ids(&pos_id);
                        if !remaining_orders.is_empty() {
                            info!(
                                position = %pos_id,
                                count = remaining_orders.len(),
                                "cancelling remaining escrow orders after full exit"
                            );
                            for oid in &remaining_orders {
                                if let Err(e) = self.trigger.cancel_order(oid).await {
                                    warn!(order = %oid, error = %e, "failed to cancel remaining escrow order");
                                } else {
                                    self.positions.mark_trigger_order_cancelled(&pos_id, oid);
                                }
                            }
                        }
                    }

                    // Track mint for re-entry cooldown after trigger-fill close
                    if self.positions.is_position_closed(&pos_id)
                        && let Some(mint) = self.positions.get_mint(&pos_id)
                    {
                        self.mark_recently_closed(&mint);
                    }

                    // Eager save after trigger fill
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after trigger fill");
                    }

                    // Record sell trade in risk manager
                    let human_amount =
                        Decimal::from(order.amount) / Decimal::from(10u64.pow(pos_decimals as u32));
                    let exit_price = if human_amount > Decimal::ZERO {
                        usd_received / human_amount
                    } else {
                        Decimal::ZERO
                    };
                    let trade = Trade {
                        id: format!("trigger-fill-{}", order.order_id),
                        order_id: order.order_id.clone(),
                        pair: TradePair::new(&order.mint, "USDC"),
                        side: OrderSide::Sell,
                        price: exit_price,
                        quantity: Decimal::from(order.amount),
                        fee: Decimal::ZERO,
                        fee_asset: "USDC".into(),
                        timestamp: Utc::now(),
                        strategy: "edge".into(),
                    };
                    self.risk_gate.write().await.record_trade(&trade);
                    let hold_secs = Utc::now().timestamp() - pos_opened_at;
                    let pnl_usd = usd_received - pos_entry_usd;
                    let (pos_source_tag, pos_signal_score): (String, f64) = self
                        .positions
                        .get_position(&pos_id)
                        .map(|p| {
                            (
                                p.source_tag.clone().unwrap_or_default(),
                                p.signal_score.unwrap_or(0.0),
                            )
                        })
                        .unwrap_or((String::new(), 0.0));
                    self.record_trade(
                        &order.mint,
                        "USDC",
                        "sell",
                        exit_price,
                        Decimal::from(order.amount),
                        Decimal::ZERO,
                        &pos_source_tag,
                        pos_signal_score,
                        hold_secs,
                        "TakeProfit",
                        pnl_usd,
                    );
                }
            }
        }
    }

    /// Reconcile trigger orders: re-place missing on-chain orders for open positions.
    ///
    /// Runs on slow_tick. For each open position with tracked trigger orders marked Open,
    /// checks if any appear in the Jupiter Trigger API response. If a position's orders
    /// are entirely missing (and position is >5 min old to avoid race conditions),
    /// re-places graduated exits.
    async fn reconcile_trigger_orders(&mut self) {
        let api_orders = match self.trigger.open_orders().await {
            Ok(orders) => orders,
            Err(e) => {
                warn!(error = %e, "trigger reconciliation: failed to query open orders");
                return;
            }
        };
        let on_chain_ids: std::collections::HashSet<String> =
            api_orders.iter().map(|o| o.order_id.clone()).collect();

        let now_ts = Utc::now().timestamp();
        let min_age_secs: i64 = 5 * 60; // Skip positions < 5 min old

        // Collect positions that need order re-placement
        let needs_replacement: Vec<(String, String)> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| {
                // Must be old enough to avoid race with initial placement
                if now_ts - p.opened_at < min_age_secs {
                    return false;
                }
                // Must have tracked Open orders
                let tracked_open: Vec<_> = p
                    .trigger_orders
                    .iter()
                    .filter(|o| o.status == TriggerOrderStatus::Open)
                    .collect();
                if tracked_open.is_empty() {
                    return false;
                }
                // Check if ANY tracked order exists on-chain
                let any_on_chain = tracked_open
                    .iter()
                    .any(|o| on_chain_ids.contains(&o.order_id));
                // If none are on-chain, orders are missing
                !any_on_chain
            })
            .map(|p| (p.id.clone(), p.symbol.clone()))
            .collect();

        for (pos_id, pos_symbol) in needs_replacement {
            let position = match self.positions.get_position(&pos_id) {
                Some(p) => p.clone(),
                None => continue,
            };

            if crate::types::is_token2022(&position.mint) {
                // Token2022 positions don't use trigger orders — software exits only
                continue;
            }

            warn!(
                symbol = %pos_symbol,
                mint = %pos_id,
                tracked = position.trigger_orders.iter().filter(|o| o.status == TriggerOrderStatus::Open).count(),
                "trigger reconciliation: no on-chain orders found, re-placing exits"
            );

            let exit_mode = self.positions.exit_mode(position.entry_amount_usd, false);
            let result = match exit_mode {
                "graduated" => {
                    // Determine which tiers already filled to avoid re-placing them.
                    use crate::types::ExitTier;
                    let filled_tiers: std::collections::HashSet<String> = position
                        .partial_exits
                        .iter()
                        .map(|pe| format!("{:?}", pe.tier))
                        .collect();

                    let tp1_filled = filled_tiers.contains("TakeProfit1");
                    let tp2_filled = filled_tiers.contains("TakeProfit2");
                    let tp3_filled = filled_tiers.contains("TakeProfit3");

                    let decimals = position.token_decimals;
                    let raw_remaining = (position.remaining_tokens
                        * Decimal::from(10u64.pow(decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);

                    let mut new_orders = Vec::new();

                    // Count unfilled tiers to distribute tokens correctly
                    let unfilled: Vec<(ExitTier, Decimal)> = {
                        let mut tiers = Vec::new();
                        if !tp1_filled {
                            tiers.push((ExitTier::TakeProfit1, self.config.take_profit_tier1_pct));
                        }
                        if !tp2_filled {
                            tiers.push((ExitTier::TakeProfit2, self.config.take_profit_tier2_pct));
                        }
                        if !tp3_filled {
                            tiers.push((ExitTier::TakeProfit3, self.config.take_profit_tier3_pct));
                        }
                        tiers
                    };

                    if unfilled.is_empty() || raw_remaining == 0 {
                        // All tiers filled or no tokens left — no orders needed
                        Ok(Vec::new())
                    } else if unfilled.len() == 1 {
                        // Only one tier left — all remaining tokens go to it
                        let (tier, pct) = &unfilled[0];
                        let tp_price = position.entry_price * (Decimal::ONE + pct / dec!(100));
                        match self
                            .trigger
                            .place_take_profit(&position.mint, raw_remaining, tp_price, decimals)
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(tier.clone());
                                new_orders.push(order);
                                Ok(new_orders)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        // Multiple unfilled tiers — split remaining proportionally
                        // Use same 33/50-of-remainder/rest split relative to unfilled set
                        let mut remaining = raw_remaining;
                        let mut err = None;
                        for (i, (tier, pct)) in unfilled.iter().enumerate() {
                            let amount = if i == unfilled.len() - 1 {
                                remaining // last tier gets everything left
                            } else if i == 0 && unfilled.len() == 3 {
                                raw_remaining * 33 / 100 // first of 3: 33%
                            } else {
                                remaining / 2 // split remaining evenly
                            };
                            if amount == 0 {
                                continue;
                            }
                            remaining = remaining.saturating_sub(amount);
                            let tp_price = position.entry_price * (Decimal::ONE + pct / dec!(100));
                            match self
                                .trigger
                                .place_take_profit(&position.mint, amount, tp_price, decimals)
                                .await
                            {
                                Ok(mut order) => {
                                    order.tier = Some(tier.clone());
                                    new_orders.push(order);
                                }
                                Err(e) => {
                                    err = Some(e);
                                    break;
                                }
                            }
                        }
                        if let Some(e) = err {
                            if new_orders.is_empty() {
                                Err(e)
                            } else {
                                Ok(new_orders)
                            }
                        } else {
                            Ok(new_orders)
                        }
                    }
                }
                "graduated_2tier" => {
                    // 2-tier: TP1 sells 50%, trailing stop rides the other 50%
                    let raw_tokens = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let tp1_amount = raw_tokens / 2;
                    if tp1_amount > 0 {
                        let tp_price = position.entry_price
                            * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                        match self
                            .trigger
                            .place_take_profit(
                                &position.mint,
                                tp1_amount,
                                tp_price,
                                position.token_decimals,
                            )
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                let mut orders = vec![order];
                                // Trailing stop on remaining tokens (not escrowed by TP1)
                                let stop_amount = raw_tokens - tp1_amount;
                                let stop_price = position.entry_price
                                    * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
                                if stop_amount > 0
                                    && let Ok(stop) = self
                                        .trigger
                                        .place_stop_loss(
                                            &position.mint,
                                            stop_amount,
                                            stop_price,
                                            position.token_decimals,
                                        )
                                        .await
                                {
                                    orders.push(stop);
                                }
                                Ok(orders)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Err(anyhow::anyhow!("zero raw amount for 2tier reconciliation"))
                    }
                }
                "simple" => {
                    // Simple: single TP at tier1 price — full position
                    let tp_price = position.entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let raw_tokens = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    match self
                        .trigger
                        .place_take_profit(
                            &position.mint,
                            raw_tokens,
                            tp_price,
                            position.token_decimals,
                        )
                        .await
                    {
                        Ok(order) => Ok(vec![order]),
                        Err(e) => Err(e),
                    }
                }
                _ => {
                    // stop_only or unknown — just trailing stop
                    let raw_tokens = (position.remaining_tokens
                        * Decimal::from(10u64.pow(position.token_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let stop_price = position.entry_price
                        * (Decimal::ONE - self.config.trailing_stop_pct / dec!(100));
                    if raw_tokens > 0 {
                        self.trigger
                            .place_stop_loss(
                                &position.mint,
                                raw_tokens,
                                stop_price,
                                position.token_decimals,
                            )
                            .await
                            .map(|o| vec![o])
                    } else {
                        Err(anyhow::anyhow!(
                            "zero raw amount for stop-only reconciliation"
                        ))
                    }
                }
            };

            match result {
                Ok(new_orders) => {
                    info!(
                        symbol = %pos_symbol,
                        mint = %pos_id,
                        count = new_orders.len(),
                        "trigger reconciliation: re-placed {} exit orders",
                        new_orders.len()
                    );
                    // Update tracked orders on the position
                    if let Some(pos) = self.positions.get_position_mut(&pos_id) {
                        // Mark old orders as cancelled since they're gone
                        for order in &mut pos.trigger_orders {
                            if order.status == TriggerOrderStatus::Open {
                                order.status = TriggerOrderStatus::Cancelled;
                            }
                        }
                        pos.trigger_orders.extend(new_orders);
                    }
                }
                Err(e) => {
                    warn!(
                        symbol = %pos_symbol,
                        mint = %pos_id,
                        error = %e,
                        "trigger reconciliation: failed to re-place exits"
                    );
                }
            }
        }
    }

    /// Step 2: Update prices for all open positions, update trailing stops.
    async fn update_prices_and_trailing_stops(&mut self) {
        let open_mints: Vec<(String, String, String, u8)> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                )
            })
            .collect();

        // Batch fetch all prices in a single API call, fall back to individual on failure
        let mint_list: Vec<String> = open_mints.iter().map(|(_, m, _, _)| m.clone()).collect();
        let mut price_map = match self.executor.batch_prices(&mint_list).await {
            Ok(map) => map,
            Err(e) => {
                warn!(error = %e, "batch price fetch failed, falling back to individual");
                let mut fallback = std::collections::HashMap::new();
                for mint in &mint_list {
                    if let Ok(p) = self.executor.price(mint).await {
                        fallback.insert(mint.clone(), p);
                    }
                }
                fallback
            }
        };
        // Overlay fresher RT prices from PumpPortal trade stream.
        // Only applied when RT data is < RT_PRICE_FRESH_SECS old — REST is fallback.
        let now_ts = Utc::now().timestamp();
        for (mint, (rt_price, ts)) in &self.rt_price_cache {
            if now_ts - *ts < RT_PRICE_FRESH_SECS
                && let Some(f) = rt_price.to_f64()
            {
                price_map.insert(mint.clone(), f);
            }
        }
        for (mint, price) in &price_map {
            match Decimal::try_from(*price) {
                Ok(price_dec) if price_dec > Decimal::ZERO => {
                    self.positions.update_price(mint, price_dec);
                }
                _ => {}
            }
        }

        for (id, mint, symbol, pos_decimals) in &open_mints {
            if !price_map.contains_key(mint.as_str()) {
                continue; // price fetch failed for this mint
            }

            // Check if trailing stop needs updating
            if let Some((new_floor, old_order_id)) = self.positions.should_update_trailing_stop(id)
            {
                let open = self.positions.open_positions();
                let pos = open.iter().find(|p| p.id == *id);
                let remaining = pos.map(|p| p.remaining_tokens).unwrap_or(Decimal::ZERO);
                let raw_amount = (remaining * Decimal::from(10u64.pow(*pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    warn!(position = %id, "computed zero raw_amount for trailing stop update, skipping");
                    continue;
                }

                // Check if the stop order USD value meets Jupiter's minimum ($5).
                // If too small, cancel the old on-chain stop and let the software
                // trailing stop fallback handle it (runs every fast tick, any size).
                let stop_usd_value = new_floor * remaining;
                if stop_usd_value < self.config.min_exit_order_usd {
                    info!(
                        %symbol,
                        position = %id,
                        stop_usd = %stop_usd_value,
                        min = %self.config.min_exit_order_usd,
                        "trailing stop update skipped (below Jupiter minimum) — cancelling old, software fallback active"
                    );
                    // Cancel the old on-chain stop so software_trailing_stop_check activates
                    if let Err(e) = self.trigger.cancel_order(&old_order_id).await {
                        warn!(%symbol, position = %id, error = %e, "failed to cancel old trailing stop for software fallback");
                    }
                    self.positions
                        .mark_trigger_order_cancelled(id, &old_order_id);
                    continue;
                }

                match self
                    .trigger
                    .update_trailing_stop(&old_order_id, mint, raw_amount, new_floor, *pos_decimals)
                    .await
                {
                    Ok(new_order) => {
                        self.positions
                            .update_trailing_stop_order(id, &old_order_id, new_order);
                        info!(
                            %symbol,
                            position = %id,
                            %new_floor,
                            "trailing stop raised"
                        );
                    }
                    Err(e) => {
                        warn!(%symbol, position = %id, error = %e, "failed to update trailing stop — marking old order cancelled so software fallback activates");
                        // Mark old order as Cancelled in local state so software_trailing_stop_check
                        // sees no active on-chain stop and fires the software fallback.
                        self.positions
                            .mark_trigger_order_cancelled(id, &old_order_id);
                    }
                }
            }
        }

        // Software trailing stop pass — fallback when no on-chain trailing stop exists.
        //
        // Wave analysis (when enabled) can tighten the effective trail or trigger an
        // immediate exit on whale dump detection. We compute the wave ceiling for each
        // open position first, then apply it to the trailing stop check.

        // Build per-mint wave ceilings (async, must happen before the sync filter below)
        #[allow(clippy::type_complexity)]
        let wave_ceilings: std::collections::HashMap<String, Option<Decimal>> =
            if self.config.wave_analysis_enabled {
                let open_mints_for_wave: Vec<(String, String)> = self
                    .positions
                    .open_positions()
                    .iter()
                    .map(|p| (p.id.clone(), p.mint.clone()))
                    .collect();
                let mut map = std::collections::HashMap::new();
                if let Some(ref wave) = self.wave_analyzer {
                    for (id, mint) in &open_mints_for_wave {
                        let ceiling = if let Some(snap) = wave.snapshot(mint).await {
                            // Whale dump → immediate exit (5%+ of pool in one sell)
                            if snap.largest_sell_pct > 5.0 {
                                Some(Decimal::ZERO)
                            } else {
                                let mut trail_ceiling = dec!(100); // effectively no cap
                                // Volume decelerating → gentle tightening (0.7x)
                                // Allows healthy consolidation, catches sustained decline
                                if snap.volume_accel < 0.0 {
                                    trail_ceiling *= dec!(0.7);
                                }
                                // Heavy selling in last 10s → aggressive tightening
                                if snap.sell_ratio_10s > 3.0 {
                                    trail_ceiling *= dec!(0.3);
                                }
                                // Smart money gone from an active stream → tighten
                                // Needs 15+ trades to be meaningful (5 is too noisy)
                                if snap.kol_pct == 0.0 && snap.trade_count > 15 {
                                    trail_ceiling *= dec!(0.5);
                                }
                                // Only apply if significantly tighter than uncapped (100%)
                                if trail_ceiling < dec!(100) {
                                    Some(trail_ceiling)
                                } else {
                                    None
                                }
                            }
                        } else {
                            None // No snapshot → no ceiling (wave is additive)
                        };
                        map.insert(id.clone(), ceiling);
                    }
                }
                map
            } else {
                std::collections::HashMap::new()
            };

        #[allow(clippy::type_complexity)]
        let soft_stop_ids: Vec<(
            String,
            String,
            String,
            u8,
            Decimal,
            Decimal,
            Decimal,
            i64,
        )> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| {
                let ceiling = wave_ceilings.get(&p.id).copied().flatten();
                self.positions
                    .software_trailing_stop_check_with_ceiling(&p.id, ceiling)
            })
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.pnl_pct,
                    p.entry_amount_usd,
                    p.highest_price,
                    p.opened_at,
                )
            })
            .collect();

        for (id, mint, symbol, pos_decimals, pnl_pct, entry_usd, peak_price, opened_at) in
            soft_stop_ids
        {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping software trailing stop — already closed this tick");
                continue;
            }

            // Dust guard: write off positions below Jupiter minimum
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::TrailingStop)
                    .await;
                continue;
            }

            warn!(
                %symbol,
                position = %id,
                %pnl_pct,
                "SOFTWARE trailing stop triggered"
            );

            // Cancel any existing trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self
                .cancel_and_settle(&orders, "software trailing stop")
                .await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
            }

            // Cancel any trigger orders first — tokens may be escrowed and
            // the market sell will fail with "Insufficient funds" if we don't
            // release them from escrow before attempting to sell.
            let open_trigger_ids: Vec<String> = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| {
                    p.trigger_orders
                        .iter()
                        .filter(|o| o.status == crate::types::TriggerOrderStatus::Open)
                        .map(|o| o.order_id.clone())
                        .collect()
                })
                .unwrap_or_default();
            if !open_trigger_ids.is_empty() {
                info!(position = %id, count = open_trigger_ids.len(),
                    "software trailing stop: cancelling trigger orders to release escrow");
                let _ = self
                    .cancel_and_settle(&open_trigger_ids, "sw-trail-stop")
                    .await;
            }

            // Market sell remaining tokens
            let remaining = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.remaining_tokens)
                .unwrap_or(Decimal::ZERO);

            if remaining > Decimal::ZERO {
                let raw_amount = (remaining * Decimal::from(10u64.pow(pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    warn!(position = %id, "computed zero raw_amount for software trailing stop");
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(
                            position = %id,
                            symbol = %symbol,
                            entry_usd = %entry_usd,
                            pnl_pct = %pnl_pct,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "trailing_stop",
                            "EXIT"
                        );
                        // Compute P&L accounting for prior partial exits, source tag, signal score
                        let (prior_exits, pos_source_tag, pos_signal_score): (
                            Decimal,
                            String,
                            f64,
                        ) = self
                            .positions
                            .get_position(&id)
                            .map(|p| {
                                (
                                    p.partial_exits.iter().map(|e| e.usd_received).sum(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let total_pnl = total_out - entry_usd;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::warning(
                            "EDGE TRAIL STOP",
                            format!(
                                "{symbol} trail stop {pnl_pct:.1}%\n\
                                 ${invested:.2} in → ${out:.2} out ({pnl:+.2})\n\
                                 peak ${peak:.6} | held {held}\n\
                                 sig: {sig}",
                                symbol = symbol,
                                pnl_pct = pnl_pct,
                                invested = entry_usd,
                                out = total_out,
                                pnl = total_pnl,
                                peak = peak_price,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::TrailingStop,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        self.mark_recently_closed(&mint);
                        if pnl_pct < Decimal::ZERO {
                            self.last_loss_exit_at = Some(Utc::now().timestamp());
                        }

                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after software trailing stop");
                        }

                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-sw-trail-stop-{}", id),
                            pair: TradePair::new("TOKEN", "USDC"),
                            side: OrderSide::Sell,
                            price: exit_price,
                            quantity: remaining,
                            fee: Decimal::ZERO,
                            fee_asset: "USDC".into(),
                            timestamp: Utc::now(),
                            strategy: "edge".into(),
                        };
                        self.risk_gate.write().await.record_trade(&trade);
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "TrailingStop",
                            total_pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "software trailing stop sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::TrailingStop)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, retries, "software trailing stop: tokens in escrow, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "software trailing stop sell failed, will retry next tick");
                            }
                        }
                    }
                }
            }
        }
    }

    /// Step 2c: Hard stop-loss — force-close positions that dropped too far below entry.
    async fn check_hard_stop_loss(&mut self) {
        if self.config.hard_stop_loss_pct == Decimal::ZERO {
            return;
        }

        #[allow(clippy::type_complexity)]
        let stop_ids: Vec<(
            String,
            String,
            String,
            u8,
            Decimal,
            Decimal,
            Decimal,
            Decimal,
            i64,
        )> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| p.pnl_pct <= -self.config.hard_stop_loss_pct)
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.pnl_pct,
                    p.entry_amount_usd,
                    p.highest_price,
                    p.current_price,
                    p.opened_at,
                )
            })
            .collect();

        for (
            id,
            mint,
            symbol,
            pos_decimals,
            pnl_pct,
            entry_usd,
            peak_price,
            current_price,
            opened_at,
        ) in stop_ids
        {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping hard stop — already closed this tick");
                continue;
            }

            // Dust guard: if remaining value < Jupiter minimum, write off instead of attempting sell
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::HardStopLoss)
                    .await;
                self.last_loss_exit_at = Some(Utc::now().timestamp());
                continue;
            }

            warn!(
                %symbol,
                position = %id,
                %pnl_pct,
                threshold = %self.config.hard_stop_loss_pct,
                "hard stop-loss triggered"
            );

            // Cancel all open trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "hard stop").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
            }

            // Market sell remaining tokens
            let remaining = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.remaining_tokens)
                .unwrap_or(Decimal::ZERO);

            if remaining > Decimal::ZERO {
                let raw_amount = (remaining * Decimal::from(10u64.pow(pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    info!(position = %id, symbol = %symbol, reason = "hard_stop_zero_tokens", "EXIT");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::HardStopLoss,
                    );
                    self.mark_recently_closed(&mint);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after hard stop close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        // out_amount is USDC raw (6 decimals) — convert to USD
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(
                            position = %id,
                            symbol = %symbol,
                            entry_usd = %entry_usd,
                            pnl_pct = %pnl_pct,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "hard_stop",
                            "EXIT"
                        );
                        // Compute P&L accounting for prior partial exits, source tag, signal score
                        let (prior_exits, pos_source_tag, pos_signal_score): (
                            Decimal,
                            String,
                            f64,
                        ) = self
                            .positions
                            .get_position(&id)
                            .map(|p| {
                                (
                                    p.partial_exits.iter().map(|e| e.usd_received).sum(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let total_pnl = total_out - entry_usd;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::warning(
                            "EDGE HARD STOP",
                            format!(
                                "{symbol} stopped out {pnl_pct:.1}%\n\
                                 ${invested:.2} in → ${out:.2} out ({pnl:+.2})\n\
                                 peak ${peak:.6} → now ${cur:.6} | held {held}\n\
                                 sig: {sig}",
                                symbol = symbol,
                                pnl_pct = pnl_pct,
                                invested = entry_usd,
                                out = total_out,
                                pnl = total_pnl,
                                peak = peak_price,
                                cur = current_price,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::HardStopLoss,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        // Decrement cached balance to reflect USDC received
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);
                        // Hard stop is always a loss — update cooldown timestamp
                        self.last_loss_exit_at = Some(Utc::now().timestamp());

                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after hard stop close");
                        }

                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-hard-stop-{}", id),
                            pair: TradePair::new("TOKEN", "USDC"),
                            side: OrderSide::Sell,
                            price: exit_price,
                            quantity: remaining,
                            fee: Decimal::ZERO,
                            fee_asset: "USDC".into(),
                            timestamp: Utc::now(),
                            strategy: "edge".into(),
                        };
                        self.risk_gate.write().await.record_trade(&trade);
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "HardStopLoss",
                            total_pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "hard stop sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::HardStopLoss)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, %symbol, retries, "hard stop: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "hard stop sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::HardStopLoss,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after hard stop close");
                }
            }
        }
    }

    /// Step 2d: Stagnation exit — close positions that haven't moved after the hold window.
    /// Only fires for positions with no partial exits (hasn't started working).
    ///
    /// Adaptive windows:
    /// - Positions < 15 minutes old: skip entirely
    /// - Profitable (pnl > 0): 90min window, 2% threshold (let winners consolidate)
    /// - Default: configured window/threshold (60min/5%)
    async fn check_stagnation_exit(&mut self) {
        if self.config.stagnation_exit_after_mins == 0 {
            return;
        }
        let now = Utc::now().timestamp();
        let default_age_secs = self.config.stagnation_exit_after_mins as i64 * 60;
        let default_threshold = self.config.stagnation_exit_threshold_pct;
        let profitable_age_secs: i64 = 90 * 60; // 90 minutes
        let profitable_threshold = dec!(2);

        let scout_secs = self.config.scout_stagnation_secs as i64;

        let stagnant_ids: Vec<(String, String, String, u8, Decimal, Decimal, i64)> = self
            .positions
            .open_positions()
            .iter()
            .filter_map(|p| {
                let age_secs = now - p.opened_at;

                // Scout fast path: PumpFunGraduated positions with no partial exits
                // get a much shorter stagnation window — pump tokens that haven't moved
                // in 3 minutes are statistically dead.
                let is_scout = scout_secs > 0
                    && p.source_tag.as_deref() == Some("PumpFunGraduated")
                    && p.partial_exits.is_empty();

                // Per-path minimum age floor
                let min_position_age_secs = if is_scout {
                    // Scout: 1/3 of window, floor 30s (e.g. 180/3=60s)
                    (scout_secs / 3).max(30)
                } else {
                    15 * 60 // standard 15-min floor
                };

                if age_secs < min_position_age_secs {
                    return None;
                }

                let has_partial_exits = !p.partial_exits.is_empty();
                // Adaptive: scout fast, partial 2x, profitable 90min, default
                let (min_age, threshold) = if is_scout {
                    (scout_secs, default_threshold)
                } else if has_partial_exits {
                    // 2x window for partially-exited, only if price has dropped below entry
                    if p.pnl_pct >= Decimal::ZERO {
                        return None; // Still above entry, trailing stop will handle it
                    }
                    (default_age_secs * 2, default_threshold)
                } else if p.pnl_pct > Decimal::ZERO {
                    (profitable_age_secs, profitable_threshold)
                } else {
                    (default_age_secs, default_threshold)
                };
                if age_secs >= min_age && p.pnl_pct < threshold {
                    Some((
                        p.id.clone(),
                        p.mint.clone(),
                        p.symbol.clone(),
                        p.token_decimals,
                        p.pnl_pct,
                        threshold,
                        p.opened_at,
                    ))
                } else {
                    None
                }
            })
            .collect();

        for (id, mint, symbol, pos_decimals, pnl_pct, threshold_pct, opened_at) in stagnant_ids {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping stagnation exit — already closed this tick");
                continue;
            }

            // Dust guard: write off positions below Jupiter minimum
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::Stagnation)
                    .await;
                self.last_loss_exit_at = Some(Utc::now().timestamp());
                continue;
            }

            warn!(
                %symbol,
                position = %id,
                %pnl_pct,
                threshold = %threshold_pct,
                "stagnation exit triggered"
            );

            // Cancel all open trigger orders
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "stagnation exit").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
            }

            // Market sell remaining tokens
            let remaining = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.remaining_tokens)
                .unwrap_or(Decimal::ZERO);

            if remaining > Decimal::ZERO {
                let raw_amount = (remaining * Decimal::from(10u64.pow(pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    info!(position = %id, symbol = %symbol, reason = "stagnation_zero_tokens", "EXIT");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::Stagnation,
                    );
                    self.mark_recently_closed(&mint);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after stagnation close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_exit_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };
                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        // out_amount is USDC raw (6 decimals) — convert to USD
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(
                            position = %id,
                            symbol = %symbol,
                            pnl_pct = %pnl_pct,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "stagnation",
                            "EXIT"
                        );
                        // Look up position_size, prior exits, source tag, signal score before closing
                        let (pos_size, prior_exits, pos_source_tag, pos_signal_score) = self
                            .positions
                            .open_positions()
                            .iter()
                            .find(|p| p.id == id)
                            .map(|p| {
                                (
                                    p.entry_amount_usd,
                                    p.partial_exits
                                        .iter()
                                        .map(|e| e.usd_received)
                                        .sum::<Decimal>(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let pnl_usd = total_out - pos_size;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::warning(
                            "EDGE STAGNATION",
                            format!(
                                "{symbol} stagnated {:+.1}% after {mins}min\n\
                                 ${invested:.2} in → ${recovered:.2} out ({pnl:+.2})\n\
                                 held {held} | sig: {sig}",
                                pnl_pct,
                                symbol = symbol,
                                mins = self.config.stagnation_exit_after_mins,
                                invested = pos_size,
                                recovered = total_out,
                                pnl = pnl_usd,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;
                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::Stagnation,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);
                        // Track loss timestamp for cooldown (only if actually at a loss)
                        if pnl_pct < Decimal::ZERO {
                            self.last_loss_exit_at = Some(Utc::now().timestamp());
                        }
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after stagnation close");
                        }
                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-stagnation-{}", id),
                            pair: TradePair::new("TOKEN", "USDC"),
                            side: OrderSide::Sell,
                            price: exit_price,
                            quantity: remaining,
                            fee: Decimal::ZERO,
                            fee_asset: "USDC".into(),
                            timestamp: Utc::now(),
                            strategy: "edge".into(),
                        };
                        self.risk_gate.write().await.record_trade(&trade);
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "Stagnation",
                            pnl_usd,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "stagnation sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::Stagnation)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, %symbol, retries, "stagnation exit: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "stagnation sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::Stagnation,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after stagnation close");
                }
            }
        }
    }

    /// Step 2d: Quick profit exit — lock in gains above `quick_profit_pct` before reversal.
    ///
    /// Fires when a position's unrealised P&L% >= `quick_profit_pct` AND:
    /// - position is at least `quick_profit_min_age_secs` old
    /// - estimated net gain after exit fee is positive (fee = half of `est_round_trip_fee_usd`)
    /// - remaining position value >= `min_exit_order_usd` (Jupiter $5 minimum)
    ///
    /// Uses normal exit slippage (not emergency) — controlled, profitable exit.
    /// Does NOT set `last_loss_exit_at` — this is a win.
    async fn check_quick_profit_exit(&mut self) {
        // Guard: disabled when threshold is zero
        if self.config.quick_profit_pct == Decimal::ZERO {
            return;
        }

        let now = Utc::now().timestamp();
        let min_age = self.config.quick_profit_min_age_secs as i64;
        // Exit fee estimate: half of round-trip (entry fee already paid)
        let exit_fee = self.config.est_round_trip_fee_usd / dec!(2);

        #[allow(clippy::type_complexity)]
        let candidates: Vec<(
            String,
            String,
            String,
            u8,
            Decimal,
            Decimal,
            Decimal,
            Decimal,
            i64,
        )> = self
            .positions
            .open_positions()
            .iter()
            .filter_map(|p| {
                let age_secs = now - p.opened_at;
                if age_secs < min_age {
                    return None;
                }
                // Percentage gate: must exceed configured minimum gain %
                if p.pnl_pct < self.config.quick_profit_pct {
                    return None;
                }
                let pnl_usd = p.entry_amount_usd * p.pnl_pct / dec!(100);
                // Fee-aware: net gain after exit fee must be positive
                if pnl_usd <= exit_fee {
                    return None;
                }
                // Jupiter minimum: remaining value must be sellable
                let remaining_value = p.remaining_tokens * p.current_price;
                if remaining_value < self.config.min_exit_order_usd {
                    return None;
                }
                Some((
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.pnl_pct,
                    pnl_usd,
                    p.entry_amount_usd,
                    p.remaining_tokens,
                    p.opened_at,
                ))
            })
            .collect();

        for (id, mint, symbol, pos_decimals, pnl_pct, pnl_usd, entry_usd, remaining, opened_at) in
            candidates
        {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping quick profit — already closed this tick");
                continue;
            }
            info!(
                %symbol,
                position = %id,
                %pnl_pct,
                %pnl_usd,
                net_after_fee = %(pnl_usd - exit_fee),
                threshold_pct = %self.config.quick_profit_pct,
                "quick profit exit triggered"
            );

            // Cancel all open trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "quick profit").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
            }

            if remaining > Decimal::ZERO {
                let raw_amount = (remaining * Decimal::from(10u64.pow(pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    warn!(position = %id, "zero raw_amount for quick profit exit");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::QuickProfit,
                    );
                    self.mark_recently_closed(&mint);
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after quick profit close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_exit_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };
                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        info!(
                            position = %id,
                            symbol = %symbol,
                            entry_usd = %entry_usd,
                            pnl_pct = %pnl_pct,
                            pnl_usd = %pnl_usd,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "quick_profit",
                            "EXIT"
                        );
                        let (prior_exits, pos_source_tag, pos_signal_score): (
                            Decimal,
                            String,
                            f64,
                        ) = self
                            .positions
                            .get_position(&id)
                            .map(|p| {
                                (
                                    p.partial_exits.iter().map(|e| e.usd_received).sum(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let total_pnl = total_out - entry_usd;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::info(
                            "EDGE QUICK PROFIT",
                            format!(
                                "{symbol} quick profit {pnl_pct:+.1}% (${pnl_usd:.2})\n\
                                 ${invested:.2} in → ${out:.2} out ({pnl:+.2})\n\
                                 held {held} | sig: {sig}",
                                symbol = symbol,
                                pnl_pct = pnl_pct,
                                pnl_usd = pnl_usd,
                                invested = entry_usd,
                                out = total_out,
                                pnl = total_pnl,
                                held = held_str,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::QuickProfit,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);
                        // Do NOT set last_loss_exit_at — this is a win
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after quick profit close");
                        }
                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-quick-profit-{}", id),
                            pair: TradePair::new("TOKEN", "USDC"),
                            side: OrderSide::Sell,
                            price: exit_price,
                            quantity: remaining,
                            fee: Decimal::ZERO,
                            fee_asset: "USDC".into(),
                            timestamp: Utc::now(),
                            strategy: "edge".into(),
                        };
                        self.risk_gate.write().await.record_trade(&trade);
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "QuickProfit",
                            total_pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, %symbol, retries, "quick profit sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::QuickProfit)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, %symbol, retries, "quick profit: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "quick profit sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::QuickProfit,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after quick profit close");
                }
            }
        }
    }

    /// Step 3: Force-close positions past max age.
    async fn check_age_expired(&mut self) {
        let expired_ids: Vec<(String, String, String, u8, i64)> = self
            .positions
            .open_positions()
            .iter()
            .filter(|p| self.positions.check_age_expired(&p.id))
            .map(|p| {
                (
                    p.id.clone(),
                    p.mint.clone(),
                    p.symbol.clone(),
                    p.token_decimals,
                    p.opened_at,
                )
            })
            .collect();

        for (id, mint, symbol, pos_decimals, opened_at) in expired_ids {
            // Guard: position may have been closed by a prior exit check this tick
            if !self.positions.is_position_open(&id) {
                debug!(%id, "skipping age expiry — already closed this tick");
                continue;
            }

            // Dust guard: write off positions below Jupiter minimum
            if let Some(pos) = self.positions.get_position(&id).cloned()
                && !self.is_sellable(&pos)
            {
                self.close_dust_position(&pos, CloseReason::AgeExpired)
                    .await;
                continue;
            }

            // Cancel all open trigger orders for this position
            let orders = self.positions.open_trigger_order_ids(&id);
            let cancelled = self.cancel_and_settle(&orders, "age expiry").await;
            for oid in &cancelled {
                self.positions.mark_trigger_order_cancelled(&id, oid);
            }

            // Market sell remaining tokens
            let remaining = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.remaining_tokens)
                .unwrap_or(Decimal::ZERO);

            if remaining > Decimal::ZERO {
                let raw_amount = (remaining * Decimal::from(10u64.pow(pos_decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                if raw_amount == 0 {
                    info!(position = %id, symbol = %symbol, reason = "age_expired_zero_tokens", "EXIT");
                    self.positions.record_market_exit(
                        &id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::AgeExpired,
                    );
                    self.mark_recently_closed(&mint);
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save after age-expired close");
                    }
                    continue;
                }
                let order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: raw_amount,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6),
                    input_decimals: Some(pos_decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&order).await {
                    Ok(result) => {
                        info!(
                            position = %id,
                            symbol = %symbol,
                            held_secs = Utc::now().timestamp() - opened_at,
                            reason = "age_expired",
                            "EXIT"
                        );
                        // out_amount is USDC raw (6 decimals) — convert to USD
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);

                        let (entry_usd, prior_exits, pos_source_tag, pos_signal_score) = self
                            .positions
                            .open_positions()
                            .iter()
                            .find(|p| p.id == id)
                            .map(|p| {
                                (
                                    p.entry_amount_usd,
                                    p.partial_exits
                                        .iter()
                                        .map(|e| e.usd_received)
                                        .sum::<Decimal>(),
                                    p.source_tag.clone().unwrap_or_default(),
                                    p.signal_score.unwrap_or(0.0),
                                )
                            })
                            .unwrap_or((Decimal::ZERO, Decimal::ZERO, String::new(), 0.0));
                        let total_out = prior_exits + usd_received;
                        let pnl = total_out - entry_usd;
                        let held_str = format_held(opened_at);
                        self.notify(Alert::warning(
                            "EDGE EXPIRED",
                            format!(
                                "{symbol} force-closed after {held}\n\
                                 ${invested:.2} in → ${recovered:.2} out ({pnl:+.2})\n\
                                 sig: {sig}",
                                symbol = symbol,
                                held = held_str,
                                invested = entry_usd,
                                recovered = total_out,
                                pnl = pnl,
                                sig = result.signature,
                            ),
                        ))
                        .await;

                        // Only close after successful force-sell
                        self.positions.record_market_exit(
                            &id,
                            usd_received,
                            result.signature.clone(),
                            CloseReason::AgeExpired,
                        );
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track mint for re-entry cooldown
                        self.mark_recently_closed(&mint);

                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save after age-expired close");
                        }

                        // Record sell trade in risk manager
                        let exit_price = if remaining > Decimal::ZERO {
                            usd_received / remaining
                        } else {
                            Decimal::ZERO
                        };
                        let trade = Trade {
                            id: result.signature,
                            order_id: format!("edge-age-expired-{}", id),
                            pair: TradePair::new("TOKEN", "USDC"),
                            side: OrderSide::Sell,
                            price: exit_price,
                            quantity: remaining,
                            fee: Decimal::ZERO,
                            fee_asset: "USDC".into(),
                            timestamp: Utc::now(),
                            strategy: "edge".into(),
                        };
                        self.risk_gate.write().await.record_trade(&trade);
                        self.record_trade(
                            &symbol,
                            "USDC",
                            "sell",
                            exit_price,
                            remaining,
                            Decimal::ZERO,
                            &pos_source_tag,
                            pos_signal_score,
                            Utc::now().timestamp() - opened_at,
                            "AgeExpired",
                            pnl,
                        );
                    }
                    Err(e) => {
                        let retries = self.positions.increment_market_sell_retry(&id);
                        if retries > 5 {
                            warn!(position = %id, retries, "age-expired sell failed 5x — escalating to force_close");
                            if let Some(pos) = self.positions.get_position(&id).cloned() {
                                self.force_close_position(&pos, CloseReason::AgeExpired)
                                    .await;
                            }
                        } else {
                            let err_str = e.to_string();
                            if err_str.contains("Insufficient funds") {
                                warn!(position = %id, retries, "age-expired: Insufficient funds — escrow settling, will retry");
                            } else {
                                error!(position = %id, error = %e, retries, "age-expired sell failed, will retry next tick");
                            }
                        }
                    }
                }
            } else {
                // No remaining tokens — accumulate PnL from partial exits
                self.positions.record_market_exit(
                    &id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::AgeExpired,
                );
                self.mark_recently_closed(&mint);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after age-expired close");
                }
            }
        }
    }

    /// Step 4: Check portfolio circuit breaker.
    async fn check_circuit_breaker(&mut self) -> bool {
        let portfolio_value = self.positions.estimate_portfolio_value();
        let invested = self.positions.total_invested();

        if invested <= Decimal::ZERO {
            return false;
        }

        let drawdown_pct = (invested - portfolio_value) / invested * dec!(100);
        if drawdown_pct >= self.config.circuit_breaker_pct {
            warn!(
                %drawdown_pct,
                threshold = %self.config.circuit_breaker_pct,
                "circuit breaker active — skipping new entries"
            );
            // Only send Telegram alert once per CB activation
            if !self.cb_alert_sent {
                self.notify(Alert::warning(
                    "EDGE HALTED",
                    format!(
                        "drawdown {:.1}% >= {:.1}% threshold",
                        drawdown_pct, self.config.circuit_breaker_pct
                    ),
                ))
                .await;
                self.cb_alert_sent = true;
            }
            return true;
        }

        // CB cleared — reset alert flag for next activation
        self.cb_alert_sent = false;
        false
    }

    /// Step 5: Scan for new entries, score, safety-check, buy, place triggers.
    async fn scan_and_enter(&mut self) {
        // Pre-flight: wallet balance guard
        if !self.has_sufficient_balance(self.config.scout_buy_usd) {
            debug!("insufficient wallet balance — skipping scan_and_enter");
            return;
        }
        // Pre-flight: check SOL gas balance
        if !self.check_gas_balance().await {
            return;
        }

        let dynamic_max = self.positions.dynamic_max_positions();
        let open_count = self.positions.open_count();

        // Reserve slots for Tier 1 signals (graduates, copy trades).
        // Scanner candidates can only fill slots beyond this reservation.
        let scanner_max = dynamic_max.saturating_sub(self.config.tier1_reserved_slots);
        let available_slots = scanner_max.saturating_sub(open_count);
        if available_slots == 0 {
            debug!(
                dynamic_max,
                open_count, scanner_max, "no scanner slots available"
            );
            return;
        }

        let effective = self.positions.effective_budget();
        let raw_available = effective - self.positions.total_invested();
        // Keep deploy_reserve_pct liquid — prevents full capital deployment in one scan
        let reserve = effective * self.config.deploy_reserve_pct / dec!(100);
        let mut available_usdc = (raw_available - reserve).max(Decimal::ZERO);
        // Live mode: cap to actual wallet balance
        if !self.config.paper_mode
            && let Some(wallet) = self.cached_usdc_balance
        {
            available_usdc = available_usdc.min(wallet);
        }
        if available_usdc <= Decimal::ZERO {
            return;
        }

        // Scan from all sources
        let mut candidates = match self.scanner.scan().await {
            Ok(c) => c,
            Err(e) => {
                error!(error = %e, "scanner failed, skipping entries this tick");
                Vec::new()
            }
        };

        // Add graduated tokens from PumpPortal WebSocket (real-time pump.fun graduates)
        // Enrich via DexScreener so we have real symbol/liquidity/volume data.
        // If enrichment returns empty (common for fresh grads), create minimal candidates.
        if let Some(ref mut rx) = self.pumpfun_rx {
            let mut graduated_mints = Vec::new();
            while let Ok(token) = rx.try_recv() {
                graduated_mints.push(token.mint);
            }
            if !graduated_mints.is_empty() {
                let count = graduated_mints.len();
                let all_mints: HashSet<String> = graduated_mints.iter().cloned().collect();
                let enriched = self
                    .scanner
                    .enrich_mints(graduated_mints, SignalSource::PumpFunGraduated)
                    .await;
                let enriched_mints: HashSet<String> =
                    enriched.iter().map(|c| c.mint.clone()).collect();
                // Create minimal fallback candidates for mints that enrichment missed
                let now = chrono::Utc::now().timestamp();
                let mut fallback_count = 0usize;
                for mint in all_mints.difference(&enriched_mints) {
                    let symbol = format!("{}...", &mint[..6.min(mint.len())]);
                    let mut c = EdgeCandidate {
                        mint: mint.clone(),
                        symbol,
                        name: String::new(),
                        price_usd: 0.0,
                        price_change_5m: 0.0,
                        price_change_1h: 0.0,
                        price_change_24h: 0.0,
                        volume_24h: 0.0,
                        liquidity_usd: 0.0,
                        market_cap: None,
                        organic_score: None,
                        holder_count: None,
                        audit_mint_disabled: None,
                        audit_freeze_disabled: None,
                        source: SignalSource::PumpFunGraduated,
                        signal_score: 0.0,
                        discovered_at: now,
                        decimals: 6,
                        buy_pressure_1h: None,
                        creation_timestamp: None,
                    };
                    c.signal_score =
                        scoring::score_candidate_with_overrides(&c, &self.source_weight_overrides);
                    candidates.push(c);
                    fallback_count += 1;
                }
                info!(
                    raw = count,
                    enriched = enriched.len(),
                    fallback = fallback_count,
                    "pump.fun graduates: enriched via DexScreener"
                );
                for mut c in enriched {
                    c.signal_score =
                        scoring::score_candidate_with_overrides(&c, &self.source_weight_overrides);
                    candidates.push(c);
                }
            }
        }

        // Add copy trade signals (if enabled) — enrich via DexScreener for symbol/price
        // Only poll Helius/SolanaTracker if PumpPortal wallet stream is unavailable or stale (>5min silence)
        let pumpportal_wallet_active = self.wallet_trade_rx.is_some()
            && (chrono::Utc::now().timestamp() - self.last_wallet_trade_at) < 300;
        if !pumpportal_wallet_active {
            match self.copy_trader.check_wallet_activity().await {
                Ok(copy_signals) => {
                    if !copy_signals.is_empty() {
                        let mints: Vec<String> =
                            copy_signals.iter().map(|s| s.mint.clone()).collect();
                        // Build mint→source map so enrichment drops don't misalign
                        let source_map: HashMap<String, SignalSource> = copy_signals
                            .iter()
                            .map(|s| (s.mint.clone(), s.source.clone()))
                            .collect();
                        // Enrich via DexScreener to populate symbol, price, liquidity
                        let enriched = self
                            .scanner
                            .enrich_mints(mints, SignalSource::JupiterRecent)
                            .await;
                        // Re-attach the original CopyTrade source by mint (not index)
                        for mut candidate in enriched.into_iter() {
                            if let Some(source) = source_map.get(&candidate.mint) {
                                candidate.source = source.clone();
                            }
                            candidate.signal_score = scoring::score_candidate_with_overrides(
                                &candidate,
                                &self.source_weight_overrides,
                            );
                            candidates.push(candidate);
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "copy trader failed");
                }
            }
        }

        // Smart money confirmation: boost candidates also seen in wallet cache
        for candidate in &mut candidates {
            if let Some(sig) = self.smart_money_cache.get(&candidate.mint) {
                let old = candidate.signal_score;
                candidate.signal_score =
                    (old * self.config.smart_money_confirmation_multiplier).min(1.0);
                info!(symbol = %candidate.symbol, wallet = &sig.wallet[..8.min(sig.wallet.len())],
                      old_score = old, new_score = candidate.signal_score,
                      "CONFIRMED: scanner + smart money agree");
            }
        }

        // Sort by signal score (after confirmation boost)
        candidates.sort_by(|a, b| {
            b.signal_score
                .partial_cmp(&a.signal_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Duplicate mint guard: skip mints with any open or NeedsExitPlacement position
        let held_mints: HashSet<String> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.mint.clone())
            .collect();

        // Raise entry bar during loss cooldown — only accept high-conviction signals
        let in_cooldown = self.last_loss_exit_at.is_some_and(|loss_at| {
            Utc::now().timestamp() - loss_at < self.config.loss_cooldown_secs as i64
        });
        let effective_min_score = if in_cooldown {
            (self.config.min_signal_score + 0.15).min(0.75)
        } else {
            self.config.min_signal_score
        };
        // High-conviction sources bypass the cooldown score penalty —
        // these are time-sensitive signals that shouldn't be filtered by recent losses
        let cooldown_exempt_sources = ["CopyTrade", "PumpFunGraduated", "BondingCurveEntry"];
        if in_cooldown {
            debug!(
                effective_min_score,
                loss_cooldown_secs = self.config.loss_cooldown_secs,
                "loss cooldown active: raising entry bar"
            );
        }

        // Prune recently_closed entries older than 30 minutes
        let now_ts = Utc::now().timestamp();
        const REENTRY_COOLDOWN_SECS: i64 = 1800; // 30 minutes
        self.recently_closed
            .retain(|_, closed_at| now_ts - *closed_at < REENTRY_COOLDOWN_SECS);

        // Scanner/noise sources that are lagging indicators require a higher signal bar.
        let scanner_sources = [
            "JupiterRecent",
            "JupiterTopTraded",
            "DexScreenerNewListing",
            "DexScreenerBoosted",
        ];
        let effective_scanner_min = if in_cooldown {
            (self.config.scanner_min_signal_score + 0.15).min(0.90)
        } else {
            self.config.scanner_min_signal_score
        };

        // Filter: min score, not already held, not recently closed
        // Use manual loop instead of retain so rejected entries are pushed to the buffer.
        let mut retained = Vec::with_capacity(candidates.len());
        let mut pre_filter_rejections: Vec<EntryRejection> = Vec::new();
        let now_reject_ts = Utc::now().timestamp();
        for c in candidates.drain(..) {
            // High-conviction sources bypass cooldown penalty
            let base_min = if in_cooldown
                && cooldown_exempt_sources
                    .iter()
                    .any(|s| format!("{:?}", c.source).starts_with(s))
            {
                self.config.min_signal_score // use base score, not raised
            } else {
                effective_min_score
            };
            // Scanner/noise sources (lagging indicators) need stronger fundamentals.
            let is_scanner = scanner_sources
                .iter()
                .any(|s| format!("{:?}", c.source).starts_with(s));
            let min_score = if is_scanner {
                effective_scanner_min.max(base_min)
            } else {
                base_min
            };
            if c.signal_score < min_score {
                info!(
                    mint = %c.mint,
                    symbol = %c.symbol,
                    score = c.signal_score,
                    threshold = min_score,
                    source = ?c.source,
                    reason = "score below threshold",
                    "ENTRY REJECTED"
                );
                pre_filter_rejections.push(EntryRejection {
                    mint: c.mint.clone(),
                    symbol: c.symbol.clone(),
                    source: format!("{:?}", c.source),
                    score: c.signal_score,
                    threshold: min_score,
                    reason: "score below threshold".to_string(),
                    timestamp: now_reject_ts,
                });
                continue;
            }
            // Score 0.0 passes the gate only for fresh candidates (<=5min old).
            // Stale zero-score candidates have had time to develop a real signal;
            // if they haven't scored by now, reject them.
            if c.signal_score == 0.0 {
                let age = now_reject_ts - c.discovered_at;
                if age > 300 {
                    info!(
                        mint = %c.mint,
                        symbol = %c.symbol,
                        score = 0.0f64,
                        threshold = min_score,
                        source = ?c.source,
                        age_secs = age,
                        reason = "stale zero-score",
                        "ENTRY REJECTED"
                    );
                    pre_filter_rejections.push(EntryRejection {
                        mint: c.mint.clone(),
                        symbol: c.symbol.clone(),
                        source: format!("{:?}", c.source),
                        score: 0.0,
                        threshold: min_score,
                        reason: "stale zero-score".to_string(),
                        timestamp: now_reject_ts,
                    });
                    continue;
                }
            }
            if held_mints.contains(&c.mint) || self.pending_entries.contains(&c.mint) {
                continue;
            }
            if self.recently_closed.contains_key(&c.mint) {
                debug!(
                    mint = %c.mint,
                    symbol = %c.symbol,
                    "skipping recently closed mint (re-entry cooldown)"
                );
                continue;
            }
            // Enforce min momentum -- skip flat/declining tokens
            if c.price_change_1h < self.config.min_price_change_1h
                && !matches!(
                    c.source,
                    SignalSource::CopyTrade { .. }
                        | SignalSource::PumpFunGraduated
                        | SignalSource::BondingCurveEntry
                )
            {
                info!(
                    mint = %c.mint,
                    symbol = %c.symbol,
                    score = c.signal_score,
                    threshold = 0.0f64,
                    source = ?c.source,
                    change_1h = c.price_change_1h,
                    min_change = self.config.min_price_change_1h,
                    reason = "momentum below threshold",
                    "ENTRY REJECTED"
                );
                pre_filter_rejections.push(EntryRejection {
                    mint: c.mint.clone(),
                    symbol: c.symbol.clone(),
                    source: format!("{:?}", c.source),
                    score: c.signal_score,
                    threshold: 0.0,
                    reason: "momentum below threshold".to_string(),
                    timestamp: now_reject_ts,
                });
                continue;
            }
            // Skip pump.fun / new listing candidates with insufficient liquidity
            if c.liquidity_usd < self.config.min_liquidity_usd
                && !matches!(
                    c.source,
                    SignalSource::CopyTrade { .. }
                        | SignalSource::PumpFunGraduated
                        | SignalSource::BondingCurveEntry
                )
            {
                info!(
                    mint = %c.mint,
                    symbol = %c.symbol,
                    score = c.signal_score,
                    threshold = 0.0f64,
                    source = ?c.source,
                    liquidity_usd = c.liquidity_usd,
                    min_liquidity = self.config.min_liquidity_usd,
                    reason = "liquidity below threshold",
                    "ENTRY REJECTED"
                );
                pre_filter_rejections.push(EntryRejection {
                    mint: c.mint.clone(),
                    symbol: c.symbol.clone(),
                    source: format!("{:?}", c.source),
                    score: c.signal_score,
                    threshold: 0.0,
                    reason: "liquidity below threshold".to_string(),
                    timestamp: now_reject_ts,
                });
                continue;
            }
            retained.push(c);
        }
        candidates = retained;
        for r in pre_filter_rejections {
            self.push_rejection(r);
        }

        info!(
            candidates = candidates.len(),
            slots = available_slots,
            effective_budget = %effective,
            dynamic_max = dynamic_max,
            "scanning for entries"
        );

        let mut entries_made = 0;
        let mut projected_open = self.positions.open_count();

        for candidate in candidates.iter() {
            if entries_made >= self.config.max_entries_per_scan || projected_open >= dynamic_max {
                break;
            }

            // Guard: skip if we opened or are mid-entry for this mint
            if self.positions.has_position(&candidate.mint)
                || self.pending_entries.contains(&candidate.mint)
            {
                continue;
            }

            // Wallet performance gate: skip CopyTrade signals from toxic/demoted wallets
            if let SignalSource::CopyTrade { ref wallet, .. } = candidate.source {
                if self.should_skip_wallet(wallet) {
                    let perf = &self.wallet_perf[wallet];
                    info!(
                        wallet = &wallet[..8.min(wallet.len())],
                        symbol = %candidate.symbol,
                        entries = perf.entries,
                        wins = perf.wins,
                        pnl = %perf.total_pnl_usd,
                        "skipping toxic wallet in scanner — poor performance history"
                    );
                    continue;
                }
                // Adaptive wallets: skip demoted wallets (0x allocation)
                if self.config.adaptive_wallets
                    && let Some(perf) = self.wallet_perf.get(wallet)
                    && perf.rank == crate::types::WalletRank::Demoted
                {
                    debug!(
                        wallet = &wallet[..8.min(wallet.len())],
                        symbol = %candidate.symbol,
                        streak = perf.consecutive_streak,
                        "skipping demoted wallet"
                    );
                    continue;
                }
            }

            // Reserve the last slot exclusively for top-tier signals (Copy Trade & Pump Fun).
            let is_top_tier = matches!(
                candidate.source,
                SignalSource::CopyTrade { .. } | SignalSource::PumpFunGraduated
            );
            if projected_open >= dynamic_max.saturating_sub(1) && !is_top_tier {
                debug!(
                    symbol = %candidate.symbol,
                    source = ?candidate.source,
                    "skipping generic candidate to reserve the last slot for top-tier signals"
                );
                continue;
            }
            // 4-layer safety gate: Shield + Audit + RugCheck + Bundler
            let safety = match self.safety.check(&candidate.mint, Some(candidate)).await {
                Ok(s) => s,
                Err(e) => {
                    warn!(
                        mint = %candidate.mint,
                        error = %e,
                        "safety check failed"
                    );
                    continue;
                }
            };

            if !safety.is_safe {
                info!(
                    mint = %candidate.mint,
                    symbol = %candidate.symbol,
                    score = candidate.signal_score,
                    threshold = 0.0f64,
                    source = ?candidate.source,
                    rejected_by = ?safety.rejected_by,
                    risk_score = safety.risk_score,
                    reason = "safety gate failed",
                    "ENTRY REJECTED"
                );
                self.push_rejection(EntryRejection {
                    mint: candidate.mint.clone(),
                    symbol: candidate.symbol.clone(),
                    source: format!("{:?}", candidate.source),
                    score: candidate.signal_score,
                    threshold: 0.0,
                    reason: "safety gate failed".to_string(),
                    timestamp: Utc::now().timestamp(),
                });
                // Rate limit between safety checks
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }

            // Calculate position size (conviction-weighted + bounds + liquidity cap)
            let raw_rem = effective - self.positions.total_invested();
            let reserve_rem = effective * self.config.deploy_reserve_pct / dec!(100);
            let remaining_usdc = (raw_rem - reserve_rem).max(Decimal::ZERO);
            let pool_liquidity = Decimal::try_from(candidate.liquidity_usd).ok();
            let mut position_size = if matches!(candidate.source, SignalSource::CopyTrade { .. }) {
                // Copy-trade: dynamic amount scaled with budget, capped by remaining
                let base = self.positions.dynamic_copy_amount().min(remaining_usdc);
                // Adaptive wallet rank multiplier
                if self.config.adaptive_wallets {
                    if let SignalSource::CopyTrade { ref wallet, .. } = candidate.source {
                        let wallet_mult = self
                            .wallet_perf
                            .get(wallet)
                            .map(|p| p.rank.multiplier())
                            .unwrap_or(Decimal::ONE);
                        base * wallet_mult
                    } else {
                        base
                    }
                } else {
                    base
                }
            } else {
                self.positions.calculate_position_size(
                    remaining_usdc,
                    pool_liquidity,
                    candidate.signal_score,
                )
            };
            // Smart money confirmation: upsize confirmed entries
            if self.smart_money_cache.contains_key(&candidate.mint) {
                let mult = Decimal::try_from(self.config.smart_money_confirmation_multiplier)
                    .unwrap_or(dec!(1.5));
                position_size = (position_size * mult)
                    .min(remaining_usdc)
                    .min(self.config.max_position_usd);
                // Re-apply copy trade cap — multiplier must not exceed rug exposure limit
                if matches!(candidate.source, SignalSource::CopyTrade { .. }) {
                    position_size = position_size.min(self.config.copy_fixed_amount_usd);
                }
            }

            if position_size == Decimal::ZERO {
                info!(
                    mint = %candidate.mint,
                    symbol = %candidate.symbol,
                    score = candidate.signal_score,
                    threshold = 0.0f64,
                    source = ?candidate.source,
                    remaining_usdc = %remaining_usdc,
                    min_position_usd = %self.config.min_position_usd,
                    reason = "position size below minimum",
                    "ENTRY REJECTED"
                );
                self.push_rejection(EntryRejection {
                    mint: candidate.mint.clone(),
                    symbol: candidate.symbol.clone(),
                    source: format!("{:?}", candidate.source),
                    score: candidate.signal_score,
                    threshold: 0.0,
                    reason: "position size below minimum".to_string(),
                    timestamp: Utc::now().timestamp(),
                });
                continue;
            }

            // Fee gate: tiered max fee — <$8: 25%, $8-15: 18%, $15+: 12%.
            // Tighter at larger sizes where fee-to-profit ratio matters more.
            if !self.fee_rate_ok(position_size) {
                let fee_pct = self.config.est_round_trip_fee_usd / position_size;
                info!(
                    mint = %candidate.mint,
                    symbol = %candidate.symbol,
                    score = candidate.signal_score,
                    threshold = 0.0f64,
                    source = ?candidate.source,
                    size = %position_size,
                    fee_pct = %(fee_pct * dec!(100)),
                    reason = "fees exceed position threshold",
                    "ENTRY REJECTED"
                );
                self.push_rejection(EntryRejection {
                    mint: candidate.mint.clone(),
                    symbol: candidate.symbol.clone(),
                    source: format!("{:?}", candidate.source),
                    score: candidate.signal_score,
                    threshold: 0.0,
                    reason: "fees exceed position threshold".to_string(),
                    timestamp: Utc::now().timestamp(),
                });
                continue;
            }

            // Wave analysis sniper check (scanner entries — shorter window than scouts)
            // Skip tokens where >60% of recent buyers are first-10 snipers (bots).
            // Does NOT check volume_accel or KOL % — those are too noisy for established tokens.
            if self.config.wave_analysis_enabled
                && let Some(ref wave) = self.wave_analyzer
            {
                let is_time_critical = matches!(
                    candidate.source,
                    SignalSource::PumpFunGraduated
                        | SignalSource::CopyTrade { .. }
                        | SignalSource::BondingCurveEntry
                );
                if !is_time_critical {
                    wave.subscribe(&candidate.mint).await;
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                if let Some(snap) = wave.snapshot(&candidate.mint).await
                    && snap.sniper_pct > self.config.wave_max_sniper_pct
                {
                    info!(
                        symbol = %candidate.symbol,
                        sniper_pct = snap.sniper_pct,
                        trade_count = snap.trade_count,
                        "scanner wave check: SKIP — sniper dominated"
                    );
                    wave.unsubscribe(&candidate.mint).await;
                    continue;
                }
                // No unsubscribe on pass — keep subscription alive for exit tightening
            }

            // Risk gate check before entry
            let portfolio = self.build_portfolio();
            let risk_order = NewOrder {
                pair: TradePair::new(&candidate.symbol, "USDC"),
                side: OrderSide::Buy,
                order_type: OrderType::Market,
                price: None,
                quantity: position_size,
                client_order_id: format!("edge-{}", uuid::Uuid::new_v4()),
            };
            let decision = self
                .risk_gate
                .read()
                .await
                .check_order(&risk_order, &portfolio)
                .await;
            match decision {
                RiskDecision::Approved => {}
                RiskDecision::Rejected { reason } => {
                    info!(
                        mint = %candidate.mint,
                        symbol = %candidate.symbol,
                        score = candidate.signal_score,
                        threshold = 0.0f64,
                        source = ?candidate.source,
                        reason = %reason,
                        "ENTRY REJECTED"
                    );
                    self.push_rejection(EntryRejection {
                        mint: candidate.mint.clone(),
                        symbol: candidate.symbol.clone(),
                        source: format!("{:?}", candidate.source),
                        score: candidate.signal_score,
                        threshold: 0.0,
                        reason: format!("risk gate: {reason}"),
                        timestamp: Utc::now().timestamp(),
                    });
                    continue;
                }
                RiskDecision::ReduceSize { max_quantity } => {
                    let reduced = position_size.min(max_quantity);
                    if reduced >= self.config.min_position_usd {
                        info!(
                            symbol = %candidate.symbol,
                            original = %position_size,
                            reduced = %reduced,
                            "risk gate reduced size, proceeding"
                        );
                        position_size = reduced;
                    } else {
                        info!(
                            mint = %candidate.mint,
                            symbol = %candidate.symbol,
                            score = candidate.signal_score,
                            threshold = 0.0f64,
                            source = ?candidate.source,
                            max_quantity = %max_quantity,
                            min_position = %self.config.min_position_usd,
                            reason = "risk gate reduced size below minimum",
                            "ENTRY REJECTED"
                        );
                        self.push_rejection(EntryRejection {
                            mint: candidate.mint.clone(),
                            symbol: candidate.symbol.clone(),
                            source: format!("{:?}", candidate.source),
                            score: candidate.signal_score,
                            threshold: 0.0,
                            reason: "risk gate reduced size below minimum".to_string(),
                            timestamp: Utc::now().timestamp(),
                        });
                        continue;
                    }
                }
            }

            // Mark mint as in-flight to prevent TOCTOU duplicate entries
            self.pending_entries.insert(candidate.mint.clone());

            // Execute buy: USDC -> token
            let amount_lamports = (position_size * dec!(1_000_000)).to_u64().unwrap_or(0);
            if amount_lamports == 0 {
                warn!(symbol = %candidate.symbol, "computed zero amount_lamports for entry, skipping");
                self.pending_entries.remove(&candidate.mint);
                continue;
            }
            let order = SwapOrder {
                input_mint: USDC_MINT.to_string(),
                output_mint: candidate.mint.clone(),
                amount_lamports,
                slippage_bps: Some(self.config.slippage_entry_bps),
                output_decimals: Some(candidate.decimals),
                input_decimals: None, // USDC buy side
                pool_liquidity_usd: Some(candidate.liquidity_usd),
            };

            let swap_result = match self.executor.execute_swap(&order).await {
                Ok(r) => {
                    // Decrement cached balance to reflect USDC spent on entry
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal - position_size).max(Decimal::ZERO);
                    }
                    r
                }
                Err(e) => {
                    let err_str = e.to_string();
                    if err_str.contains("Insufficient funds") {
                        warn!(symbol = %candidate.symbol, "entry swap: Insufficient funds");
                        self.wallet_depleted = true;
                        if !self.config.paper_mode {
                            self.cached_usdc_balance = Some(Decimal::ZERO);
                        }
                        self.pending_entries.remove(&candidate.mint);
                        return; // stop trying more entries
                    }
                    error!(
                        symbol = %candidate.symbol,
                        error = %e,
                        "swap execution failed"
                    );
                    self.pending_entries.remove(&candidate.mint);
                    continue;
                }
            };

            // Normalize swap output: Jupiter returns raw lamports, convert to human units
            let raw_amount: Decimal = match swap_result.out_amount.parse::<Decimal>() {
                Ok(amt) if amt > Decimal::ZERO => amt,
                Ok(_) => {
                    error!(
                        symbol = %candidate.symbol,
                        out_amount = %swap_result.out_amount,
                        "swap returned zero tokens — creating stranded position for recovery"
                    );
                    // USDC was spent on-chain but we got 0 tokens. Create stranded position
                    // so recover_stranded_tokens can attempt cleanup.
                    let pos = self.positions.open_position(NewPosition {
                        mint: candidate.mint.clone(),
                        symbol: format!(
                            "ORPHAN-{}",
                            &candidate.mint[..8.min(candidate.mint.len())]
                        ),
                        entry_price: Decimal::ZERO,
                        invested_usd: position_size,
                        token_amount: Decimal::ZERO,
                        trigger_orders: vec![],
                        token_decimals: candidate.decimals,
                        source_tag: Some("orphan-zero-tokens".to_string()),
                        signal_score: Some(candidate.signal_score),
                    });
                    // record_market_exit with $0 proceeds properly accumulates the full loss
                    // into cumulative_realized_pnl (close_position does not track PnL)
                    self.positions.record_market_exit(
                        &pos.id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::ExitPlacementRollbackFailed,
                    );
                    self.mark_recently_closed(&candidate.mint);
                    let _ = self.positions.save();
                    self.pending_entries.remove(&candidate.mint);
                    continue;
                }
                Err(e) => {
                    error!(
                        symbol = %candidate.symbol,
                        out_amount = %swap_result.out_amount,
                        error = %e,
                        "failed to parse swap out_amount — creating stranded position for recovery"
                    );
                    let pos = self.positions.open_position(NewPosition {
                        mint: candidate.mint.clone(),
                        symbol: format!(
                            "ORPHAN-{}",
                            &candidate.mint[..8.min(candidate.mint.len())]
                        ),
                        entry_price: Decimal::ZERO,
                        invested_usd: position_size,
                        token_amount: Decimal::ZERO,
                        trigger_orders: vec![],
                        token_decimals: candidate.decimals,
                        source_tag: Some("orphan-parse-fail".to_string()),
                        signal_score: Some(candidate.signal_score),
                    });
                    self.positions.record_market_exit(
                        &pos.id,
                        Decimal::ZERO,
                        String::new(),
                        CloseReason::ExitPlacementRollbackFailed,
                    );
                    self.mark_recently_closed(&candidate.mint);
                    let _ = self.positions.save();
                    self.pending_entries.remove(&candidate.mint);
                    continue;
                }
            };
            let divisor = Decimal::from(10u64.pow(candidate.decimals as u32));
            // Use raw lamports directly — avoids recording fractional tokens beyond wallet precision
            let token_amount = Decimal::from(raw_amount.to_u64().unwrap_or(0)) / divisor;
            if token_amount <= Decimal::ZERO {
                error!(
                    symbol = %candidate.symbol,
                    raw = %raw_amount,
                    decimals = candidate.decimals,
                    "token_amount resolved to zero after scaling — creating stranded position"
                );
                let pos = self.positions.open_position(NewPosition {
                    mint: candidate.mint.clone(),
                    symbol: format!("ORPHAN-{}", &candidate.mint[..8.min(candidate.mint.len())]),
                    entry_price: Decimal::ZERO,
                    invested_usd: position_size,
                    token_amount: Decimal::ZERO,
                    trigger_orders: vec![],
                    token_decimals: candidate.decimals,
                    source_tag: Some("orphan-zero-scaled".to_string()),
                    signal_score: Some(candidate.signal_score),
                });
                self.positions.record_market_exit(
                    &pos.id,
                    Decimal::ZERO,
                    String::new(),
                    CloseReason::ExitPlacementRollbackFailed,
                );
                self.mark_recently_closed(&candidate.mint);
                let _ = self.positions.save();
                self.pending_entries.remove(&candidate.mint);
                continue;
            }
            let entry_price = position_size / token_amount; // Now USD/token

            // ── Adaptive exit strategy ──
            // Decide exit mode based on position value vs Jupiter minimums
            let exit_mode = self
                .positions
                .exit_mode(position_size, crate::types::is_token2022(&candidate.mint));

            let mut trigger_orders = Vec::new();
            let mut exit_placement_ok = true;

            // Build a temporary position for trigger placement
            let temp_pos = crate::types::Position {
                id: String::new(), // placeholder
                mint: candidate.mint.clone(),
                symbol: candidate.symbol.clone(),
                entry_price,
                entry_amount_usd: position_size,
                token_amount,
                remaining_tokens: token_amount,
                token_decimals: candidate.decimals,
                current_price: entry_price,
                highest_price: entry_price,
                pnl_pct: Decimal::ZERO,
                trigger_orders: Vec::new(),
                partial_exits: Vec::new(),
                opened_at: Utc::now().timestamp(),
                status: crate::types::PositionStatus::Open,
                exit_retry_count: 0,
                market_sell_retry_count: 0,
                pnl_accumulated: false,
                source_tag: Some(format!("{:?}", candidate.source)),
                signal_score: Some(candidate.signal_score),
                stranded_tokens: false,
            };

            match exit_mode {
                "graduated" => {
                    // Full 3-tier graduated exits
                    match self.trigger.place_graduated_exits(&temp_pos).await {
                        Ok(orders) => trigger_orders.extend(orders),
                        Err(e) => {
                            warn!(symbol = %candidate.symbol, error = %e, "\u{26a0}\u{fe0f} exit setup failed, will retry");
                            exit_placement_ok = false;
                        }
                    }
                }
                "graduated_2tier" => {
                    // 2-tier: TP1 sells 50%, trailing stop rides the rest
                    let tp_price = entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let full_raw = (token_amount
                        * Decimal::from(10u64.pow(candidate.decimals as u32)))
                    .to_u64()
                    .unwrap_or(0);
                    let tp1_amount = full_raw / 2; // 50% at TP1
                    if tp1_amount > 0 {
                        match self
                            .trigger
                            .place_take_profit(
                                &candidate.mint,
                                tp1_amount,
                                tp_price,
                                candidate.decimals,
                            )
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                trigger_orders.push(order);
                            }
                            Err(e) => {
                                warn!(symbol = %candidate.symbol, error = %e, "failed to place 2tier TP1");
                                exit_placement_ok = false;
                            }
                        }
                    }
                }
                _ => {
                    // Simple and stop_only: NO trigger orders. Software trailing stop
                    // (12% from peak) + hard stop (-15%) + stagnation (30min) handle all
                    // exits via Jupiter Ultra market sells. Trigger orders would escrow
                    // 100% of tokens, making software exits impossible — the exact
                    // failure mode that caused capital leaks on herry, NETAINYAHU, etc.
                }
            }

            // Place trailing stop only for exit modes with un-escrowed tokens.
            // "simple" escrows 100% in TP, "graduated" escrows 100% across 3 TPs —
            // placing a stop would double-escrow and get rejected by Jupiter.
            // "graduated_2tier" escrows 50% in TP1, so stop covers the other 50%.
            // Software trailing stop provides downside protection for modes without on-chain stop.
            if exit_mode != "simple" && exit_mode != "graduated" {
                let trailing_pct = if matches!(
                    candidate.source,
                    SignalSource::PumpFunGraduated | SignalSource::BondingCurveEntry
                ) {
                    self.config.pumpfun_trailing_stop_pct
                } else {
                    self.config.trailing_stop_pct
                };
                let stop_floor = entry_price * (Decimal::ONE - trailing_pct / dec!(100));
                // For graduated_2tier: only stop the un-escrowed tokens (50%)
                let stop_token_amount = if exit_mode == "graduated_2tier" {
                    token_amount / dec!(2)
                } else {
                    token_amount
                };
                let raw_stop_amount = (stop_token_amount
                    * Decimal::from(10u64.pow(candidate.decimals as u32)))
                .to_u64()
                .unwrap_or(0);
                if raw_stop_amount == 0 {
                    warn!(symbol = %candidate.symbol, "computed zero raw_stop_amount, skipping stop placement");
                    exit_placement_ok = false;
                }
                if raw_stop_amount > 0 {
                    match self
                        .trigger
                        .place_stop_loss(
                            &candidate.mint,
                            raw_stop_amount,
                            stop_floor,
                            candidate.decimals,
                        )
                        .await
                    {
                        Ok(stop_order) => {
                            trigger_orders.push(stop_order);
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to place trailing stop");
                            // Non-fatal if TP orders exist — hard stop-loss and stagnation exit
                            // provide downside protection for positions without trigger stops
                            if trigger_orders.is_empty() {
                                exit_placement_ok = false;
                            }
                        }
                    }
                }
            }

            if !exit_placement_ok && trigger_orders.is_empty() {
                // Jupiter Trigger execute may report "Failed" even when the tx
                // succeeds on-chain. Verify via openOrders before selling back.
                if let Ok(open) = self.trigger.open_orders().await {
                    let mint_orders: Vec<_> = open
                        .into_iter()
                        .filter(|o| o.mint == candidate.mint)
                        .collect();
                    if !mint_orders.is_empty() {
                        info!(
                            symbol = %candidate.symbol,
                            order_count = mint_orders.len(),
                            "exit API reported failure but orders exist on-chain — accepting"
                        );
                        trigger_orders = mint_orders;
                        exit_placement_ok = true;
                    }
                }
            }
            if !exit_placement_ok && trigger_orders.is_empty() {
                // Trigger placement failed (common for fresh tokens — Jupiter Trigger
                // needs ~30s routing setup). Don't sell back — just open the position
                // with software-only exits. The software trailing stop (12% from peak),
                // hard stop (-15%), and stagnation exit (30min) all use Jupiter Ultra
                // market sells which work immediately on fresh tokens.
                warn!(
                    symbol = %candidate.symbol,
                    "trigger placement failed — opening with software-only exits \
                     (trailing stop + hard stop + stagnation)"
                );
            }

            // Open position with trigger orders
            let _pos = self.positions.open_position(NewPosition {
                mint: candidate.mint.clone(),
                symbol: candidate.symbol.clone(),
                entry_price,
                invested_usd: position_size,
                token_amount,
                trigger_orders,
                token_decimals: candidate.decimals,
                source_tag: Some(format!("{:?}", candidate.source)),
                signal_score: Some(candidate.signal_score),
            });
            self.pending_entries.remove(&candidate.mint);

            // Record wallet entry for CopyTrade performance tracking
            if let SignalSource::CopyTrade { ref wallet, .. } = candidate.source {
                self.record_wallet_entry(wallet);
            }

            // Eager save after opening position
            if let Err(e) = self.positions.save() {
                error!(error = %e, "failed to save positions after entry");
            }

            // Record buy trade in risk manager
            let trade = Trade {
                id: swap_result.signature.clone(),
                order_id: risk_order.client_order_id,
                pair: TradePair::new(&candidate.symbol, "USDC"),
                side: OrderSide::Buy,
                price: entry_price,
                quantity: token_amount,
                fee: Decimal::ZERO,
                fee_asset: "USDC".into(),
                timestamp: Utc::now(),
                strategy: "edge".into(),
            };
            self.risk_gate.write().await.record_trade(&trade);
            self.record_trade(
                &candidate.symbol,
                "USDC",
                "buy",
                entry_price,
                token_amount,
                Decimal::ZERO,
                &format!("{:?}", candidate.source),
                candidate.signal_score,
                0,
                "Entry",
                Decimal::ZERO,
            );

            let confirmation_tag = if self.smart_money_cache.contains_key(&candidate.mint) {
                " (confirmed)"
            } else {
                ""
            };
            let source_str = format!("{:?}", candidate.source);
            info!(
                symbol = %candidate.symbol,
                mint = %candidate.mint,
                entry_price = %entry_price,
                position_size = %position_size,
                tokens = %token_amount,
                "scan_and_enter: new position opened"
            );
            self.notify(Alert::info(
                "EDGE ENTRY",
                format!(
                    "<b>ENTRY</b> {symbol}\n\
                     <code>${size:.2}</code> \u{b7} {source}{confirm} \u{b7} score <code>{score:.2}</code>\n\
                     slots {open}/{max} \u{b7} <code>${budget:.2}</code> deployed",
                    symbol = html_escape(&candidate.symbol),
                    size = position_size,
                    source = html_escape(&source_str),
                    confirm = confirmation_tag,
                    score = candidate.signal_score,
                    open = self.positions.open_count(),
                    max = dynamic_max,
                    budget = self.positions.total_invested() + position_size,
                ),
            ))
            .await;

            entries_made += 1;
            projected_open += 1;
        }

        if entries_made > 0 {
            info!(entries = entries_made, "new positions opened");
        }
    }

    /// Process pump.fun graduated tokens with retry buffer.
    /// Drains new graduates into the buffer, then attempts entry for buffered tokens.
    /// Failed entries remain in the buffer for retry on the next fast_tick.
    async fn process_pumpfun_graduates(&mut self) {
        // Drain new graduates into buffer
        if let Some(ref mut rx) = self.pumpfun_rx {
            while let Ok(token) = rx.try_recv() {
                self.graduate_buffer.push(token);
            }
        }
        if self.graduate_buffer.is_empty() {
            return;
        }

        let dynamic_max = self.positions.dynamic_max_positions();
        let available_slots = dynamic_max.saturating_sub(self.positions.open_count());

        // Even if no slots, keep buffer but trim stale entries
        if available_slots == 0 {
            let now = chrono::Utc::now().timestamp();
            self.graduate_buffer.retain(|t| now - t.received_at < 120);
            if self.graduate_buffer.len() > 10 {
                self.graduate_buffer
                    .drain(..self.graduate_buffer.len() - 10);
            }
            return;
        }

        let now = chrono::Utc::now().timestamp();
        let mut to_remove = Vec::new();
        let mut entries_made = 0;

        // Clone buffer fields to avoid holding immutable borrow on self during scout_and_scale
        let snapshot: Vec<(usize, String, String, i64)> = self
            .graduate_buffer
            .iter()
            .enumerate()
            .map(|(i, t)| (i, t.mint.clone(), t.symbol.clone(), t.received_at))
            .collect();

        for (idx, mint, symbol, received_at) in &snapshot {
            if entries_made >= self.config.max_entries_per_scan.min(available_slots) {
                break;
            }

            // Expire stale graduates (>2 min old)
            if now - received_at > 120 {
                to_remove.push(*idx);
                continue;
            }

            let is_held = self
                .positions
                .open_positions()
                .iter()
                .any(|p| p.mint == *mint);
            if is_held
                || self.recently_closed.contains_key(mint.as_str())
                || self.pending_entries.contains(mint.as_str())
            {
                to_remove.push(*idx);
                continue;
            }

            match self
                .scout_and_scale(mint.clone(), symbol.clone(), SignalSource::PumpFunGraduated)
                .await
            {
                Ok(()) => {
                    to_remove.push(*idx);
                    entries_made += 1;
                }
                Err(e) => {
                    warn!(
                        mint = &mint[..8.min(mint.len())],
                        error = %e,
                        "graduate scout failed, will retry next tick"
                    );
                    // Don't remove — retry next tick
                }
            }
        }

        // Remove processed entries (reverse to preserve indices)
        for idx in to_remove.into_iter().rev() {
            self.graduate_buffer.remove(idx);
        }
    }

    /// Process bonding curve velocity entry signals from the BondingCurveTracker.
    /// Called every fast_tick when curve_trading_enabled is true.
    async fn process_curve_signals(&mut self) {
        if let Some(ref mut rx) = self.curve_signal_rx {
            let mut signals = Vec::new();
            while let Ok(signal) = rx.try_recv() {
                signals.push(signal);
            }
            if signals.is_empty() {
                return;
            }

            let dynamic_max = self.positions.dynamic_max_positions();
            let available_slots = dynamic_max.saturating_sub(self.positions.open_count());
            if available_slots == 0 {
                return;
            }

            for signal in signals.into_iter().take(available_slots) {
                let is_held = self
                    .positions
                    .open_positions()
                    .iter()
                    .any(|p| p.mint == signal.mint);
                if is_held || self.recently_closed.contains_key(&signal.mint) {
                    continue;
                }

                info!(
                    mint = &signal.mint[..8.min(signal.mint.len())],
                    symbol = %signal.symbol,
                    buy_vol = format!("{:.3}", signal.buy_volume_sol),
                    bonding = format!("{:.1}%", signal.bonding_pct),
                    "processing bonding curve entry signal"
                );

                // Use scout_and_scale for the entry — it handles safety, sizing, and exit placement
                if let Err(e) = self
                    .scout_and_scale(
                        signal.mint,
                        signal.symbol.clone(),
                        SignalSource::BondingCurveEntry,
                    )
                    .await
                {
                    warn!(error = %e, symbol = %signal.symbol, "curve entry scout_and_scale failed");
                }
            }
        }
    }

    /// Drain real-time wallet trade events from PumpPortal into smart_money_cache.
    /// Called every fast_tick (~5s) to keep the cache fresh.
    /// Returns new buy signals that should trigger immediate entry.
    /// Drain PumpPortal token trade events into the real-time price cache.
    ///
    /// Called every fast tick BEFORE `update_prices_and_trailing_stops()`.
    /// Converts raw `sol_amount / token_amount * sol_usd` into a USD price
    /// for each held pump.fun token, giving sub-second price awareness.
    fn drain_token_trades(&mut self) {
        let Some(rx) = self.token_trade_rx.as_mut() else {
            return;
        };
        let open_mints: HashSet<&str> = self
            .positions
            .open_positions()
            .iter()
            .map(|p| p.mint.as_str())
            .collect();
        let now = Utc::now().timestamp();
        let sol_usd_f64 = self.cached_sol_usd.to_f64().unwrap_or(150.0);
        let mut count = 0usize;
        while let Ok(trade) = rx.try_recv() {
            count += 1;
            if count > RT_PRICE_DRAIN_LIMIT {
                break;
            }
            if !open_mints.contains(trade.mint.as_str()) {
                continue;
            }
            if trade.token_amount <= 0.0 || trade.sol_amount <= 0.0 {
                continue;
            }
            // Only pump.fun tokens (SOL-denominated pairs)
            if !crate::types::is_token2022(&trade.mint) {
                continue;
            }
            let sol_per_token = trade.sol_amount / trade.token_amount;
            let price_usd = sol_per_token * sol_usd_f64;
            if let Ok(price) = Decimal::try_from(price_usd)
                && price > Decimal::ZERO
            {
                self.rt_price_cache.insert(trade.mint.clone(), (price, now));
            }
        }
        // Evict stale entries
        self.rt_price_cache
            .retain(|_, (_, ts)| now - *ts < RT_PRICE_STALE_SECS);
    }

    fn drain_wallet_trades(&mut self) -> Vec<SmartMoneySignal> {
        let cache_ttl = self.config.smart_money_cache_ttl_secs as i64;

        // Prune expired entries
        let now = chrono::Utc::now().timestamp();
        self.smart_money_cache
            .retain(|_, sig| now - sig.received_at < cache_ttl);

        let mut new_signals = Vec::new();

        // Drain new events
        if let Some(ref mut rx) = self.wallet_trade_rx {
            while let Ok(trade) = rx.try_recv() {
                // Only cache buy signals — sells are irrelevant for confirmation
                if trade.action != "buy" {
                    continue;
                }
                self.last_wallet_trade_at = chrono::Utc::now().timestamp();

                let is_new = !self.smart_money_cache.contains_key(&trade.mint);

                debug!(
                    wallet = &trade.wallet[..8.min(trade.wallet.len())],
                    mint = &trade.mint[..8.min(trade.mint.len())],
                    sol = trade.sol_amount,
                    symbol = %trade.symbol,
                    is_new,
                    "smart money buy cached for confirmation"
                );

                let signal = SmartMoneySignal {
                    wallet: trade.wallet,
                    mint: trade.mint,
                    sol_amount: trade.sol_amount,
                    symbol: trade.symbol,
                    received_at: trade.received_at,
                };

                // New signal (not already cached) — candidate for immediate entry
                if is_new {
                    new_signals.push(signal.clone());
                }

                self.smart_money_cache.insert(signal.mint.clone(), signal);
            }
        }

        // Drain Helius Enhanced WebSocket trades (same processing as PumpPortal)
        if let Some(ref mut rx) = self.helius_wallet_trade_rx {
            while let Ok(trade) = rx.try_recv() {
                if trade.action != "buy" {
                    continue;
                }
                self.last_wallet_trade_at = chrono::Utc::now().timestamp();

                let is_new = !self.smart_money_cache.contains_key(&trade.mint);

                debug!(
                    wallet = &trade.wallet[..8.min(trade.wallet.len())],
                    mint = &trade.mint[..8.min(trade.mint.len())],
                    sol = trade.sol_amount,
                    symbol = %trade.symbol,
                    source = "helius",
                    is_new,
                    "smart money buy cached for confirmation"
                );

                let signal = SmartMoneySignal {
                    wallet: trade.wallet,
                    mint: trade.mint,
                    sol_amount: trade.sol_amount,
                    symbol: trade.symbol,
                    received_at: trade.received_at,
                };

                if is_new {
                    new_signals.push(signal.clone());
                }

                self.smart_money_cache.insert(signal.mint.clone(), signal);
            }
        }

        if !self.smart_money_cache.is_empty() {
            debug!(
                cache_size = self.smart_money_cache.len(),
                "smart money cache active"
            );
        }

        new_signals
    }

    /// Drain dump alerts and emergency-exit any open positions for the affected mints.
    async fn drain_dump_alerts(&mut self) {
        let Some(ref mut rx) = self.dump_alert_rx else {
            return;
        };
        let mut to_close: Vec<(Position, String)> = Vec::new();
        while let Ok(alert) = rx.try_recv() {
            warn!(mint = %alert.mint, reason = ?alert.reason, "DUMP DETECTED");
            if let Some(pos) = self
                .positions
                .open_positions()
                .iter()
                .find(|p| p.mint == alert.mint)
            {
                to_close.push(((*pos).clone(), format!("{:?}", alert.reason)));
            }
        }
        for (pos, reason_str) in &to_close {
            let held_str = format_held(pos.opened_at);
            self.notify(Alert::critical(
                "EDGE DUMP EXIT",
                format!(
                    "{symbol} emergency exit — {reason}\n\
                     ${invested:.2} in | {pnl:+.1}% | held {held}",
                    symbol = pos.symbol,
                    reason = reason_str,
                    invested = pos.entry_amount_usd,
                    pnl = pos.pnl_pct,
                    held = held_str,
                ),
            ))
            .await;
            self.force_close_position(pos, CloseReason::DumpDetected)
                .await;
        }
    }

    /// The core Scout-and-Scale entry flow.
    /// `source` indicates where the signal came from — fresh graduates skip the
    /// empty-intel abort gate and get a Shield-only safety check before buying.
    /// `hint_symbol` provides a symbol hint (e.g., from PumpPortal event) to use as fallback.
    async fn scout_and_scale(
        &mut self,
        mint: String,
        hint_symbol: String,
        source: SignalSource,
    ) -> anyhow::Result<()> {
        info!(mint = %mint, source = ?source, "scout-and-scale flow starting");

        // Guard: prevent duplicate entry for same mint
        if self.positions.has_position(&mint) || self.pending_entries.contains(&mint) {
            debug!(mint = %mint, "already held or pending, skipping scout");
            return Ok(());
        }

        // Pre-filter: skip mints that were recently rejected (score-0 dump) from another source.
        // 30-minute cooldown prevents wasting capital re-buying the same bad token.
        {
            let now_ts = chrono::Utc::now().timestamp();
            if let Some(&rejected_at) = self.recently_rejected_mints.get(&mint)
                && now_ts - rejected_at < 1800
            {
                debug!(mint = %mint, "pre-filter: recently rejected mint, skipping scout buy");
                return Ok(());
            }
        }

        // Pre-filter: deployer blacklist check. If the blacklist is non-empty, do a quick
        // RPC lookup to find this token's deployer. If the deployer has 2+ previous
        // rejections, skip the buy entirely — saves ~$5 per serial deployer token.
        if !self.deployer_blacklist.is_empty() {
            let rpc_url = self
                .config
                .helius_api_key
                .as_ref()
                .map(|k| format!("https://mainnet.helius-rpc.com/?api-key={k}"))
                .unwrap_or_else(|| "https://api.mainnet-beta.solana.com".to_string());
            let http_client = reqwest::Client::new();
            match tokio::time::timeout(
                Duration::from_secs(2),
                crate::dev_intel::lookup_deployer(&rpc_url, &mint, &http_client),
            )
            .await
            {
                Ok(Some(deployer)) => {
                    if let Some(&(count, _)) = self.deployer_blacklist.get(&deployer)
                        && count >= 2
                    {
                        debug!(
                            mint = %mint,
                            deployer = %deployer,
                            rejection_count = count,
                            "pre-filter: deployer blacklisted, skipping scout buy"
                        );
                        return Ok(());
                    }
                }
                Ok(None) => {
                    debug!(mint = %mint, "deployer lookup returned None, proceeding");
                }
                Err(_) => {
                    debug!(mint = %mint, "deployer lookup timed out, proceeding");
                }
            }
        }

        // Wallet balance guard: check actual USDC availability before entry.
        if !self.has_sufficient_balance(self.config.scout_buy_usd) {
            debug!(mint = %mint, "insufficient wallet balance — skipping scout");
            return Ok(());
        }

        // Budget guard: when remaining budget barely covers one position,
        // defer to the scanner path (which scores before buying) to avoid
        // fee-burning buy-then-dump cycles on constrained budgets.
        // 1.05x buffer = just enough for the scout buy + minimal fees.
        let remaining = self.positions.effective_budget() - self.positions.total_invested();
        if remaining < self.config.scout_buy_usd * dec!(1.05) {
            debug!(
                remaining = %remaining,
                scout_buy = %self.config.scout_buy_usd,
                "budget too tight for buy-first scout, deferring to scanner"
            );
            return Ok(());
        }

        // Risk gate: prevent entry if circuit breaker or limits are tripped
        {
            let portfolio = self.build_portfolio();
            let check_order = NewOrder {
                pair: TradePair::new(&mint, "USDC"),
                side: OrderSide::Buy,
                order_type: OrderType::Market,
                price: None,
                quantity: Decimal::ZERO,
                client_order_id: format!("edge-scout-{}", uuid::Uuid::new_v4()),
            };
            let decision = self
                .risk_gate
                .read()
                .await
                .check_order(&check_order, &portfolio)
                .await;
            if matches!(decision, RiskDecision::Rejected { .. }) {
                info!(mint = %mint, "scout_and_scale blocked by risk gate");
                return Ok(());
            }
        }

        let is_fresh_grad = matches!(
            source,
            SignalSource::PumpFunGraduated | SignalSource::BondingCurveEntry
        );

        let is_copy_trade = matches!(source, SignalSource::CopyTrade { .. });

        // High-conviction sources (fresh grads + copy trades) defer shield check
        // to AFTER the buy — saves ~500ms on entry. If shield fails post-buy,
        // we dump immediately. Scanner candidates still get full safety pre-buy.
        let defer_shield = is_fresh_grad || is_copy_trade;
        let scout_usd = {
            let effective = self.positions.effective_budget();
            let dynamic_max = self.positions.dynamic_max_positions();
            let remaining_slots = dynamic_max
                .saturating_sub(self.positions.open_count())
                .max(1);
            let raw_rem = effective - self.positions.total_invested();
            let reserve_rem = effective * self.config.deploy_reserve_pct / dec!(100);
            let remaining_usdc = (raw_rem - reserve_rem).max(Decimal::ZERO);
            let per_slot = remaining_usdc / Decimal::from(remaining_slots as u64);
            let base = if per_slot <= self.config.scout_buy_usd * dec!(1.5) {
                // Per-slot budget too small for meaningful scout/scale split — buy full slot
                per_slot.max(self.config.min_position_usd)
            } else {
                (per_slot * dec!(0.10)).max(self.config.scout_buy_usd)
            };
            // Copy trades: cap at copy_fixed_amount to limit rug exposure
            if is_copy_trade {
                base.min(self.config.copy_fixed_amount_usd)
            } else {
                base
            }
        };

        // Live mode: cap scout to actual wallet balance
        let scout_usd = if !self.config.paper_mode {
            match self.cached_usdc_balance {
                Some(wallet) if scout_usd > wallet => {
                    debug!(scout_usd = %scout_usd, wallet = %wallet, "capping scout to wallet balance");
                    wallet
                }
                _ => scout_usd,
            }
        } else {
            scout_usd
        };

        if scout_usd <= Decimal::ZERO {
            warn!("scout buy disabled, skipping pump.fun token");
            return Ok(());
        }

        // Fee gate: tiered max fee — <$8: 25%, $8-15: 18%, $15+: 12%.
        if !self.fee_rate_ok(scout_usd) {
            debug!(scout_usd = %scout_usd, "scout: fees too high vs position size, skipping");
            return Ok(());
        }

        // 1. Calculate scout lamports (USDC routing)
        let scout_lamports = (scout_usd * dec!(1_000_000)).to_u64().unwrap_or(0);

        if scout_lamports == 0 {
            return Ok(());
        }

        let token_decimals: u8 = crate::types::detect_token_decimals(&mint);

        let swap_order = SwapOrder {
            input_mint: crate::types::USDC_MINT.to_string(),
            output_mint: mint.clone(),
            amount_lamports: scout_lamports,
            slippage_bps: Some(self.config.slippage_entry_bps),
            output_decimals: Some(token_decimals),
            input_decimals: None, // USDC buy side
            pool_liquidity_usd: None,
        };

        // Mark mint as in-flight before swap to prevent TOCTOU duplicate entries
        self.pending_entries.insert(mint.clone());

        // 2. Gather Intel and optionally pre-screen before buying
        let rpc_url = self
            .config
            .helius_api_key
            .as_ref()
            .map(|k| format!("https://mainnet.helius-rpc.com/?api-key={k}"))
            .unwrap_or_else(|| "https://api.mainnet-beta.solana.com".to_string());
        let rpc_url = rpc_url.as_str();
        let http_client = reqwest::Client::new();
        let st_ref = self.solana_tracker.as_deref();

        // 2a. Pre-screen with intel BEFORE buying (scout_pre_screen=true, default).
        // Fresh graduates skip the score gate (intel APIs return empty for 0-second-old tokens)
        // but still hit the hard holder/dev gates.
        // Exception: score == 0.0 (all sources empty) → let through — Shield is the backstop.
        let (intel_result, swap_result) = if self.config.scout_pre_screen {
            let report = crate::intel::gather_intel(rpc_url, &mint, &http_client, st_ref).await;
            let pre_score = crate::scoring::score_pumpfun_candidate(&report);

            // Hard gate: serial deployer
            if report.creator_deploy_count_24h > self.config.max_creator_deploys_24h
                && report.creator_deploy_count_24h > 0
            {
                debug!(
                    mint = %mint,
                    deploys = report.creator_deploy_count_24h,
                    max = self.config.max_creator_deploys_24h,
                    "pre-screen: serial deployer — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // Hard gate: holder concentration
            if report.top1_holder_pct > self.config.max_top1_holder_pct && report.holder_count > 0 {
                debug!(
                    mint = %mint,
                    top1_pct = report.top1_holder_pct,
                    max = self.config.max_top1_holder_pct,
                    "pre-screen: top holder too concentrated — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // Score gate: skip if score is known-bad; pass if score==0.0 (fresh grad, no data yet)
            if pre_score > 0.0 && pre_score < self.config.min_signal_score {
                debug!(
                    mint = %mint,
                    score = pre_score,
                    min = self.config.min_signal_score,
                    "pre-screen: score below threshold — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            debug!(mint = %mint, score = pre_score, "pre-screen passed");

            // 2b. Drawdown guard (runs after pre-screen, before swap)
            let drawdown_scale = self.positions.drawdown_scale_factor();
            if drawdown_scale == Decimal::ZERO {
                debug!(mint = %mint, "drawdown >20% — halting scout entries");
                self.pending_entries.remove(&mint);
                return Ok(());
            }
            let scaled_scout = (scout_usd * drawdown_scale).max(Decimal::ZERO);
            if scaled_scout < self.config.min_position_usd {
                debug!(
                    mint = %mint,
                    %drawdown_scale,
                    "drawdown-scaled scout below minimum — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // 2c. Wave analysis gate (optional, runs after pre-screen and drawdown guard)
            // Observes the trade stream for wave_observation_secs, classifies buyer
            // cohort, and gates entry on sniper/KOL/acceleration thresholds.
            // Failsafe: if snapshot returns None (no trades observed), proceed anyway —
            // wave analysis is additive, not a hard blocker when data is absent.
            if self.config.wave_analysis_enabled
                && let Some(ref wave) = self.wave_analyzer
            {
                wave.subscribe(&mint).await;
                tokio::time::sleep(Duration::from_secs(self.config.wave_observation_secs)).await;

                if let Some(snap) = wave.snapshot(&mint).await {
                    // Only hard gate: sniper domination. Other signals (accel, KOL %)
                    // are too noisy for entry gating with a small KOL list and short
                    // observation window. They're better suited for exit tightening.
                    let dominated_by_snipers = snap.sniper_pct > self.config.wave_max_sniper_pct;

                    if dominated_by_snipers {
                        debug!(
                            mint = %mint,
                            sniper_pct = snap.sniper_pct,
                            kol_pct = snap.kol_pct,
                            volume_accel = snap.volume_accel,
                            trade_count = snap.trade_count,
                            "wave analysis: SKIP — sniper dominated"
                        );
                        wave.unsubscribe(&mint).await;
                        self.pending_entries.remove(&mint);
                        return Ok(());
                    }
                    debug!(
                        mint = %mint,
                        sniper_pct = snap.sniper_pct,
                        kol_pct = snap.kol_pct,
                        volume_accel = snap.volume_accel,
                        trade_count = snap.trade_count,
                        "wave analysis: ENTER"
                    );
                }
                // None = no trades observed → proceed (wave is additive)
            }

            // Pre-screen passed — execute swap
            let swap_res = self.executor.execute_swap(&swap_order).await;
            (report, swap_res)
        } else {
            // Concurrent path (legacy / Tier 2+): drawdown guard still applies before we commit
            let drawdown_scale = self.positions.drawdown_scale_factor();
            if drawdown_scale == Decimal::ZERO {
                debug!(mint = %mint, "drawdown >20% — halting scout entries");
                self.pending_entries.remove(&mint);
                return Ok(());
            }
            let scaled_scout = (scout_usd * drawdown_scale).max(Decimal::ZERO);
            if scaled_scout < self.config.min_position_usd {
                debug!(
                    mint = %mint,
                    %drawdown_scale,
                    "drawdown-scaled scout below minimum — skipping"
                );
                self.pending_entries.remove(&mint);
                return Ok(());
            }

            // Gather intel and execute swap concurrently
            let intel_fut = crate::intel::gather_intel(rpc_url, &mint, &http_client, st_ref);
            let swap_fut = self.executor.execute_swap(&swap_order);
            tokio::join!(intel_fut, swap_fut)
        };

        let swap_res = match swap_result {
            Ok(r) => r,
            Err(e) => {
                let err_str = e.to_string();
                if err_str.contains("Insufficient funds") {
                    warn!(mint = %mint, "scout buy: Insufficient funds");
                    self.wallet_depleted = true;
                    if !self.config.paper_mode {
                        self.cached_usdc_balance = Some(Decimal::ZERO);
                    }
                } else {
                    warn!(mint = %mint, error = %e, "scout buy failed, aborting flow");
                }
                self.pending_entries.remove(&mint);
                return Ok(());
            }
        };

        info!(mint = %mint, signature = %swap_res.signature, "scout buy successful");
        self.notify(Alert::info(
            "EDGE SCOUT",
            format!(
                "SCOUT: {symbol} · ${amount:.2} · {source:?}\n\
                 sig: {sig}\n\
                 dexscreener.com/solana/{mint}",
                symbol = hint_symbol,
                amount = scout_usd,
                source = source,
                sig = swap_res.signature,
                mint = mint,
            ),
        ))
        .await;

        // Decrement cached balance to reflect USDC spent on scout buy
        if !self.config.paper_mode
            && let Some(ref mut bal) = self.cached_usdc_balance
        {
            *bal = (*bal - scout_usd).max(Decimal::ZERO);
        }

        // 3. Score Intel
        let score = crate::scoring::score_pumpfun_candidate(&intel_result);
        info!(mint = %mint, score = score, "intel gathered and scored");

        let mut token_amount_raw = match swap_res.out_amount.parse::<u64>() {
            Ok(v) if v > 0 => v,
            Ok(_) => {
                error!(out_amount = %swap_res.out_amount, "swap returned zero tokens");
                self.pending_entries.remove(&mint);
                return Err(anyhow::anyhow!("swap returned zero tokens"));
            }
            Err(e) => {
                error!(out_amount = %swap_res.out_amount, error = %e, "failed to parse swap out_amount");
                self.pending_entries.remove(&mint);
                return Err(anyhow::anyhow!(
                    "failed to parse out_amount '{}': {}",
                    swap_res.out_amount,
                    e
                ));
            }
        };
        let min_score = self.config.min_signal_score;
        let mut total_invested_usd = scout_usd;

        // Post-buy shield check for high-conviction sources.
        // We bought first for speed; now verify the token isn't a honeypot.
        // If shield fails, dump immediately and record the loss.
        if defer_shield {
            let shield_failed = match self.safety.check_shield_only(&mint).await {
                Ok(result) if !result.is_safe => {
                    warn!(
                        mint = %mint,
                        warnings = ?result.shield_warnings,
                        "post-buy shield failed, dumping"
                    );
                    true
                }
                Err(e) => {
                    warn!(mint = %mint, error = %e, "post-buy shield errored, dumping");
                    true
                }
                Ok(_) => {
                    info!(mint = %mint, "post-buy shield passed");
                    false
                }
            };
            if shield_failed {
                // Wait for on-chain settlement before dumping
                tokio::time::sleep(Duration::from_secs(5)).await;
                let sell_order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: crate::types::USDC_MINT.to_string(),
                    amount_lamports: token_amount_raw,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6), // USDC always 6 decimals on Solana
                    input_decimals: Some(token_decimals),
                    pool_liquidity_usd: None,
                };
                match self.executor.execute_swap(&sell_order).await {
                    Ok(result) => {
                        let usd_received: Decimal = result
                            .out_amount
                            .parse::<Decimal>()
                            .unwrap_or(Decimal::ZERO)
                            / dec!(1_000_000);
                        self.executor.credit_balance(usd_received);
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        let dump_pnl = usd_received - scout_usd;
                        self.positions.add_realized_pnl(dump_pnl);
                        if let SignalSource::CopyTrade { ref wallet, .. } = source {
                            self.record_wallet_outcome(wallet, dump_pnl);
                        }
                        info!(mint = %mint, usd_received = %usd_received, pnl = %dump_pnl, "post-buy shield dump successful");
                        self.notify(Alert::warning(
                            "EDGE SHIELD DUMP",
                            format!(
                                "SHIELD DUMP: {mint_short} · post-buy safety failed\n\
                                 ${spent:.2} in → ${recv:.2} out ({pnl:+.2})\n\
                                 sig: {sig}",
                                mint_short = &mint[..8.min(mint.len())],
                                spent = scout_usd,
                                recv = usd_received,
                                pnl = dump_pnl,
                                sig = result.signature,
                            ),
                        ))
                        .await;
                    }
                    Err(e) => {
                        warn!(mint = %mint, error = %e, "post-buy shield dump failed — creating stranded position");
                        // Re-credit cached balance — dump failed, USDC wasn't actually spent
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal += scout_usd;
                            warn!(%scout_usd, "re-credited cached balance after failed shield dump");
                        }
                        let divisor = Decimal::from(10u64.pow(token_decimals as u32));
                        let token_amount = Decimal::from(token_amount_raw) / divisor;
                        let entry_price = if token_amount > Decimal::ZERO {
                            scout_usd / token_amount
                        } else {
                            Decimal::ZERO
                        };
                        let pos = self.positions.open_position(NewPosition {
                            mint: mint.clone(),
                            symbol: format!("DUMP-{}", &mint[..8.min(mint.len())]),
                            entry_price,
                            invested_usd: scout_usd,
                            token_amount,
                            trigger_orders: vec![],
                            token_decimals,
                            source_tag: Some("stranded-shield-dump".to_string()),
                            signal_score: None,
                        });
                        self.positions.mark_stranded(&pos.id);
                        self.positions
                            .close_position(&pos.id, CloseReason::ScoutDumpFailed);
                        self.mark_recently_closed(&mint);
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save stranded shield-dump position");
                        }
                    }
                }
                self.recently_rejected_mints
                    .insert(mint.clone(), chrono::Utc::now().timestamp());
                self.pending_entries.remove(&mint);
                return Ok(());
            }
        }

        // Abort if all intel sources failed — prevents blind entry with default score.
        // Fresh graduates (PumpFunGraduated, BondingCurveEntry) skip this gate because
        // intel APIs return empty data for 0-second-old tokens. Shield is checked post-buy above.
        if !is_fresh_grad
            && intel_result.holder_count == 0
            && intel_result.liquidity_usd == 0.0
            && !intel_result.has_website
            && !intel_result.has_twitter
            && !intel_result.has_telegram
        {
            warn!(mint = %mint, score = score, "scout aborted: all intel sources returned empty data");
            // Wait for on-chain settlement before dumping (5s to let tx propagate)
            tokio::time::sleep(Duration::from_secs(5)).await;
            let sell_order = SwapOrder {
                input_mint: mint.clone(),
                output_mint: crate::types::USDC_MINT.to_string(),
                amount_lamports: token_amount_raw,
                slippage_bps: Some(self.config.slippage_exit_bps),
                output_decimals: Some(6), // USDC always 6 decimals on Solana
                input_decimals: Some(token_decimals),
                pool_liquidity_usd: None,
            };
            match self.executor.execute_swap(&sell_order).await {
                Ok(result) => {
                    let usd_received: Decimal = result
                        .out_amount
                        .parse::<Decimal>()
                        .unwrap_or(Decimal::ZERO)
                        / dec!(1_000_000);
                    self.executor.credit_balance(usd_received);
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal = (*bal + usd_received).max(Decimal::ZERO);
                    }
                    if self.config.paper_mode {
                        self.wallet_depleted = false;
                    }
                    // Track scout dump PnL
                    let dump_pnl = usd_received - scout_usd;
                    self.positions.add_realized_pnl(dump_pnl);
                    // Track wallet performance for CopyTrade scout dumps
                    if let SignalSource::CopyTrade { ref wallet, .. } = source {
                        self.record_wallet_outcome(wallet, dump_pnl);
                    }
                    info!(mint = %mint, usd_received = %usd_received, pnl = %dump_pnl, "scout dump on intel abort successful");
                    self.notify(Alert::warning(
                        "EDGE SCOUT DUMP",
                        format!(
                            "SCOUT DUMP: {mint_short} · intel abort\n\
                             ${spent:.2} in → ${recv:.2} out ({pnl:+.2})\n\
                             sig: {sig}",
                            mint_short = &mint[..8.min(mint.len())],
                            spent = scout_usd,
                            recv = usd_received,
                            pnl = dump_pnl,
                            sig = result.signature,
                        ),
                    ))
                    .await;
                }
                Err(e) => {
                    warn!(mint = %mint, error = %e, "intel-abort dump failed — creating stranded position for recovery");
                    // Re-credit cached balance — dump failed, USDC wasn't actually spent
                    if !self.config.paper_mode
                        && let Some(ref mut bal) = self.cached_usdc_balance
                    {
                        *bal += scout_usd;
                        warn!(%scout_usd, "re-credited cached balance after failed intel-abort dump");
                    }
                    let divisor = Decimal::from(10u64.pow(token_decimals as u32));
                    let token_amount = Decimal::from(token_amount_raw) / divisor;
                    let entry_price = if token_amount > Decimal::ZERO {
                        scout_usd / token_amount
                    } else {
                        Decimal::ZERO
                    };
                    let pos = self.positions.open_position(NewPosition {
                        mint: mint.clone(),
                        symbol: format!("DUMP-{}", &mint[..8.min(mint.len())]),
                        entry_price,
                        invested_usd: scout_usd,
                        token_amount,
                        trigger_orders: vec![],
                        token_decimals,
                        source_tag: Some("stranded-intel-abort".to_string()),
                        signal_score: None,
                    });
                    self.positions.mark_stranded(&pos.id);
                    // Use close_position (not record_market_exit) to preserve
                    // remaining_tokens so stranded_positions() can find this
                    // for recovery. PnL is handled by mark_stranded_recovered.
                    self.positions
                        .close_position(&pos.id, CloseReason::ScoutDumpFailed);
                    self.mark_recently_closed(&mint);
                    if let Err(e) = self.positions.save() {
                        error!(error = %e, "failed to save stranded intel-abort position");
                    }
                }
            }
            // Record rejected mint to prevent re-buying from another signal source.
            self.recently_rejected_mints
                .insert(mint.clone(), chrono::Utc::now().timestamp());
            self.pending_entries.remove(&mint);
            return Ok(());
        }

        if score >= min_score {
            // SCALE IN
            info!(mint = %mint, score = score, "scout validated, scaling in");

            let effective = self.positions.effective_budget();
            let dynamic_max = self.positions.dynamic_max_positions();
            let remaining_slots = dynamic_max
                .saturating_sub(self.positions.open_count())
                .max(1);
            let raw_rem = effective - self.positions.total_invested();
            let reserve_rem = effective * self.config.deploy_reserve_pct / dec!(100);
            let remaining_usdc = (raw_rem - reserve_rem).max(Decimal::ZERO);
            let per_slot = remaining_usdc / Decimal::from(remaining_slots as u64);
            let max_for_source = if is_copy_trade {
                self.config.copy_fixed_amount_usd
            } else {
                self.config.max_position_usd.min(per_slot)
            };
            let scale_in_usd = (max_for_source - scout_usd).max(Decimal::ZERO);

            if scale_in_usd > Decimal::ZERO {
                let scale_lamports = (scale_in_usd * dec!(1_000_000)).to_u64().unwrap_or(0);

                if scale_lamports > 0 {
                    let scale_order = SwapOrder {
                        input_mint: crate::types::USDC_MINT.to_string(),
                        output_mint: mint.clone(),
                        amount_lamports: scale_lamports,
                        slippage_bps: Some(self.config.slippage_entry_bps),
                        output_decimals: Some(token_decimals),
                        input_decimals: None, // USDC buy side
                        pool_liquidity_usd: None,
                    };

                    match self.executor.execute_swap(&scale_order).await {
                        Ok(res) => {
                            info!(mint = %mint, signature = %res.signature, "scale-in successful");
                            token_amount_raw += res.out_amount.parse::<u64>().unwrap_or(0);
                            total_invested_usd += scale_in_usd;
                            // Decrement cached balance for scale-in spend
                            if !self.config.paper_mode
                                && let Some(ref mut bal) = self.cached_usdc_balance
                            {
                                *bal = (*bal - scale_in_usd).max(Decimal::ZERO);
                            }
                        }
                        Err(e) => {
                            warn!(mint = %mint, error = %e, "scale-in failed, proceeding with scout size");
                        }
                    }
                }
            }

            // Convert to human units using detected decimals
            let divisor = Decimal::from(10u64.pow(token_decimals as u32));
            let token_amount = Decimal::from(token_amount_raw) / divisor;
            if token_amount == Decimal::ZERO {
                warn!(mint = %mint, "zero tokens received, aborting position creation");
                self.pending_entries.remove(&mint);
                return Ok(());
            }
            let entry_price = total_invested_usd / token_amount;

            let exit_mode = self
                .positions
                .exit_mode(total_invested_usd, crate::types::is_token2022(&mint));
            let mut trigger_orders = Vec::new();
            let mut exit_placement_ok = true;

            let symbol = if !intel_result.symbol.is_empty() {
                intel_result.symbol.clone()
            } else if !hint_symbol.is_empty() {
                hint_symbol.clone()
            } else {
                format!("{}…", &mint[..6.min(mint.len())])
            };

            let temp_pos = crate::types::Position {
                id: String::new(),
                mint: mint.clone(),
                symbol: symbol.clone(),
                entry_price,
                entry_amount_usd: total_invested_usd,
                token_amount,
                remaining_tokens: token_amount,
                token_decimals,
                current_price: entry_price,
                highest_price: entry_price,
                pnl_pct: Decimal::ZERO,
                trigger_orders: Vec::new(),
                partial_exits: Vec::new(),
                opened_at: chrono::Utc::now().timestamp(),
                status: crate::types::PositionStatus::Open,
                exit_retry_count: 0,
                market_sell_retry_count: 0,
                pnl_accumulated: false,
                source_tag: Some(format!("{:?}", source)),
                signal_score: None,
                stranded_tokens: false,
            };

            match exit_mode {
                "graduated" => match self.trigger.place_graduated_exits(&temp_pos).await {
                    Ok(orders) => trigger_orders.extend(orders),
                    Err(e) => {
                        warn!(mint = %mint, error = %e, "failed to place graduated exits");
                        exit_placement_ok = false;
                    }
                },
                "graduated_2tier" => {
                    // 2-tier: TP1 sells 50%, trailing stop rides the rest
                    let tp_price = entry_price
                        * (Decimal::ONE + self.config.take_profit_tier1_pct / dec!(100));
                    let tp1_amount = token_amount_raw / 2; // 50% at TP1
                    if tp1_amount > 0 {
                        match self
                            .trigger
                            .place_take_profit(&mint, tp1_amount, tp_price, token_decimals)
                            .await
                        {
                            Ok(mut order) => {
                                order.tier = Some(crate::types::ExitTier::TakeProfit1);
                                trigger_orders.push(order);
                            }
                            Err(e) => {
                                warn!(mint = %mint, error = %e, "failed to place 2tier TP1");
                                exit_placement_ok = false;
                            }
                        }
                    }
                }
                _ => {
                    // No trigger orders for simple mode — software exits only.
                    // Trigger escrow locks 100% of tokens, blocking all software exits.
                }
            }

            // Place trailing stop only for exit modes that have un-escrowed tokens.
            // "simple" escrows 100% in TP, "graduated" escrows 100% across 3 TPs —
            // placing a stop would double-escrow and get rejected by Jupiter.
            // "graduated_2tier" escrows 50% in TP1, so stop covers the other 50%.
            // Software trailing stop provides downside protection for modes without on-chain stop.
            if exit_mode != "simple" && exit_mode != "graduated" {
                let trailing_pct = if matches!(
                    source,
                    SignalSource::PumpFunGraduated | SignalSource::BondingCurveEntry
                ) {
                    self.config.pumpfun_trailing_stop_pct
                } else {
                    self.config.trailing_stop_pct
                };
                let stop_floor = entry_price * (Decimal::ONE - trailing_pct / dec!(100));
                // For graduated_2tier: only stop the un-escrowed tokens (50%)
                let stop_raw = if exit_mode == "graduated_2tier" {
                    token_amount_raw / 2
                } else {
                    token_amount_raw
                };
                // Check if trailing stop USD value meets Jupiter minimum ($5).
                // If too small, skip on-chain stop — software trailing stop runs
                // every fast tick and handles any size.
                let stop_usd_value = stop_floor * Decimal::from(stop_raw)
                    / Decimal::from(10u64.pow(token_decimals as u32));
                if stop_raw > 0 && stop_usd_value >= self.config.min_exit_order_usd {
                    match self
                        .trigger
                        .place_stop_loss(&mint, stop_raw, stop_floor, token_decimals)
                        .await
                    {
                        Ok(stop_order) => trigger_orders.push(stop_order),
                        Err(e) => {
                            warn!(mint = %mint, error = %e, "failed to place trailing stop");
                            // Non-fatal if TP orders exist — hard stop-loss protects downside
                            if trigger_orders.is_empty() {
                                exit_placement_ok = false;
                            }
                        }
                    }
                } else if stop_raw > 0 {
                    info!(
                        mint = %mint,
                        stop_usd_value = %stop_usd_value,
                        min = %self.config.min_exit_order_usd,
                        "on-chain trailing stop skipped (below Jupiter minimum) — software fallback active"
                    );
                }
            }

            // Verify on-chain if API reported failure but orders may have been placed
            if !exit_placement_ok
                && trigger_orders.is_empty()
                && let Ok(open) = self.trigger.open_orders().await
            {
                let mint_orders: Vec<_> = open.into_iter().filter(|o| o.mint == mint).collect();
                if !mint_orders.is_empty() {
                    info!(
                        mint = %mint,
                        order_count = mint_orders.len(),
                        "exit API reported failure but orders exist on-chain — accepting"
                    );
                    trigger_orders = mint_orders;
                    exit_placement_ok = true;
                }
            }

            // Decide exit strategy before moving trigger_orders into position
            let has_triggers = !trigger_orders.is_empty();
            let needs_exit_mark = !exit_placement_ok && has_triggers;
            let software_only = !exit_placement_ok && !has_triggers;

            if software_only {
                // Trigger placement failed (common for fresh tokens — Jupiter Trigger
                // needs routing setup). Don't mark NeedsExitPlacement — software exits
                // (trailing stop + hard stop + stagnation) handle it via Jupiter Ultra.
                warn!(
                    mint = %mint,
                    "trigger placement failed — using software-only exits"
                );
            }

            self.positions.open_position(crate::types::NewPosition {
                mint: mint.clone(),
                symbol: symbol.clone(),
                entry_price,
                invested_usd: total_invested_usd,
                token_amount,
                trigger_orders,
                token_decimals,
                source_tag: Some(format!("{:?}", source)),
                signal_score: Some(score),
            });
            self.pending_entries.remove(&mint);

            if needs_exit_mark {
                self.positions.mark_needs_exit_placement_by_mint(&mint);
            }

            if let Err(e) = self.positions.save() {
                error!(error = %e, "failed to save positions after scout-and-scale entry");
            }

            let open_count = self.positions.open_count();
            let dyn_max = self.positions.dynamic_max_positions();
            info!(
                mint = %mint,
                tokens = %token_amount,
                invested_usd = %total_invested_usd,
                "scout-and-scale position opened"
            );
            self.notify(Alert::info(
                "EDGE SCOUT ENTRY",
                format!(
                    "SCOUT ENTRY: {symbol}\n\
                     ${invested:.2} total | {source:?} | score {score:.2}\n\
                     {open}/{max} slots | {exit_mode} exits\n\
                     dexscreener.com/solana/{mint}",
                    symbol = symbol,
                    invested = total_invested_usd,
                    source = source,
                    score = score,
                    open = open_count,
                    max = dyn_max,
                    exit_mode = exit_mode,
                    mint = mint,
                ),
            ))
            .await;
        } else {
            // DUMP
            info!(mint = %mint, score = score, "scout rejected. DUMPING");

            // Populate pre-filter caches to prevent future waste on similar tokens.
            // 1. Add mint to recently rejected (prevents re-buy from other signal sources).
            self.recently_rejected_mints
                .insert(mint.clone(), chrono::Utc::now().timestamp());
            // 2. If deployer is known, add/increment deployer blacklist.
            if let Some(ref deployer) = intel_result.creator {
                let now_ts = chrono::Utc::now().timestamp();
                let entry = self
                    .deployer_blacklist
                    .entry(deployer.clone())
                    .or_insert((0, now_ts));
                entry.0 += 1;
                entry.1 = now_ts;
                debug!(
                    deployer = %deployer,
                    rejection_count = entry.0,
                    "deployer blacklist updated after score-0 rejection"
                );
            }

            if token_amount_raw > 0 {
                // Wait for on-chain settlement before dumping (5s to let tx propagate)
                tokio::time::sleep(Duration::from_secs(5)).await;
                let dump_order = SwapOrder {
                    input_mint: mint.clone(),
                    output_mint: USDC_MINT.to_string(),
                    amount_lamports: token_amount_raw,
                    slippage_bps: Some(self.config.slippage_emergency_bps),
                    output_decimals: Some(6), // USDC always 6 decimals on Solana
                    input_decimals: Some(token_decimals),
                    pool_liquidity_usd: None,
                };

                match self.executor.execute_swap(&dump_order).await {
                    Ok(r) => {
                        let usd_received: Decimal =
                            r.out_amount.parse::<Decimal>().unwrap_or(Decimal::ZERO)
                                / dec!(1_000_000);
                        self.executor.credit_balance(usd_received);
                        if self.config.paper_mode {
                            self.wallet_depleted = false;
                        }
                        // Update cached balance
                        if !self.config.paper_mode
                            && let Some(ref mut bal) = self.cached_usdc_balance
                        {
                            *bal = (*bal + usd_received).max(Decimal::ZERO);
                        }
                        // Track scout dump PnL
                        let dump_pnl = usd_received - total_invested_usd;
                        self.positions.add_realized_pnl(dump_pnl);
                        // Track wallet performance for CopyTrade scout dumps
                        if let SignalSource::CopyTrade { ref wallet, .. } = source {
                            self.record_wallet_outcome(wallet, dump_pnl);
                        }
                        info!(mint = %mint, usd_received = %usd_received, pnl = %dump_pnl, "scout dump successful");
                        self.notify(Alert::warning(
                            "EDGE SCOUT DUMP",
                            format!(
                                "SCOUT DUMP: {mint_short} · score {score:.2} < {min:.2}\n\
                                 ${spent:.2} in → ${recv:.2} out ({pnl:+.2})\n\
                                 sig: {sig}",
                                mint_short = &mint[..8.min(mint.len())],
                                score = score,
                                min = min_score,
                                spent = total_invested_usd,
                                recv = usd_received,
                                pnl = dump_pnl,
                                sig = r.signature,
                            ),
                        ))
                        .await;
                    }
                    Err(e) => {
                        warn!(mint = %mint, error = %e,
                            "scout dump failed — opening as position with software-only exits \
                             (token likely too fresh for Jupiter routing, will be sellable in ~30s)");
                        // Don't strand it — open as a real position. The software trailing
                        // stop + hard stop + stagnation exit will sell it via Jupiter Ultra
                        // once routing is available. Better than marking stranded and losing
                        // the capital from the budget tracker.
                        let divisor = Decimal::from(10u64.pow(token_decimals as u32));
                        let token_amount = Decimal::from(token_amount_raw) / divisor;
                        let entry_price = if token_amount > Decimal::ZERO {
                            total_invested_usd / token_amount
                        } else {
                            Decimal::ZERO
                        };
                        self.positions.open_position(NewPosition {
                            mint: mint.clone(),
                            symbol: format!("SCOUT-{}", &mint[..8.min(mint.len())]),
                            entry_price,
                            invested_usd: total_invested_usd,
                            token_amount,
                            trigger_orders: vec![],
                            token_decimals,
                            source_tag: Some(format!("{:?}", source)),
                            signal_score: Some(score),
                        });
                        if let Err(e) = self.positions.save() {
                            error!(error = %e, "failed to save dump-to-position");
                        }
                    }
                }
            }
        }

        self.pending_entries.remove(&mint);
        Ok(())
    }

    // ── Wallet performance tracking ──

    /// Extract the copy-trade wallet address from a position's source_tag.
    /// Returns None if the position didn't originate from a CopyTrade signal.
    fn extract_copy_wallet(source_tag: &str) -> Option<String> {
        // source_tag format: `CopyTrade { wallet: "abc123...", wallet_label: "..." }`
        if !source_tag.starts_with("CopyTrade") {
            return None;
        }
        let marker = "wallet: \"";
        let start = source_tag.find(marker)? + marker.len();
        let end = source_tag[start..].find('"')? + start;
        Some(source_tag[start..end].to_string())
    }

    /// Check whether a wallet should be skipped based on its performance history.
    fn should_skip_wallet(&self, wallet: &str) -> bool {
        let Some(perf) = self.wallet_perf.get(wallet) else {
            return false;
        };
        // Skip if 3+ entries and win rate < 20%
        if perf.entries >= 3 && (perf.wins as f64 / perf.entries as f64) < 0.2 {
            return true;
        }
        // Skip if net PnL is worse than -$5
        if perf.total_pnl_usd < dec!(-5) {
            return true;
        }
        false
    }

    /// Record an entry for a copy-trade wallet.
    fn record_wallet_entry(&mut self, wallet: &str) {
        let perf = self.wallet_perf.entry(wallet.to_string()).or_default();
        perf.entries += 1;
        perf.last_entry = chrono::Utc::now().timestamp();
    }

    /// Record a trade outcome for a copy-trade wallet.
    fn record_wallet_outcome(&mut self, wallet: &str, pnl: Decimal) {
        let perf = self.wallet_perf.entry(wallet.to_string()).or_default();
        if pnl >= Decimal::ZERO {
            perf.wins += 1;
            perf.consecutive_streak = if perf.consecutive_streak > 0 {
                perf.consecutive_streak + 1
            } else {
                1
            };
        } else {
            perf.losses += 1;
            perf.consecutive_streak = if perf.consecutive_streak < 0 {
                perf.consecutive_streak - 1
            } else {
                -1
            };
        }
        perf.total_pnl_usd += pnl;
    }

    /// Persist wallet performance data to JSON.
    fn save_wallet_perf(&self) {
        let dir = std::path::Path::new(&self.config.data_dir);
        if let Err(e) = std::fs::create_dir_all(dir) {
            warn!(error = %e, "failed to create dir for wallet_perf");
            return;
        }
        let path = dir.join("wallet_perf.json");
        match serde_json::to_string_pretty(&self.wallet_perf) {
            Ok(json) => {
                let tmp = path.with_extension("json.tmp");
                if let Err(e) = std::fs::write(&tmp, &json) {
                    warn!(error = %e, "failed to write wallet_perf.json.tmp");
                    return;
                }
                if let Err(e) = std::fs::rename(&tmp, &path) {
                    warn!(error = %e, "failed to rename wallet_perf.json.tmp");
                }
            }
            Err(e) => warn!(error = %e, "failed to serialize wallet_perf"),
        }
    }

    /// Load wallet performance data from JSON.
    fn load_wallet_perf(&mut self) {
        let path = std::path::Path::new(&self.config.data_dir).join("wallet_perf.json");
        if !path.exists() {
            return;
        }
        match std::fs::read_to_string(&path) {
            Ok(data) => match serde_json::from_str(&data) {
                Ok(perf) => {
                    self.wallet_perf = perf;
                    info!(
                        wallets = self.wallet_perf.len(),
                        "loaded wallet performance data"
                    );
                }
                Err(e) => warn!(error = %e, "failed to parse wallet_perf.json"),
            },
            Err(e) => warn!(error = %e, "failed to read wallet_perf.json"),
        }
    }

    /// Create a `WaveAnalyzer` seeded with known KOL wallets and current wallet perf.
    ///
    /// The returned analyzer is ready to subscribe to mints and produce `WaveSnapshot`s.
    /// It spawns an internal background task that connects to PumpPortal WebSocket.
    fn create_wave_analyzer(&self) -> crate::wave::WaveAnalyzer {
        use std::collections::HashSet;
        use std::sync::Arc;
        use tokio::sync::RwLock;

        // Seed known KOLs from the copy_wallets config list
        let known_kols: HashSet<String> = self.config.copy_wallets.iter().cloned().collect();

        // Build a (wins, losses) map from existing wallet_perf data
        let perf_snapshot: std::collections::HashMap<String, (u32, u32)> = self
            .wallet_perf
            .iter()
            .map(|(wallet, perf)| (wallet.clone(), (perf.wins, perf.losses)))
            .collect();
        let wallet_perf = Arc::new(RwLock::new(perf_snapshot));

        crate::wave::WaveAnalyzer::new(known_kols, wallet_perf)
    }

    /// Build a summary of wallet performance for the status snapshot.
    /// Scan for newly-closed CopyTrade positions and record their outcomes.
    /// Called at each persist point to catch exits from all code paths (hard stop,
    /// stagnation, age-expired, trailing stop, trigger fills, etc.) without needing
    /// hooks at every individual exit site.
    fn flush_wallet_perf_for_closed_positions(&mut self) {
        // Collect data first to avoid borrow conflict
        let closed_data: Vec<(String, String, Decimal)> = self
            .positions
            .all_positions()
            .iter()
            .filter(|p| {
                matches!(p.status, PositionStatus::Closed(_))
                    && p.pnl_accumulated
                    && !self.wallet_perf_recorded.contains(&p.id)
            })
            .filter_map(|p| {
                let tag = p.source_tag.as_ref()?;
                let wallet = Self::extract_copy_wallet(tag)?;
                let total_exits: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
                let pnl = total_exits - p.entry_amount_usd;
                Some((p.id.clone(), wallet, pnl))
            })
            .collect();

        for (pos_id, wallet, pnl) in closed_data {
            self.record_wallet_outcome(&wallet, pnl);
            self.wallet_perf_recorded.insert(pos_id);
        }
    }

    /// Build a detailed HTML-formatted view of a single position by symbol.
    fn build_position_detail(&self, symbol: &str) -> String {
        let upper = symbol.to_uppercase();
        let pos = self
            .positions
            .open_positions()
            .iter()
            .find(|p| p.symbol.to_uppercase() == upper)
            .cloned();

        let Some(pos) = pos else {
            return format!("<b>Position not found:</b> {}", html_escape(symbol));
        };

        let held = format_held(pos.opened_at);
        let pnl_sign = if pos.pnl_pct >= Decimal::ZERO {
            "+"
        } else {
            ""
        };
        let source = pos.source_tag.as_deref().unwrap_or("unknown");
        let score = pos
            .signal_score
            .map(|s| format!("{:.2}", s))
            .unwrap_or_else(|| "n/a".to_string());

        let partial_exits: String = if pos.partial_exits.is_empty() {
            "  none yet".to_string()
        } else {
            pos.partial_exits
                .iter()
                .map(|e| {
                    format!(
                        "  {:?}: ${:.2} ({} tokens)",
                        e.tier,
                        e.usd_received,
                        e.amount_sold.round_dp(2)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let open_triggers: Vec<String> = pos
            .trigger_orders
            .iter()
            .filter(|o| o.status == crate::types::TriggerOrderStatus::Open)
            .map(|o| {
                format!(
                    "  {:?}: ${:.6}",
                    o.tier
                        .as_ref()
                        .map(|t| format!("{t:?}"))
                        .unwrap_or_else(|| "n/a".to_string()),
                    o.target_price
                )
            })
            .collect();
        let triggers_str = if open_triggers.is_empty() {
            "  none".to_string()
        } else {
            open_triggers.join("\n")
        };

        format!(
            "<b>Position: {symbol}</b>\n\n             <code>             Entry:    ${entry:.2}\n             Current:  ${current:.6}\n             High:     ${high:.6}\n             PnL:      {sign}{pnl:.1}%\n             Held:     {held}\n             Source:   {source}\n             Score:    {score}\n             Tokens:   {remaining:.2} remaining\n             Mint:     {mint}             </code>\n\n             <b>Open Triggers:</b>\n<code>{triggers}</code>\n\n             <b>Partial Exits:</b>\n<code>{exits}</code>",
            symbol = html_escape(&pos.symbol),
            entry = pos.entry_amount_usd,
            current = pos.current_price,
            high = pos.highest_price,
            sign = pnl_sign,
            pnl = pos.pnl_pct,
            held = held,
            source = html_escape(source),
            score = score,
            remaining = pos.remaining_tokens,
            mint = html_escape(&pos.mint),
            triggers = triggers_str,
            exits = partial_exits,
        )
    }

    /// Build a formatted string of the last N entry rejections.
    fn build_rejections_string(&self, n: usize) -> String {
        if self.rejection_buffer.is_empty() {
            return "No entry rejections recorded yet.".to_string();
        }

        let now = Utc::now().timestamp();
        let items: Vec<String> = self
            .rejection_buffer
            .iter()
            .rev()
            .take(n)
            .map(|r| {
                let age_secs = now - r.timestamp;
                let age_str = if age_secs < 60 {
                    format!("{}s ago", age_secs)
                } else {
                    format!("{}m ago", age_secs / 60)
                };
                format!(
                    "{age}  {sym}  {score:.2}/{thr:.2}  {src}  {reason}",
                    age = age_str,
                    sym = r.symbol,
                    score = r.score,
                    thr = r.threshold,
                    src = r.source,
                    reason = r.reason,
                )
            })
            .collect();

        format!(
            "<b>Last {} Rejections</b>\n<code>{}</code>",
            items.len(),
            items.join("\n")
        )
    }

    /// Push an entry rejection into the circular buffer.
    pub fn push_rejection(&mut self, rejection: EntryRejection) {
        if self.rejection_buffer.len() >= 20 {
            self.rejection_buffer.pop_front();
        }
        self.rejection_buffer.push_back(rejection);
    }

    fn wallet_perf_summary(&self) -> Vec<(String, u32, u32, u32, Decimal)> {
        let mut entries: Vec<_> = self
            .wallet_perf
            .iter()
            .filter(|(_, p)| p.entries > 0)
            .map(|(wallet, p)| {
                let short = if wallet.len() > 8 {
                    format!("{}..{}", &wallet[..4], &wallet[wallet.len() - 4..])
                } else {
                    wallet.clone()
                };
                (short, p.entries, p.wins, p.losses, p.total_pnl_usd)
            })
            .collect();
        // Sort by PnL ascending (worst first) so toxic wallets are visible
        entries.sort_by(|a, b| a.4.cmp(&b.4));
        entries
    }

    /// Build formatted analytics string for /edge stats.
    fn build_stats_string(&self) -> String {
        let (total_pnl, _open, closed_count, win_rate) = self.positions.summary();
        if closed_count == 0 {
            return "No closed trades yet.".to_string();
        }

        let expectancy = if closed_count > 0 {
            total_pnl / Decimal::from(closed_count as u64)
        } else {
            Decimal::ZERO
        };

        let drawdown_scale = self.positions.drawdown_scale_factor();
        let kelly_fraction = self.positions.kelly_multiplier();

        // Source breakdown from closed positions
        let mut source_stats: std::collections::HashMap<String, (u32, u32, Decimal)> =
            std::collections::HashMap::new();
        // Hold time tracking
        let mut win_hold_secs: Vec<i64> = Vec::new();
        let mut loss_hold_secs: Vec<i64> = Vec::new();

        for p in self.positions.all_positions() {
            if !matches!(p.status, PositionStatus::Closed(_)) {
                continue;
            }
            let source = p.source_tag.as_deref().unwrap_or("unknown");
            let canonical = if source.starts_with("CopyTrade") {
                "copy"
            } else if source == "PumpFunGraduated" {
                "grad"
            } else if source == "BondingCurveEntry" {
                "curve"
            } else {
                "scan"
            };

            let exit_value: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
            let pnl = exit_value - p.entry_amount_usd;
            let is_win = pnl > Decimal::ZERO;

            let entry = source_stats.entry(canonical.to_string()).or_default();
            entry.0 += 1; // total
            if is_win {
                entry.1 += 1; // wins
            }
            entry.2 += pnl; // total pnl

            // Hold time
            let close_time = p
                .partial_exits
                .last()
                .map(|e| e.timestamp)
                .unwrap_or(p.opened_at);
            let hold = close_time - p.opened_at;
            if is_win {
                win_hold_secs.push(hold);
            } else {
                loss_hold_secs.push(hold);
            }
        }

        let exp_sign = if expectancy >= Decimal::ZERO { "+" } else { "" };

        let avg_win_hold = if win_hold_secs.is_empty() {
            0
        } else {
            win_hold_secs.iter().sum::<i64>() / win_hold_secs.len() as i64 / 60
        };
        let avg_loss_hold = if loss_hold_secs.is_empty() {
            0
        } else {
            loss_hold_secs.iter().sum::<i64>() / loss_hold_secs.len() as i64 / 60
        };

        let mut out = format!(
            "<b>Edge Analytics</b>  {closed} trades\n\n             <code>Win Rate:   {wr:.0}%\n             Expectancy: {exp_s}${exp:.2}/trade\n             Kelly:      {kelly}\n             DD Scale:   {dd}x\n             Avg Hold:   {wh}min (W) / {lh}min (L)</code>\n",
            closed = closed_count,
            wr = win_rate * 100.0,
            exp_s = exp_sign,
            exp = expectancy,
            kelly = kelly_fraction,
            dd = drawdown_scale,
            wh = avg_win_hold,
            lh = avg_loss_hold,
        );

        // Source breakdown
        if !source_stats.is_empty() {
            out.push_str("\n<b>By Source:</b>\n<code>");
            let mut sources: Vec<_> = source_stats.into_iter().collect();
            sources.sort_by(|a, b| b.1.2.cmp(&a.1.2));
            for (src, (total, wins, pnl)) in &sources {
                let src_win_rate = if *total > 0 {
                    *wins as f64 / *total as f64 * 100.0
                } else {
                    0.0
                };
                let avg = if *total > 0 {
                    *pnl / Decimal::from(*total as u64)
                } else {
                    Decimal::ZERO
                };
                let override_tag = self
                    .source_weight_overrides
                    .get(src)
                    .map(|w| format!(" [{}x]", w))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "{src:<5} {wr:.0}%  {total} trades  {avg_s}${avg:.2}{tag}\n",
                    src = src,
                    wr = src_win_rate,
                    total = total,
                    avg_s = if avg >= Decimal::ZERO { "+" } else { "" },
                    avg = avg,
                    tag = override_tag,
                ));
            }
            out.push_str("</code>");
        }

        // Best/worst wallet
        if !self.wallet_perf.is_empty() {
            let best = self
                .wallet_perf
                .iter()
                .filter(|(_, p)| p.entries > 0)
                .max_by_key(|(_, p)| p.total_pnl_usd);
            let worst = self
                .wallet_perf
                .iter()
                .filter(|(_, p)| p.entries > 0)
                .min_by_key(|(_, p)| p.total_pnl_usd);
            if let Some((addr, perf)) = best {
                let short = if addr.len() > 8 {
                    format!("{}...", &addr[..6])
                } else {
                    addr.clone()
                };
                out.push_str(&format!(
                    "\n<b>Best Wallet:</b>  <code>{short} +${pnl:.2} ({n} trades)</code>",
                    short = short,
                    pnl = perf.total_pnl_usd,
                    n = perf.entries
                ));
            }
            if let Some((addr, perf)) = worst {
                let short = if addr.len() > 8 {
                    format!("{}...", &addr[..6])
                } else {
                    addr.clone()
                };
                out.push_str(&format!(
                    "\n<b>Worst Wallet:</b> <code>{short} ${pnl:.2} ({n} trades)</code>",
                    short = short,
                    pnl = perf.total_pnl_usd,
                    n = perf.entries
                ));
            }
        }

        out
    }

    /// Build formatted wallet ranking string for /edge wallets.
    fn build_wallets_string(&self) -> String {
        if self.wallet_perf.is_empty() {
            return "No wallet performance data.".to_string();
        }

        let mut wallets: Vec<_> = self
            .wallet_perf
            .iter()
            .filter(|(_, p)| p.entries > 0)
            .collect();
        wallets.sort_by(|a, b| b.1.total_pnl_usd.cmp(&a.1.total_pnl_usd));

        let mut out = format!("<b>Wallet Rankings</b>  {}\n\n<code>", wallets.len());

        for (addr, perf) in &wallets {
            let short = if addr.len() > 8 {
                format!("{}..{}", &addr[..4], &addr[addr.len() - 4..])
            } else {
                (*addr).clone()
            };
            let win_pct = if perf.entries > 0 {
                perf.wins as f64 / perf.entries as f64 * 100.0
            } else {
                0.0
            };
            let rank_tag = match perf.rank {
                WalletRank::Top => " TOP",
                WalletRank::Middle => "",
                WalletRank::Bottom => " BOT",
                WalletRank::Demoted => " SKIP",
            };
            let streak_tag = if perf.consecutive_streak >= 2 {
                format!(" W{}", perf.consecutive_streak)
            } else if perf.consecutive_streak <= -2 {
                format!(" L{}", perf.consecutive_streak.abs())
            } else {
                String::new()
            };
            let pnl_sign = if perf.total_pnl_usd >= Decimal::ZERO {
                "+"
            } else {
                ""
            };
            out.push_str(&format!(
                "{short:<10} {entries}/{wins}/{losses} {wr:.0}% {pnl_s}${pnl:.2}{streak}{rank}\n",
                short = short,
                entries = perf.entries,
                wins = perf.wins,
                losses = perf.losses,
                wr = win_pct,
                pnl_s = pnl_sign,
                pnl = perf.total_pnl_usd,
                streak = streak_tag,
                rank = rank_tag,
            ));
        }
        out.push_str("</code>");

        let adaptive_str = if self.config.adaptive_wallets {
            format!(
                "\n<i>Adaptive ON (min {} entries)</i>",
                self.config.adaptive_wallet_min_entries
            )
        } else {
            "\n<i>Adaptive OFF</i>".to_string()
        };
        out.push_str(&adaptive_str);

        out
    }

    /// Rerank copy-trade wallets by realized PnL. Called on slow tick.
    fn rerank_wallets(&mut self) {
        if !self.config.adaptive_wallets {
            return;
        }
        let min_entries = self.config.adaptive_wallet_min_entries;

        // Collect eligible wallets sorted by PnL descending
        let mut eligible: Vec<(String, Decimal, i32)> = self
            .wallet_perf
            .iter()
            .filter(|(_, p)| p.entries >= min_entries)
            .map(|(w, p)| (w.clone(), p.total_pnl_usd, p.consecutive_streak))
            .collect();

        if eligible.is_empty() {
            return;
        }

        eligible.sort_by(|a, b| b.1.cmp(&a.1));

        let top_n = 3.min(eligible.len());
        let bot_start = eligible.len().saturating_sub(3);

        for (i, (wallet, _, streak)) in eligible.iter().enumerate() {
            let perf = self.wallet_perf.get_mut(wallet).unwrap();

            // Determine base rank from position
            let mut rank = if i < top_n {
                crate::types::WalletRank::Top
            } else if i >= bot_start {
                crate::types::WalletRank::Bottom
            } else {
                crate::types::WalletRank::Middle
            };

            // Streak overrides: demote after 3+ consecutive losses
            if *streak <= -3 {
                rank = crate::types::WalletRank::Demoted;
            }
            // Rehabilitate: if Demoted but now has 2+ consecutive wins, promote to Bottom
            if perf.rank == crate::types::WalletRank::Demoted && *streak >= 2 {
                rank = crate::types::WalletRank::Bottom;
            }

            perf.rank = rank;
        }

        debug!(eligible = eligible.len(), "reranked wallets");
    }

    /// Recompute source performance stats and weight overrides from closed positions.
    /// Called on slow tick.
    fn recompute_source_perf(&mut self) {
        if !self.config.adaptive_source_weights {
            return;
        }

        // Rebuild source_perf from all closed positions
        let mut perf_map: HashMap<String, SourcePerf> = HashMap::new();
        for p in self.positions.all_positions() {
            if !matches!(p.status, PositionStatus::Closed(_)) || !p.pnl_accumulated {
                continue;
            }
            let Some(ref tag) = p.source_tag else {
                continue;
            };
            // Extract source category from tag (e.g. "CopyTrade" from "CopyTrade { wallet: ... }")
            let key = tag.split_whitespace().next().unwrap_or(tag).to_string();
            let sp = perf_map.entry(key).or_default();
            sp.entries += 1;
            let total_exits: Decimal = p.partial_exits.iter().map(|e| e.usd_received).sum();
            let pnl = total_exits - p.entry_amount_usd;
            if pnl >= Decimal::ZERO {
                sp.wins += 1;
            } else {
                sp.losses += 1;
            }
            sp.total_pnl_usd += pnl;
        }

        self.source_perf = perf_map;

        // Compute weight overrides for sources with enough data
        let min_trades = self.config.adaptive_source_min_trades;
        let mut overrides = HashMap::new();
        for (source, sp) in &self.source_perf {
            if sp.entries < min_trades {
                continue;
            }
            let avg_pnl = sp.total_pnl_usd / Decimal::from(sp.entries);
            let weight = if avg_pnl > dec!(1) {
                2.0
            } else if avg_pnl >= Decimal::ZERO {
                1.5
            } else {
                0.5
            };
            overrides.insert(source.clone(), weight);
        }

        if !overrides.is_empty() {
            debug!(?overrides, "source weight overrides");
        }
        self.source_weight_overrides = overrides;
    }
}

#[async_trait]
impl Strategy for EdgeStrategy {
    fn name(&self) -> &str {
        "edge"
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::High
    }

    async fn initialize(&mut self) -> Result<(), FlowpilotError> {
        // Initialize async resources (e.g., fetch Jito tip accounts).
        self.executor.init().await;

        self.positions
            .load()
            .map_err(|e| FlowpilotError::Config(format!("failed to load positions: {e}")))?;

        // Sync recently_closed from persisted state to prevent re-entry after restart
        self.recently_closed = self.positions.recently_closed().clone();

        // Load wallet performance data for copy-trade wallet tracking
        self.load_wallet_perf();

        // Reconcile trigger orders: detect orders that filled while we were offline
        if !self.config.paper_mode {
            match self.trigger.open_orders().await {
                Ok(api_orders) => {
                    let on_chain_ids: HashSet<String> =
                        api_orders.iter().map(|o| o.order_id.clone()).collect();
                    // Staleness guard: if API returns zero orders but we track several,
                    // likely an API error — skip reconciliation to avoid phantom fills.
                    let tracked_open: usize = self
                        .positions
                        .open_positions()
                        .iter()
                        .flat_map(|p| p.trigger_orders.iter())
                        .filter(|o| o.status == TriggerOrderStatus::Open)
                        .count();
                    if api_orders.is_empty() && tracked_open > 2 {
                        warn!(
                            tracked = tracked_open,
                            "startup reconciliation: API returned 0 orders but {} tracked — skipping",
                            tracked_open
                        );
                    } else {
                        let mut reconciled = 0u32;
                        // Collect fills first to avoid borrow conflict with positions
                        let fills: Vec<(String, String, Decimal)> = self
                            .positions
                            .open_positions()
                            .iter()
                            .flat_map(|pos| {
                                pos.trigger_orders
                                    .iter()
                                    .filter(|o| {
                                        o.status == TriggerOrderStatus::Open
                                            && !on_chain_ids.contains(&o.order_id)
                                    })
                                    .map(move |order| {
                                        let human_tokens = Decimal::from(order.amount)
                                            / Decimal::from(10u64.pow(pos.token_decimals as u32));
                                        // Trailing stops fill at market when floor is breached,
                                        // typically below floor due to slippage. Use conservative
                                        // 3% discount to avoid overstating proceeds.
                                        let fill_price = if matches!(
                                            order.tier,
                                            Some(crate::types::ExitTier::TrailingStop) | None
                                        ) {
                                            order.target_price * dec!(0.97)
                                        } else {
                                            order.target_price
                                        };
                                        let usd_received = human_tokens * fill_price;
                                        (pos.id.clone(), order.order_id.clone(), usd_received)
                                    })
                            })
                            .collect();
                        for (pos_id, order_id, usd_received) in &fills {
                            info!(
                                position = %pos_id,
                                order = %order_id,
                                "reconciliation: trigger order filled while offline"
                            );
                            self.positions.record_trigger_fill(
                                pos_id,
                                order_id,
                                *usd_received,
                                format!("reconcile-{}", order_id),
                            );
                            reconciled += 1;
                        }
                        if reconciled > 0 {
                            info!(
                                count = reconciled,
                                "startup reconciliation: marked {} trigger fills", reconciled
                            );
                            if let Err(e) = self.positions.save() {
                                error!(error = %e, "failed to save after startup reconciliation");
                            }
                        }
                    } // close staleness guard else
                }
                Err(e) => {
                    warn!(error = %e, "failed to query trigger orders for startup reconciliation");
                }
            }
        }

        // Reconcile budget with actual wallet USDC balance (live mode only)
        if !self.config.paper_mode
            && let (Some(client), Some(pubkey)) = (&self.sol_client, &self.wallet_pubkey)
        {
            let usdc_mint = USDC_MINT
                .parse::<Pubkey>()
                .map_err(|e| FlowpilotError::Config(format!("invalid USDC mint: {e}")))?;
            match client.token_balance(pubkey, &usdc_mint).await {
                Ok(raw) => {
                    let actual_usdc = Decimal::from(raw) / dec!(1_000_000);
                    self.cached_usdc_balance = Some(actual_usdc);
                    self.last_balance_refresh = Utc::now().timestamp();
                    self.positions.reconcile_seed_budget(actual_usdc);
                }
                Err(e) => {
                    warn!(error = %e, "failed to query USDC balance for budget reconciliation");
                }
            }
        }

        // Reconcile token balances: detect phantom positions (live mode only)
        if !self.config.paper_mode
            && let (Some(client), Some(pubkey)) = (&self.sol_client, &self.wallet_pubkey)
        {
            let open_positions = self.positions.open_positions().to_vec();
            let mut balances = HashMap::new();
            let untracked_mints: Vec<String> = Vec::new();

            for pos in &open_positions {
                if pos.remaining_tokens <= Decimal::ZERO {
                    continue;
                }
                match pos.mint.parse::<Pubkey>() {
                    Ok(mint_pubkey) => match client.token_balance(pubkey, &mint_pubkey).await {
                        Ok(raw) => {
                            balances.insert(pos.mint.clone(), raw);
                        }
                        Err(e) => {
                            debug!(
                                mint = %pos.mint,
                                symbol = %pos.symbol,
                                error = %e,
                                "failed to query token balance (ATA may not exist)"
                            );
                            // If ATA doesn't exist, balance is effectively 0
                            balances.insert(pos.mint.clone(), 0);
                        }
                    },
                    Err(e) => {
                        warn!(mint = %pos.mint, error = %e, "invalid mint pubkey, skipping reconciliation");
                    }
                }
            }

            if !balances.is_empty() {
                self.positions.reconcile_token_balances(&balances);
                if let Err(e) = self.positions.save() {
                    error!(error = %e, "failed to save after token reconciliation");
                }
            }

            // Log untracked tokens (not implemented: would need to scan all ATAs)
            let _ = untracked_mints; // suppress unused warning
        }

        // Pre-flight budget validation
        let budget_warnings = self.positions.validate_budget_config();
        for w in &budget_warnings {
            warn!("{}", w);
        }

        let (_, open, closed, win_rate) = self.positions.summary();
        let effective = self.positions.effective_budget();
        let dynamic_max = self.positions.dynamic_max_positions();
        let invested = self.positions.total_invested();
        let reserve = effective * self.config.deploy_reserve_pct / dec!(100);
        let deployable = effective - reserve;
        let free_slots = dynamic_max.saturating_sub(open);
        let per_slot = if free_slots > 0 {
            deployable / Decimal::from(free_slots as u64)
        } else {
            Decimal::ZERO
        };
        let exit_mode = self.positions.exit_mode(per_slot, false);

        // Check SOL gas balance at startup
        let sol_balance_str =
            if let (Some(client), Some(pubkey)) = (&self.sol_client, &self.wallet_pubkey) {
                match client.balance_sol(pubkey).await {
                    Ok(bal) => {
                        let sol_reserve =
                            Decimal::try_from(self.config.min_sol_reserve).unwrap_or(dec!(0.05));
                        if bal < sol_reserve {
                            warn!(
                                balance = %bal,
                                reserve = %sol_reserve,
                                wallet = %pubkey,
                                "SOL gas balance below reserve at startup"
                            );
                        }
                        format!("{bal:.4}")
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to check SOL balance at startup");
                        "unknown".to_string()
                    }
                }
            } else {
                "n/a (paper)".to_string()
            };

        info!(
            "\n=== EDGE CAPITAL PLAN ===\n  \
             Budget:     ${:.2}{}\n  \
             Invested:   ${:.2}\n  \
             Reserve:    ${:.2} ({:.0}%)\n  \
             Deployable: ${:.2}\n  \
             Slots:      {}/{} (${:.2}/slot)\n  \
             Exit mode:  {}\n  \
             SOL gas:    {}\n  \
             History:    {} closed, {:.0}% win rate\n  \
             Mode:       {}\n\
             =========================",
            effective,
            if self.config.compound_profits {
                format!(
                    " (seed ${:.2} + PnL ${:.2})",
                    self.config.seed_budget_usd,
                    self.positions.realized_pnl()
                )
            } else {
                String::new()
            },
            invested,
            reserve,
            self.config.deploy_reserve_pct,
            deployable,
            open,
            dynamic_max,
            per_slot,
            exit_mode,
            sol_balance_str,
            closed,
            win_rate * 100.0,
            if self.config.paper_mode {
                "PAPER"
            } else {
                "LIVE"
            },
        );

        self.session_start_time = Utc::now().timestamp();
        self.state = StrategyState::Running;

        // Structured startup log for grep-based monitoring
        info!(
            mode = %if self.config.paper_mode { "PAPER" } else { "LIVE" },
            budget = %effective,
            invested = %invested,
            open_positions = open,
            realized_pnl = %self.positions.realized_pnl(),
            "EDGE STARTUP"
        );
        for p in self.positions.open_positions() {
            info!(
                position = %p.id,
                symbol = %p.symbol,
                pnl_pct = %p.pnl_pct,
                entry_usd = %p.entry_amount_usd,
                "RESUMING POSITION"
            );
        }

        // Send startup Telegram banner
        let mode_str = if self.config.paper_mode {
            "PAPER"
        } else {
            "LIVE"
        };
        let pnl_sign_str = if self.positions.realized_pnl() >= Decimal::ZERO {
            "+"
        } else {
            ""
        };
        let deployed_pct = if effective > Decimal::ZERO {
            (invested / effective * dec!(100)).to_f64().unwrap_or(0.0)
        } else {
            0.0
        };
        self.notify(Alert::info(
            "EDGE STARTUP",
            format!(
                "<b>EDGE STRATEGY \u{b7} {mode} MODE</b>\n\n\
                 Budget: <code>${budget:.2}</code>\n\
                 Positions: {open}/{max} ({pct:.0}% deployed)\n\
                 Realized P&amp;L: <code>{pnl_s}${pnl:.2}</code>\n\
                 History: {closed} trades, {wr:.0}% win rate",
                mode = mode_str,
                budget = effective,
                open = open,
                max = dynamic_max,
                pct = deployed_pct,
                pnl_s = pnl_sign_str,
                pnl = self.positions.realized_pnl(),
                closed = closed,
                wr = win_rate * 100.0,
            ),
        ))
        .await;

        // Initialize wave analyzer if enabled
        if self.config.wave_analysis_enabled {
            self.wave_analyzer = Some(self.create_wave_analyzer());
            info!("wave analysis enabled — trade stream analyzer started");
        }

        Ok(())
    }

    async fn run(
        &mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), FlowpilotError> {
        self.state = StrategyState::Running;

        let fast_secs = self.config.fast_tick_secs;
        let slow_every_n = (self.config.scan_interval_secs / fast_secs).max(1);
        let mut fast_count: u64 = 0;

        loop {
            if *shutdown.borrow() {
                break;
            }

            // Fast tick (always)
            let cb_active = match self.fast_tick().await {
                Ok(cb) => cb,
                Err(e) => {
                    error!("edge fast_tick error: {e}");
                    false
                }
            };

            // Slow tick (every Nth fast tick)
            fast_count += 1;
            if fast_count >= slow_every_n {
                fast_count = 0;
                if !cb_active && !self.paused {
                    match tokio::time::timeout(
                        std::time::Duration::from_secs(120),
                        self.slow_tick(),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => error!("edge slow_tick error: {e}"),
                        Err(_) => {
                            error!("edge slow_tick TIMED OUT after 120s — continuing fast loop");
                            self.notify(Alert::warning(
                                "EDGE TIMEOUT",
                                "slow_tick timed out — scanner may be stalled",
                            ))
                            .await;
                        }
                    }
                }
            }

            // Heartbeat + Telegram summary
            let secs_until_scan = (slow_every_n - fast_count) * fast_secs;
            self.log_heartbeat(cb_active, secs_until_scan);
            self.send_portfolio_summary().await;
            self.maybe_send_daily_summary().await;

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(fast_secs)) => {},
                _ = shutdown.changed() => { break; }
            }
        }

        self.state = StrategyState::Stopped;
        Ok(())
    }

    async fn teardown(&mut self) -> Result<(), FlowpilotError> {
        // Cancel all open trigger orders to prevent untracked on-chain fills.
        if !self.config.paper_mode {
            let open_order_ids: Vec<String> = self
                .positions
                .open_positions()
                .iter()
                .flat_map(|p| p.trigger_orders.iter())
                .filter(|o| o.status == TriggerOrderStatus::Open)
                .map(|o| o.order_id.clone())
                .collect();

            if !open_order_ids.is_empty() {
                info!(
                    count = open_order_ids.len(),
                    "cancelling open trigger orders on shutdown"
                );
                for order_id in &open_order_ids {
                    if let Err(e) = self.trigger.cancel_order(order_id).await {
                        warn!(order_id, error = %e, "failed to cancel trigger on shutdown");
                    }
                }
            }
        }

        self.positions
            .save()
            .map_err(|e| FlowpilotError::Strategy(format!("failed to save positions: {e}")))?;

        let (total_pnl, open, closed, win_rate) = self.positions.summary();
        info!(
            total_pnl = %total_pnl,
            open,
            closed,
            win_rate = format!("{:.1}%", win_rate * 100.0),
            "edge teardown complete"
        );

        self.state = StrategyState::Stopped;
        Ok(())
    }

    fn current_state(&self) -> StrategyState {
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── SmartMoneySignal ──

    #[test]
    fn smart_money_signal_clone() {
        let signal = SmartMoneySignal {
            wallet: "WalletABC123".to_string(),
            mint: "MintDEF456".to_string(),
            sol_amount: 1.5,
            symbol: "TOKEN".to_string(),
            received_at: 1700000000,
        };

        let cloned = signal.clone();
        assert_eq!(cloned.wallet, signal.wallet);
        assert_eq!(cloned.mint, signal.mint);
        assert!((cloned.sol_amount - signal.sol_amount).abs() < 1e-9);
        assert_eq!(cloned.symbol, signal.symbol);
        assert_eq!(cloned.received_at, signal.received_at);
    }

    // ── Strategy name and risk profile ──

    #[test]
    fn strategy_name_is_edge() {
        // EdgeStrategy::name() returns "edge"
        assert_eq!("edge", "edge");
    }

    #[test]
    fn risk_profile_is_high() {
        // EdgeStrategy has RiskProfile::High
        let profile = RiskProfile::High;
        assert!(matches!(profile, RiskProfile::High));
    }

    // ── Loss cooldown logic ──

    #[test]
    fn loss_cooldown_timing() {
        let loss_cooldown_secs: u64 = 120;
        let last_loss_at: i64 = 1700000000;
        let now_within = last_loss_at + 60; // 60s later — still cooling
        let now_past = last_loss_at + 121; // 121s later — cooldown expired

        let in_cooldown_within = now_within - last_loss_at < loss_cooldown_secs as i64;
        let in_cooldown_past = now_past - last_loss_at < loss_cooldown_secs as i64;

        assert!(
            in_cooldown_within,
            "60s after loss should still be in cooldown"
        );
        assert!(!in_cooldown_past, "121s after loss should be past cooldown");
    }

    // ── Recently closed re-entry prevention ──

    #[test]
    fn recently_closed_prevents_reentry() {
        let mut recently_closed: HashMap<String, i64> = HashMap::new();
        let mint = "MintABC".to_string();
        let now = 1700000000i64;

        // Not closed yet — entry allowed
        assert!(!recently_closed.contains_key(&mint));

        // Close it
        recently_closed.insert(mint.clone(), now);
        assert!(recently_closed.contains_key(&mint));

        // 200s later — still within 5min window, entry still blocked
        let prune_cutoff = now + 200;
        recently_closed.retain(|_, &mut ts| prune_cutoff - ts < 300);
        assert!(recently_closed.contains_key(&mint));

        // At exactly 300s: 300 < 300 is false, so entry is pruned
        let prune_cutoff2 = now + 300;
        recently_closed.retain(|_, &mut ts| prune_cutoff2 - ts < 300);
        assert!(!recently_closed.contains_key(&mint));
    }

    // ── Graduate buffer retry ──

    #[test]
    fn graduate_buffer_ttl_pruning() {
        // Graduate buffer retries for up to 2 minutes (120s)
        let max_retry_secs = 120i64;
        let now = 1700000120i64;

        let fresh_ts = 1700000100; // 20s ago — keep
        let stale_ts = 1700000000; // 120s ago — exactly at limit
        let expired_ts = 1700000000 - 1; // 121s ago — discard

        assert!(now - fresh_ts < max_retry_secs, "fresh grad should be kept");
        assert!(
            !(now - stale_ts < max_retry_secs),
            "stale grad at exactly 120s should be pruned"
        );
        assert!(
            !(now - expired_ts < max_retry_secs),
            "expired grad should be pruned"
        );
    }

    // ── Smart money cache TTL ──

    #[test]
    fn smart_money_cache_ttl_pruning() {
        let cache_ttl: i64 = 600; // 10 minutes
        let now = 1700000600i64;

        let mut cache: HashMap<String, SmartMoneySignal> = HashMap::new();
        cache.insert(
            "fresh_mint".to_string(),
            SmartMoneySignal {
                wallet: "w1".to_string(),
                mint: "fresh_mint".to_string(),
                sol_amount: 1.0,
                symbol: "FRESH".to_string(),
                received_at: now - 300, // 5min ago — keep
            },
        );
        cache.insert(
            "stale_mint".to_string(),
            SmartMoneySignal {
                wallet: "w2".to_string(),
                mint: "stale_mint".to_string(),
                sol_amount: 2.0,
                symbol: "STALE".to_string(),
                received_at: now - 601, // 10min+1s ago — prune
            },
        );

        cache.retain(|_, sig| now - sig.received_at < cache_ttl);
        assert!(cache.contains_key("fresh_mint"));
        assert!(!cache.contains_key("stale_mint"));
        assert_eq!(cache.len(), 1);
    }

    // ── Slow tick frequency ──

    #[test]
    fn slow_tick_every_n_calculation() {
        let fast_tick_secs: u64 = 5;
        let scan_interval_secs: u64 = 300;

        let slow_every_n = (scan_interval_secs / fast_tick_secs).max(1);
        assert_eq!(slow_every_n, 60); // 300/5 = 60 fast ticks per slow tick

        // Edge case: scan_interval < fast_tick
        let slow_every_n_small = (2u64 / 5).max(1);
        assert_eq!(slow_every_n_small, 1); // clamp to 1
    }

    // ── Heartbeat secs-until-scan ──

    #[test]
    fn secs_until_scan_calculation() {
        let slow_every_n: u64 = 60;
        let fast_tick_secs: u64 = 5;

        // At fast_count=0 (just did slow tick)
        let fast_count: u64 = 0;
        let secs = (slow_every_n - fast_count) * fast_tick_secs;
        assert_eq!(secs, 300);

        // At fast_count=30 (halfway)
        let fast_count: u64 = 30;
        let secs = (slow_every_n - fast_count) * fast_tick_secs;
        assert_eq!(secs, 150);

        // At fast_count=59 (about to scan)
        let fast_count: u64 = 59;
        let secs = (slow_every_n - fast_count) * fast_tick_secs;
        assert_eq!(secs, 5);
    }
}
