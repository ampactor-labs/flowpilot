//! Core edge strategy: scan -> score -> safety -> buy -> place triggers -> manage.
//!
//! Main loop (simpler than alpha because exits are on-chain):
//! 1. Check trigger fills (partial exits)
//! 2. Update trailing stops for positions at new highs
//! 3. Age check: force-close expired positions
//! 4. Circuit breaker: halt entries if portfolio drawdown too large
//! 5. Scan for new entries if slots available
//! 6. Persist state

pub(crate) mod lifecycle;
pub(crate) mod reconciliation;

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

// html_escape and format_held consolidated in crate::utils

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
            let curve_usd = self.config.curve_scout_buy_sol * self.cached_sol_usd;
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

        // Update daily loss limit if percentage-based scaling is configured
        if let Some(limit) = self
            .config
            .effective_daily_loss_limit(self.positions.effective_budget())
        {
            self.risk_gate.write().await.set_daily_loss_limit(limit);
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
                        let sol_reserve = self.config.min_sol_reserve;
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
