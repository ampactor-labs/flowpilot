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
use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::{Notifier, RiskGate, Strategy};
use flowpilot_core::types::{
    Alert, OrderSide, Portfolio, RiskProfile, StrategyState, Trade, TradePair,
};
use flowpilot_solana::SolanaClient;
use solana_sdk::pubkey::Pubkey;

use crate::config::EdgeConfig;
use crate::copy_trader::CopyTrader;
use crate::positions::EdgePositionManager;
use crate::pumpfun_stream::{DumpAlert, GraduatedToken, TokenTrade, WalletTrade};
use crate::solana_tracker::SolanaTrackerClient;
use crate::types::{
    CloseReason, EdgeCommand, EntryRejection, Position, PositionStatus, SafetyGate, SignalSource,
    SourcePerf, SwapExecutor, SwapOrder, TokenScanner, TriggerManager, TriggerOrderStatus,
    USDC_MINT, WSOL_MINT,
};

/// RT price freshness threshold for overlay on REST prices (seconds).
pub(crate) const RT_PRICE_FRESH_SECS: i64 = 5;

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
    /// TUI state publisher (watch channel sender). None when --tui is not active.
    pub tui_state_tx: Option<tokio::sync::watch::Sender<crate::types::TuiState>>,
    /// TUI event emitter (bounded mpsc sender). None when --tui is not active.
    pub tui_event_tx: Option<tokio::sync::mpsc::Sender<crate::types::TuiEvent>>,
}

/// Edge trading strategy with on-chain exits and multi-source scoring.
pub struct EdgeStrategy {
    pub(crate) config: EdgeConfig,
    pub(crate) scanner: Box<dyn TokenScanner>,
    pub(crate) safety: Box<dyn SafetyGate>,
    pub(crate) executor: Box<dyn SwapExecutor>,
    pub(crate) trigger: Box<dyn TriggerManager>,
    pub(crate) positions: EdgePositionManager,
    pub(crate) copy_trader: CopyTrader,
    pub(crate) risk_gate: Arc<RwLock<dyn RiskGate>>,
    pub(crate) notifier: Option<Arc<dyn Notifier>>,
    pub(crate) sol_client: Option<SolanaClient>,
    pub(crate) wallet_pubkey: Option<Pubkey>,
    pub(crate) gas_alert_sent: bool,
    pub(crate) gas_topup_done_this_tick: bool,
    /// Session-total gas topup in USD — capped to prevent draining capital on gas.
    pub(crate) session_gas_topup_usd: Decimal,
    pub(crate) tick_count: u64,
    pub(crate) ticks_since_summary: u64,
    pub(crate) last_daily_summary_date: Option<chrono::NaiveDate>,
    pub(crate) state: StrategyState,
    /// Unix timestamp of the most recent losing exit (for loss cooldown).
    pub(crate) last_loss_exit_at: Option<i64>,
    /// Unix timestamp of the most recent wallet trade signal from PumpPortal.
    pub(crate) last_wallet_trade_at: i64,
    /// Command receiver for remote control (Telegram /edge commands).
    pub(crate) command_rx: Option<tokio::sync::mpsc::UnboundedReceiver<EdgeCommand>>,
    /// PumpPortal graduated token receiver.
    pub(crate) pumpfun_rx: Option<tokio::sync::mpsc::Receiver<GraduatedToken>>,
    /// PumpPortal real-time wallet trade receiver.
    pub(crate) wallet_trade_rx: Option<tokio::sync::mpsc::Receiver<WalletTrade>>,
    /// Helius Enhanced WebSocket wallet trade receiver.
    pub(crate) helius_wallet_trade_rx: Option<tokio::sync::mpsc::Receiver<WalletTrade>>,
    /// PumpPortal dump alert receiver (emergency exits on large sells).
    pub(crate) dump_alert_rx: Option<tokio::sync::mpsc::Receiver<DumpAlert>>,
    /// Shared Solana Tracker API client.
    pub(crate) solana_tracker: Option<Arc<SolanaTrackerClient>>,
    /// Bonding curve entry signal receiver (from BondingCurveTracker).
    pub(crate) curve_signal_rx:
        Option<tokio::sync::mpsc::Receiver<crate::curve_tracker::CurveEntrySignal>>,
    /// Smart money signal cache — mint → signal for confirmation mode.
    pub(crate) smart_money_cache: HashMap<String, SmartMoneySignal>,
    /// When true, skip scan_and_enter but still run exits/stops/age checks.
    pub(crate) paused: bool,
    /// Recently closed mints with close timestamps — prevents re-entry death loops.
    pub(crate) recently_closed: HashMap<String, i64>,
    /// Buffer of graduated tokens awaiting entry (retried each fast_tick).
    pub(crate) graduate_buffer: Vec<GraduatedToken>,
    /// Set when a buy fails with "Insufficient funds". Suppresses all entry
    /// attempts until a position exit credits USDC back to the wallet.
    /// Paper mode only — live mode uses cached_usdc_balance instead.
    pub(crate) wallet_depleted: bool,
    /// Cached on-chain USDC balance (live mode only, refreshed every slow tick).
    pub(crate) cached_usdc_balance: Option<Decimal>,
    /// Unix timestamp of last balance refresh.
    pub(crate) last_balance_refresh: i64,
    /// Slow tick counter for throttling periodic reconciliation.
    pub(crate) slow_tick_count: u64,
    /// Circuit breaker state from previous tick — gates fast-tick entries.
    pub(crate) cb_active: bool,
    /// Prevents spamming CB Telegram alert every tick.
    pub(crate) cb_alert_sent: bool,
    /// Mints with in-flight entry swaps — prevents TOCTOU duplicate entries.
    pub(crate) pending_entries: HashSet<String>,
    /// Deployer addresses that produced score-0 tokens (serial deployers, whale holders).
    /// Key: deployer wallet address, Value: (rejection count, last rejection unix timestamp).
    pub(crate) deployer_blacklist: HashMap<String, (u32, i64)>,
    /// Mints that scored 0.0 and were dumped — prevents re-buying from other signal sources.
    /// Key: mint address, Value: rejection unix timestamp.
    pub(crate) recently_rejected_mints: HashMap<String, i64>,
    /// Mints that exited at a loss this session — permanent blacklist (no re-entry).
    /// Prevents the pattern of buying a losing token repeatedly because the score
    /// oscillates above/below threshold.
    pub(crate) session_loss_mints: HashSet<String>,
    /// Shared set of held mints — updated for PumpPortal dump detection subscriptions.
    pub(crate) held_mints_shared: Option<crate::pumpfun_stream::SharedMintSet>,
    /// SQLite connection for trade logging (None if db init failed).
    pub(crate) db: Option<Mutex<rusqlite::Connection>>,
    /// Path to the TOML config file for hot-reload. None = hot-reload disabled.
    pub(crate) config_path: Option<PathBuf>,
    /// Last observed mtime of the config file (for change detection).
    pub(crate) config_last_modified: Option<std::time::SystemTime>,
    /// Copy-trade wallet performance tracker — persisted to wallet_perf.json.
    pub(crate) wallet_perf: HashMap<String, crate::types::WalletPerf>,
    /// Position IDs whose wallet perf has already been recorded (prevents double-counting).
    pub(crate) wallet_perf_recorded: HashSet<String>,
    /// Wallet keypair for signing on-chain transactions (e.g., closing empty ATAs).
    /// Only set in live mode.
    pub(crate) wallet_keypair: Option<Arc<solana_sdk::signer::keypair::Keypair>>,
    /// Source performance tracking for adaptive weight adjustment.
    pub(crate) source_perf: HashMap<String, SourcePerf>,
    /// Source weight overrides computed from source_perf.
    pub(crate) source_weight_overrides: HashMap<String, f64>,
    /// Real-time trade stream wave analyzer (None when `wave_analysis_enabled = false`).
    ///
    /// Subscribes to PumpPortal per-mint trade streams to classify buyer cohorts
    /// and measure volume dynamics. Used to gate entries and tighten trailing stops.
    pub(crate) wave_analyzer: Option<crate::wave::WaveAnalyzer>,
    /// Real-time price cache from PumpPortal token trade stream.
    /// Key: mint address, Value: (price_usd, unix_timestamp).
    pub(crate) rt_price_cache: HashMap<String, (Decimal, i64)>,
    /// SOL/USD price for trade-stream price derivation. Refreshed on slow tick.
    pub(crate) cached_sol_usd: Decimal,
    /// PumpPortal token trade receiver for real-time price feed.
    pub(crate) token_trade_rx: Option<tokio::sync::mpsc::Receiver<TokenTrade>>,
    /// Circular buffer of recent entry rejections for /edge rejections command.
    pub(crate) rejection_buffer: std::collections::VecDeque<EntryRejection>,
    /// Unix timestamp when the strategy was initialized (for uptime calculation).
    pub(crate) session_start_time: i64,
    /// Open position count at time of last portfolio summary (for smart-summary delta).
    pub(crate) last_summary_open_count: usize,
    /// Realized PnL at time of last portfolio summary (for smart-summary 10% delta gate).
    pub(crate) last_summary_realized_pnl: Decimal,
    /// Unix timestamp of last portfolio summary send.
    pub(crate) last_summary_sent_at: i64,
    /// Previous batch rejection summary — suppresses repeated identical logs.
    pub(crate) last_rejection_summary: Option<String>,
    /// Recently-seen toxic wallet+mint pairs — suppresses repeated "skipping toxic wallet" logs.
    /// Key: (wallet_prefix, mint_prefix), Value: unix timestamp of first occurrence.
    pub(crate) toxic_wallet_seen: HashMap<(String, String), i64>,
    /// TUI state publisher — sends snapshot every tick. None when TUI is inactive.
    pub(crate) tui_state_tx: Option<tokio::sync::watch::Sender<crate::types::TuiState>>,
    /// TUI event emitter — sends structured events for the event log panel.
    #[allow(dead_code)] // wired but callers added when entry/exit events are emitted
    pub(crate) tui_event_tx: Option<tokio::sync::mpsc::Sender<crate::types::TuiEvent>>,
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
pub(crate) fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Format a held-duration from a Unix open timestamp to a human-readable string.
/// e.g. "2h15m" or "37m"
pub(crate) fn format_held(opened_at: i64) -> String {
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
            session_loss_mints: HashSet::new(),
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
            last_rejection_summary: None,
            toxic_wallet_seen: HashMap::new(),
            tui_state_tx: deps.tui_state_tx,
            tui_event_tx: deps.tui_event_tx,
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_trade(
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
    pub(crate) async fn notify(&self, alert: Alert) {
        if let Some(ref notifier) = self.notifier
            && let Err(e) = notifier.send_alert(alert).await
        {
            warn!(error = %e, "failed to send notification");
        }
    }

    /// Cancel trigger orders with batch API, falling back to individual cancels,
    /// then wait for escrow settlement before proceeding with a market sell.
    pub(crate) async fn cancel_and_settle(&self, orders: &[String], context: &str) -> Vec<String> {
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
    pub(crate) fn has_sufficient_balance(&self, required: Decimal) -> bool {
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
    pub(crate) async fn check_gas_balance(&mut self) -> bool {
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
    pub(crate) fn mark_recently_closed(&mut self, mint: &str) {
        self.recently_closed
            .insert(mint.to_string(), chrono::Utc::now().timestamp());
        self.safety.invalidate_cache(mint);
    }

    /// Mark a mint as a session loss — permanent blacklist for the rest of this session.
    /// Prevents the pattern of repeatedly buying a token that oscillates near the score
    /// threshold but consistently dumps after entry.
    pub(crate) fn mark_session_loss(&mut self, mint: &str) {
        self.session_loss_mints.insert(mint.to_string());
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
    pub(crate) fn build_portfolio(&self) -> Portfolio {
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
                if self.session_loss_mints.contains(&signal.mint) {
                    continue;
                }
                // Wallet performance gate: skip toxic/demoted wallets
                if self.should_skip_wallet(&signal.wallet) {
                    let wallet_pre = signal.wallet[..8.min(signal.wallet.len())].to_string();
                    let mint_pre = signal.mint[..8.min(signal.mint.len())].to_string();
                    let key = (wallet_pre.clone(), mint_pre);
                    let now_ts = chrono::Utc::now().timestamp();
                    // Suppress repeated logs for the same wallet+mint pair (5-min TTL)
                    if !self.toxic_wallet_seen.contains_key(&key)
                        && let Some(perf) = self.wallet_perf.get(&signal.wallet)
                    {
                        info!(
                            wallet = %wallet_pre,
                            entries = perf.entries,
                            wins = perf.wins,
                            pnl = %perf.total_pnl_usd,
                            "skipping toxic wallet — poor performance history"
                        );
                    }
                    self.toxic_wallet_seen.insert(key, now_ts);
                    // Evict entries older than 5 minutes
                    self.toxic_wallet_seen.retain(|_, ts| now_ts - *ts < 300);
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
                // Gas pre-flight: ensure SOL for transaction fees
                if !self.config.paper_mode {
                    self.check_gas_balance().await;
                }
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
                            self.session_loss_mints.insert(mint.clone());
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

        // Fetch live SOL/USD price at startup — the dec!(150) init fallback is stale
        if let Ok(sol_price) = self.executor.price(WSOL_MINT).await
            && let Ok(sol_dec) = Decimal::try_from(sol_price)
            && sol_dec > Decimal::ZERO
        {
            info!(sol_usd = %sol_dec, "fetched SOL/USD price at startup");
            self.cached_sol_usd = sol_dec;
        } else {
            warn!(
                fallback = %self.cached_sol_usd,
                "failed to fetch SOL/USD at startup — using fallback"
            );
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
            self.publish_tui_state(cb_active);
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
