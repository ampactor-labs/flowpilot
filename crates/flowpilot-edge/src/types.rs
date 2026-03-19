//! Core types and traits for the edge trading strategy.

#[cfg(test)]
use mockall::automock;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::sync::oneshot;

pub use flowpilot_solana::{USDC_MINT, WSOL_MINT};

// ── Signal types ──

/// A token discovered by the multi-source scanner as a potential trade candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeCandidate {
    /// Token mint address (base58).
    pub mint: String,
    /// Token symbol (e.g., "JUP").
    pub symbol: String,
    /// Token name.
    pub name: String,
    /// Current price in USD.
    pub price_usd: f64,
    /// 5-minute price change percentage.
    pub price_change_5m: f64,
    /// 1-hour price change percentage.
    pub price_change_1h: f64,
    /// 24-hour price change percentage.
    pub price_change_24h: f64,
    /// 24-hour trading volume in USD.
    pub volume_24h: f64,
    /// Total liquidity in USD.
    pub liquidity_usd: f64,
    /// Market cap / FDV.
    pub market_cap: Option<f64>,
    /// Jupiter organic score (0-100). Higher = more organic activity.
    pub organic_score: Option<f64>,
    /// Number of token holders.
    pub holder_count: Option<u64>,
    /// Whether mint authority is disabled (from Jupiter audit).
    pub audit_mint_disabled: Option<bool>,
    /// Whether freeze authority is disabled (from Jupiter audit).
    pub audit_freeze_disabled: Option<bool>,
    /// Which data source discovered this token.
    pub source: SignalSource,
    /// Multi-factor signal score computed by the scorer (0.0 - 1.0).
    pub signal_score: f64,
    /// Unix timestamp when discovered.
    pub discovered_at: i64,
    /// Token decimals (most SPL tokens = 9, USDC = 6).
    #[serde(default = "default_nine")]
    pub decimals: u8,
    /// Buy volume / total volume ratio for 1h period (0.0–1.0). >0.5 = net buying.
    #[serde(default)]
    pub buy_pressure_1h: Option<f64>,
    /// Unix timestamp when token was created on-chain (from Solana Tracker).
    #[serde(default)]
    pub creation_timestamp: Option<i64>,
}

/// Data source that surfaced a token candidate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum SignalSource {
    /// Smart-money wallet copy trade (highest priority).
    CopyTrade {
        /// Wallet address being copied.
        wallet: String,
        /// Human-readable label for the wallet.
        wallet_label: String,
    },
    /// Jupiter Token API v2 — highest organic score.
    JupiterOrganicScore,
    /// Deprecated: no longer fetched by scanner. Kept for JSON backward compat.
    JupiterTrending,
    /// DexScreener — tokens with active boosts.
    DexScreenerBoosted,
    /// DexScreener — freshly listed tokens (pump.fun graduates).
    DexScreenerNewListing,
    /// PumpPortal WebSocket — token just graduated from bonding curve (real-time).
    PumpFunGraduated,
    /// Jupiter Token API v2 — most traded by volume.
    JupiterTopTraded,
    /// Jupiter Token API v2 — recently listed tokens.
    JupiterRecent,
    /// PumpPortal bonding curve — pre-graduation entry via velocity detection.
    BondingCurveEntry,
    /// Solana Tracker graduating endpoint — token approaching graduation.
    Graduating,
}

impl SignalSource {
    /// Return a stable string key for this source (used for adaptive weight bucketing).
    pub fn source_key(&self) -> &'static str {
        match self {
            Self::CopyTrade { .. } => "CopyTrade",
            Self::JupiterOrganicScore => "JupiterOrganicScore",
            Self::JupiterTrending => "JupiterTrending",
            Self::DexScreenerBoosted => "DexScreenerBoosted",
            Self::DexScreenerNewListing => "DexScreenerNewListing",
            Self::PumpFunGraduated => "PumpFunGraduated",
            Self::JupiterTopTraded => "JupiterTopTraded",
            Self::JupiterRecent => "JupiterRecent",
            Self::BondingCurveEntry => "BondingCurveEntry",
            Self::Graduating => "Graduating",
        }
    }
}

// ── Safety types ──

/// Result of the safety gate check (Shield + Audit).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyResult {
    /// Token mint address.
    pub mint: String,
    /// Risk score 0-100 (lower is safer). Reserved for future RugCheck integration.
    pub risk_score: u32,
    /// Warnings from Jupiter Shield.
    pub shield_warnings: Vec<String>,
    /// Whether the token can be sold (honeypot check).
    pub can_sell: Option<bool>,
    /// Whether the token has liquidity.
    pub has_liquidity: bool,
    /// Whether both mint and freeze authorities are renounced.
    pub authorities_renounced: bool,
    /// Composite safety decision (all gates must pass).
    pub is_safe: bool,
    /// Data confidence level.
    pub data_confidence: Option<String>,
    /// Token age in hours (if known).
    #[serde(default)]
    pub token_age_hours: Option<f64>,
    /// Unix timestamp of the check.
    pub checked_at: i64,
    /// Which safety layers rejected this token. Empty when is_safe=true.
    /// Values: "Shield", "Audit", "RugCheck", "Bundler", "Age(Xh<Yh)"
    #[serde(default)]
    pub rejected_by: Vec<String>,
}

fn default_nine() -> u8 {
    9
}

/// Detect Token2022 tokens. Pump.fun's create_v2 uses Token2022 program.
/// These tokens have mints ending in "pump" from the bonding curve.
/// Token2022 tokens MUST NOT use Jupiter Trigger orders (escrow incompatibility).
pub fn is_token2022(mint: &str) -> bool {
    mint.ends_with("pump")
}

/// Detect token decimals from mint address.
/// Pump.fun tokens (Token2022) use 6 decimals; standard SPL tokens use 9.
pub fn detect_token_decimals(mint: &str) -> u8 {
    if is_token2022(mint) { 6 } else { 9 }
}

pub use flowpilot_solana::swap::{SwapOrder, SwapResult};

/// Result of a bonding curve swap via PumpPortal trade-local API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BondingCurveSwapResult {
    /// Transaction signature.
    pub signature: String,
    /// Token mint address.
    pub mint: String,
    /// "buy" or "sell".
    pub action: String,
    /// SOL amount involved.
    pub sol_amount: f64,
    /// Token amount received/sent (raw units).
    pub token_amount: u64,
    /// Whether this was a paper trade.
    pub is_paper: bool,
}

// ── Trigger order types ──

/// A Jupiter Trigger API limit order (on-chain, executed by keepers).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriggerOrder {
    /// Unique order ID from Jupiter Trigger API.
    pub order_id: String,
    /// Token mint this order operates on.
    pub mint: String,
    /// Buy or Sell.
    pub side: OrderSide,
    /// Token amount for this order (raw units).
    pub amount: u64,
    /// Target price in USD at which this order should execute.
    pub target_price: Decimal,
    /// Current order status.
    pub status: TriggerOrderStatus,
    /// Which take-profit tier this order belongs to (if any).
    pub tier: Option<ExitTier>,
    /// Unix timestamp when created.
    pub created_at: i64,
}

pub use flowpilot_core::types::OrderSide;

/// Status of a trigger order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum TriggerOrderStatus {
    /// Order is active on-chain.
    Open,
    /// Order has been executed by keepers.
    Filled,
    /// Order was cancelled.
    Cancelled,
}

/// Exit tier label for graduated take-profit orders.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ExitTier {
    /// Sell 33% at +50%.
    TakeProfit1,
    /// Sell 50% of remainder at +100%.
    TakeProfit2,
    /// Sell all remaining at +200%.
    TakeProfit3,
    /// Dynamic trailing stop-loss.
    TrailingStop,
    /// Market sell (hard stop, stagnation, age expire, software trail, force-close).
    MarketSell,
}

// ── Position types ──

/// Parameters for opening a new edge position.
pub struct NewPosition {
    /// Token mint address.
    pub mint: String,
    /// Token ticker symbol.
    pub symbol: String,
    /// Entry price in USD.
    pub entry_price: Decimal,
    /// USD amount invested.
    pub invested_usd: Decimal,
    /// Token amount in decimal units (not raw lamports).
    pub token_amount: Decimal,
    /// Initial trigger orders (TP tiers + trailing stop).
    pub trigger_orders: Vec<TriggerOrder>,
    /// Token decimal places (e.g., 9 for most SPL tokens).
    pub token_decimals: u8,
    /// Signal source that originated this position (for slot reservation logic).
    pub source_tag: Option<String>,
    /// Multi-factor signal score at entry time (0.0–1.0). None for manual entries.
    pub signal_score: Option<f64>,
}

/// A tracked trading position with graduated exit orders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Position {
    /// Unique position ID.
    pub id: String,
    /// Token mint address.
    pub mint: String,
    /// Token symbol.
    pub symbol: String,
    /// Price at entry in USD.
    pub entry_price: Decimal,
    /// USD amount invested.
    pub entry_amount_usd: Decimal,
    /// Total tokens received at entry.
    pub token_amount: Decimal,
    /// Tokens still held (decreases with partial exits).
    pub remaining_tokens: Decimal,
    /// Token decimals for raw unit conversion (most SPL = 9, USDC = 6).
    #[serde(default = "default_nine")]
    pub token_decimals: u8,
    /// Current price in USD.
    pub current_price: Decimal,
    /// Highest price seen since entry.
    pub highest_price: Decimal,
    /// Current P&L percentage.
    pub pnl_pct: Decimal,
    /// On-chain trigger orders (TP1, TP2, TP3, trailing stop).
    pub trigger_orders: Vec<TriggerOrder>,
    /// Completed partial exits.
    pub partial_exits: Vec<PartialExit>,
    /// Unix timestamp when position was opened.
    pub opened_at: i64,
    /// Current position status.
    pub status: PositionStatus,
    /// Number of failed exit placement retries (for NeedsExitPlacement).
    #[serde(default)]
    pub exit_retry_count: u32,
    /// Number of failed market sell retries (for hard stop / stagnation / trailing stop).
    #[serde(default)]
    pub market_sell_retry_count: u32,
    /// Whether this position's PnL has been accumulated into cumulative_realized_pnl.
    #[serde(default)]
    pub pnl_accumulated: bool,
    /// Signal source that originated this position (for slot reservation logic).
    #[serde(default)]
    pub source_tag: Option<String>,
    /// Multi-factor signal score at entry time (0.0–1.0). None for manual entries.
    #[serde(default)]
    pub signal_score: Option<f64>,
    /// Whether tokens are stranded on-chain after failed sell attempts.
    #[serde(default)]
    pub stranded_tokens: bool,
    /// Which software TP tiers have fired (1, 2, 3). Empty = none fired.
    /// Used by software TP execution in fast_tick to track partial exits.
    #[serde(default)]
    pub tp_tiers_fired: Vec<u8>,
    /// 5-minute trading volume (USD) at position entry time.
    /// Used by volume-decay stagnation to detect liquidity drying up.
    #[serde(default)]
    pub volume_at_entry: Option<f64>,
    /// Latest 5-minute trading volume (USD), updated each fast_tick.
    /// Compared against `volume_at_entry` for decay detection.
    #[serde(default)]
    pub recent_volume_5m: Option<f64>,
}

/// Record of a partial exit (one tier filled).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartialExit {
    /// Which tier was filled.
    pub tier: ExitTier,
    /// Token amount sold.
    pub amount_sold: Decimal,
    /// USDC received.
    pub usd_received: Decimal,
    /// Transaction signature.
    pub signature: String,
    /// Unix timestamp.
    pub timestamp: i64,
}

/// Position lifecycle status.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum PositionStatus {
    /// Fully open, all tokens held.
    Open,
    /// Some take-profit tiers have filled.
    PartiallyExited,
    /// Position opened but exit orders failed to place. Retry pending.
    NeedsExitPlacement,
    /// All tokens sold.
    Closed(CloseReason),
}

/// Why a position was fully closed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum CloseReason {
    /// All take-profit tiers filled.
    TakeProfit,
    /// Trailing stop triggered.
    TrailingStop,
    /// Hard stop-loss from entry price triggered.
    HardStopLoss,
    /// Exceeded max position age.
    AgeExpired,
    /// Manually closed by user.
    ManualClose,
    /// Copied wallet exited the position.
    CopyTradeExit,
    /// Exit placement failed and sell-back also failed.
    ExitPlacementRollbackFailed,
    /// Position stagnated: held too long without reaching minimum gain threshold.
    Stagnation,
    /// Quick profit exit: position met minimum USD profit threshold.
    QuickProfit,
    /// Dump detected via real-time stream (large sell or rapid sell-off).
    DumpDetected,
    /// Scout dump failed — tokens stranded on-chain, awaiting recovery.
    ScoutDumpFailed,
}

// ── Wallet performance tracking ──

/// Performance stats for a copy-trade wallet, persisted across restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WalletPerf {
    /// Total entries attributed to this wallet.
    pub entries: u32,
    /// Trades that closed at a profit (scout dump profit, position profit).
    pub wins: u32,
    /// Trades that closed at a loss (scout dump loss, hard stop, stagnation, score-0 dump).
    pub losses: u32,
    /// Cumulative realized PnL in USD from this wallet's trades.
    pub total_pnl_usd: Decimal,
    /// Unix timestamp of most recent entry.
    pub last_entry: i64,
    /// Performance rank for adaptive allocation scaling.
    #[serde(default)]
    pub rank: WalletRank,
    /// Consecutive win/loss streak: positive = wins, negative = losses.
    #[serde(default)]
    pub consecutive_streak: i32,
}

/// Performance tier for adaptive wallet allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum WalletRank {
    /// Top performers: 1.5x allocation.
    Top,
    /// Average performers: 1.0x allocation.
    #[default]
    Middle,
    /// Below-average performers: 0.5x allocation.
    Bottom,
    /// Auto-demoted after consecutive losses: skip (0x allocation).
    Demoted,
}

impl WalletRank {
    /// Allocation multiplier for this rank.
    pub fn multiplier(&self) -> Decimal {
        match self {
            Self::Top => dec!(1.5),
            Self::Middle => Decimal::ONE,
            Self::Bottom => dec!(0.5),
            Self::Demoted => Decimal::ZERO,
        }
    }
}

/// Performance stats for a signal source, used for adaptive weight adjustment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourcePerf {
    /// Total entries from this source.
    pub entries: u32,
    /// Trades that closed at a profit.
    pub wins: u32,
    /// Trades that closed at a loss.
    pub losses: u32,
    /// Cumulative realized PnL in USD.
    pub total_pnl_usd: Decimal,
}

// ── Remote command types ──

/// Record of a rejected entry attempt, for /rejections command.
#[derive(Debug, Clone)]
pub struct EntryRejection {
    /// Token mint address.
    pub mint: String,
    /// Token symbol.
    pub symbol: String,
    /// Signal source key (e.g. "copy", "grad", "scan").
    pub source: String,
    /// Signal score at rejection time.
    pub score: f64,
    /// Score threshold that was not met.
    pub threshold: f64,
    /// Human-readable rejection reason.
    pub reason: String,
    /// Unix timestamp of rejection.
    pub timestamp: i64,
}

/// Commands sent from Telegram to the running EdgeStrategy.
pub enum EdgeCommand {
    /// Query current status (positions, PnL, budget). Response via oneshot.
    Status(oneshot::Sender<EdgeStatusSnapshot>),
    /// Force-close a position by token symbol.
    CloseBySymbol(String),
    /// Force-close all open positions.
    CloseAll,
    /// Pause new entries (exits still run).
    Pause,
    /// Resume full operation after pause.
    Resume,
    /// Query key config values. Response via oneshot.
    Config(oneshot::Sender<String>),
    /// Check SOL gas balance + runway. Response via oneshot.
    GasCheck(oneshot::Sender<String>),
    /// Query analytics snapshot (source breakdown, Kelly, expectancy). Response via oneshot.
    Stats(oneshot::Sender<String>),
    /// Query full wallet ranking with adaptive tiers. Response via oneshot.
    Wallets(oneshot::Sender<String>),
    /// Reset positions + PnL (after manual cleanup).
    Reset,
    /// Drill down into a specific position by symbol. Response via oneshot.
    PositionDetail(String, oneshot::Sender<String>),
    /// Show last N entry rejections. Response via oneshot.
    Rejections(usize, oneshot::Sender<String>),
}

/// Summary of a single open position for the Telegram status command.
#[derive(Debug, Clone)]
pub struct PositionSummary {
    /// Token symbol.
    pub symbol: String,
    /// USD invested at entry.
    pub entry_usd: Decimal,
    /// Current PnL percentage.
    pub pnl_pct: Decimal,
    /// When the position was opened (Unix timestamp).
    pub opened_at: i64,
    /// Signal source tag (e.g. "PumpFunGraduated", "CopyTrade:WalletXYZ").
    pub source_tag: String,
    /// Highest price seen since entry.
    pub highest_price: Decimal,
    /// Current price.
    pub current_price: Decimal,
}

/// Snapshot of edge strategy state for Telegram status responses.
#[derive(Debug, Clone)]
pub struct EdgeStatusSnapshot {
    /// Open position summaries.
    pub positions: Vec<PositionSummary>,
    /// Total realized PnL.
    pub realized_pnl: Decimal,
    /// Effective budget.
    pub effective_budget: Decimal,
    /// Total currently invested.
    pub total_invested: Decimal,
    /// Whether the strategy is paused.
    pub paused: bool,
    /// Number of completed trades.
    pub closed_count: usize,
    /// Win rate (0.0 - 1.0).
    pub win_rate: f64,
    /// Copy-trade wallet performance summaries: (wallet_short, entries, wins, losses, pnl).
    pub wallet_perf: Vec<(String, u32, u32, u32, Decimal)>,
    /// Current session drawdown percentage (0.0–100.0).
    pub drawdown_pct: f64,
    /// Maximum allowed drawdown percentage from config.
    pub max_drawdown_pct: f64,
    /// Session uptime in seconds since initialize().
    pub session_uptime_secs: i64,
    /// Available (uninvested) budget.
    pub available_budget: Decimal,
    /// Trading mode string: "PAPER" or "LIVE".
    pub mode: String,
}

// ── TUI display types ──

/// Snapshot of edge strategy state, published every tick via `watch` channel.
///
/// Display-only struct — uses `f64` for percentages and display metrics,
/// `Decimal` for money fields. Built from strategy state in `publish_tui_state()`.
#[derive(Debug, Clone)]
pub struct TuiState {
    /// Trading mode: "PAPER" or "LIVE".
    pub mode: String,
    /// Current fast tick count.
    pub tick: u64,
    /// Session uptime in seconds.
    pub uptime_secs: i64,
    /// Whether new entries are paused.
    pub paused: bool,
    /// Whether the circuit breaker is active.
    pub cb_active: bool,
    /// Effective budget (seed + compounded profits).
    pub budget: Decimal,
    /// Total USD currently invested in open positions.
    pub invested: Decimal,
    /// Available (uninvested) budget.
    pub available: Decimal,
    /// Total realized PnL across all closed trades.
    pub realized_pnl: Decimal,
    /// Session drawdown percentage (0.0–100.0).
    pub drawdown_pct: f64,
    /// SOL balance for gas runway display.
    pub sol_balance: f64,
    /// Open position summaries for the positions table.
    pub positions: Vec<TuiPosition>,
    /// Number of closed trades this session.
    pub closed_count: u32,
    /// Win rate (0.0–1.0).
    pub win_rate: f64,
    /// Copy-trade wallet summaries (refreshed on slow tick).
    pub wallets: Vec<TuiWallet>,
    /// Recent entry rejections (last 10).
    pub rejections: Vec<TuiRejection>,
}

impl Default for TuiState {
    fn default() -> Self {
        Self {
            mode: "PAPER".to_string(),
            tick: 0,
            uptime_secs: 0,
            paused: false,
            cb_active: false,
            budget: Decimal::ZERO,
            invested: Decimal::ZERO,
            available: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
            drawdown_pct: 0.0,
            sol_balance: 0.0,
            positions: Vec::new(),
            closed_count: 0,
            win_rate: 0.0,
            wallets: Vec::new(),
            rejections: Vec::new(),
        }
    }
}

/// Single open position summary for TUI display.
#[derive(Debug, Clone)]
pub struct TuiPosition {
    /// Token symbol.
    pub symbol: String,
    /// USD invested at entry.
    pub entry_usd: f64,
    /// Current PnL percentage.
    pub pnl_pct: f64,
    /// Seconds since position was opened.
    pub age_secs: i64,
    /// Signal source tag.
    pub source: String,
    /// Highest PnL percentage seen (peak from entry).
    pub highest_pct: f64,
}

/// Copy-trade wallet summary for TUI display.
#[derive(Debug, Clone)]
pub struct TuiWallet {
    /// Short wallet name or address prefix.
    pub name: String,
    /// Total entries from this wallet.
    pub entries: u32,
    /// Winning trades.
    pub wins: u32,
    /// Losing trades.
    pub losses: u32,
    /// Total PnL in USD.
    pub pnl_usd: f64,
    /// Adaptive rank label (Top/Middle/Bottom/Demoted).
    pub rank: String,
}

/// Entry rejection summary for TUI display.
#[derive(Debug, Clone)]
pub struct TuiRejection {
    /// Token symbol.
    pub symbol: String,
    /// Signal source key.
    pub source: String,
    /// Human-readable rejection reason.
    pub reason: String,
    /// Seconds since rejection.
    pub ago_secs: i64,
}

/// Structured events for the TUI event log panel.
///
/// Each variant represents a distinct event type displayed in the scrollable
/// event log. Events are emitted by the strategy and drained by the TUI.
#[derive(Debug, Clone)]
pub enum TuiEvent {
    /// A new position was opened.
    Entry {
        /// Token symbol.
        symbol: String,
        /// USD amount invested.
        usd: String,
        /// Signal source tag.
        source: String,
    },
    /// A position was closed.
    Exit {
        /// Token symbol.
        symbol: String,
        /// PnL percentage at close.
        pnl_pct: String,
        /// Exit reason (trailing stop, take profit, age, etc.).
        reason: String,
    },
    /// A pump.fun token graduated to Raydium.
    Graduated {
        /// Mint address prefix for display.
        mint_prefix: String,
    },
    /// A copy-trade wallet made a trade.
    SmartMoney {
        /// Wallet address prefix.
        wallet_prefix: String,
        /// Mint address prefix.
        mint_prefix: String,
    },
    /// Batch of entry rejections (compacted).
    Rejected {
        /// Symbols of rejected tokens.
        symbols: Vec<String>,
        /// Total count rejected.
        count: usize,
    },
    /// System alert (errors, warnings, CB triggers).
    Alert {
        /// Severity level.
        level: String,
        /// Alert message.
        message: String,
    },
}

// ── Traits ──

/// Scans for tradeable token candidates from multiple data sources.
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait TokenScanner: Send + Sync {
    /// Discover trending/momentum tokens.
    async fn scan(&self) -> anyhow::Result<Vec<EdgeCandidate>>;

    /// Enrich a list of mint addresses via external API (e.g. DexScreener).
    /// Returns fully-populated candidates. Default: returns empty (no enrichment).
    async fn enrich_mints(&self, _mints: Vec<String>, _source: SignalSource) -> Vec<EdgeCandidate> {
        Vec::new()
    }
}

/// Triple safety gate that checks tokens before trading.
#[async_trait::async_trait]
pub trait SafetyGate: Send + Sync {
    /// Check a token through all safety layers.
    /// Accepts optional candidate reference for audit field pass-through.
    async fn check(
        &self,
        mint: &str,
        candidate: Option<&EdgeCandidate>,
    ) -> anyhow::Result<SafetyResult>;

    /// Shield-only check: runs ONLY the Jupiter Shield honeypot layer.
    /// Used for fresh graduates where audit/RugCheck data isn't available yet.
    /// Default falls back to the full `check()`.
    async fn check_shield_only(&self, mint: &str) -> anyhow::Result<SafetyResult> {
        self.check(mint, None).await
    }

    /// Invalidate a cached safety result for a mint (e.g., after a loss exit).
    /// Default is no-op for implementations without caching.
    fn invalidate_cache(&self, _mint: &str) {}
}

/// Executes swaps on-chain via Jupiter Ultra.
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait SwapExecutor: Send + Sync {
    /// Execute a token swap.
    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult>;
    /// Get the current USD price of a token.
    async fn price(&self, mint: &str) -> anyhow::Result<f64>;
    /// Credit balance after a trigger fill (paper mode only; live is a no-op).
    fn credit_balance(&self, _amount: Decimal) {}
    /// Initialize async resources (e.g., fetch Jito tip accounts). Default no-op.
    async fn init(&self) {}
    /// Fetch prices for multiple mints in a single API call.
    async fn batch_prices(&self, mints: &[String]) -> anyhow::Result<HashMap<String, f64>> {
        let mut prices = HashMap::new();
        for mint in mints {
            if let Ok(p) = self.price(mint).await {
                prices.insert(mint.clone(), p);
            }
        }
        Ok(prices)
    }
}

/// Manages on-chain Jupiter Trigger limit orders.
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait TriggerManager: Send + Sync {
    /// Place a take-profit sell order at target_price.
    async fn place_take_profit(
        &self,
        mint: &str,
        amount: u64,
        target_price: Decimal,
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder>;

    /// Place a stop-loss sell order at floor_price.
    async fn place_stop_loss(
        &self,
        mint: &str,
        amount: u64,
        floor_price: Decimal,
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder>;

    /// Cancel an existing trigger order.
    async fn cancel_order(&self, order_id: &str) -> anyhow::Result<()>;

    /// Wait for cancelled trigger orders to settle on-chain (tokens released from escrow).
    /// Polls `open_orders()` until none of the given order IDs appear, or timeout.
    async fn await_cancel_settlement(&self, order_ids: &[String]) -> anyhow::Result<()> {
        for attempt in 0..5 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            match self.open_orders().await {
                Ok(orders) => {
                    let still_open = order_ids
                        .iter()
                        .any(|id| orders.iter().any(|o| o.order_id == *id));
                    if !still_open {
                        return Ok(());
                    }
                    tracing::debug!(
                        attempt,
                        "cancelled orders still visible, waiting for settlement"
                    );
                }
                Err(e) => {
                    tracing::warn!(attempt, error = %e, "failed to check open orders during settlement");
                }
            }
        }
        tracing::warn!("cancel settlement timeout — proceeding anyway after 10s");
        Ok(())
    }

    /// Get all open trigger orders for our wallet.
    async fn open_orders(&self) -> anyhow::Result<Vec<TriggerOrder>>;

    /// Place graduated exit orders (TP1 +50%, TP2 +100%, TP3 +200%) for a position.
    async fn place_graduated_exits(&self, position: &Position)
    -> anyhow::Result<Vec<TriggerOrder>>;

    /// Update trailing stop: cancel old, place new at higher floor.
    async fn update_trailing_stop(
        &self,
        old_order_id: &str,
        mint: &str,
        amount: u64,
        new_floor: Decimal,
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder>;

    /// Cancel multiple trigger orders in batch. Default falls back to individual cancels.
    async fn cancel_orders_batch(&self, order_ids: &[String]) -> anyhow::Result<()> {
        for id in order_ids {
            self.cancel_order(id).await?;
        }
        Ok(())
    }

    /// Check for simulated trigger fills (paper mode only).
    /// Returns filled orders. Default no-op for live trigger managers.
    async fn check_simulated_fills(&self, _price_map: &HashMap<String, f64>) -> Vec<TriggerOrder> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn make_candidate() -> EdgeCandidate {
        EdgeCandidate {
            mint: "TokenMintAAA".to_string(),
            symbol: "TKN".to_string(),
            name: "Test Token".to_string(),
            price_usd: 1.5,
            price_change_5m: 2.0,
            price_change_1h: 10.0,
            price_change_24h: 30.0,
            volume_24h: 50_000.0,
            liquidity_usd: 100_000.0,
            market_cap: Some(1_000_000.0),
            organic_score: Some(75.0),
            holder_count: Some(1000),
            audit_mint_disabled: Some(true),
            audit_freeze_disabled: Some(true),
            source: SignalSource::JupiterOrganicScore,
            signal_score: 0.8,
            discovered_at: 1_700_000_000,
            decimals: 9,
            buy_pressure_1h: None,
            creation_timestamp: None,
        }
    }

    fn make_trigger_order() -> TriggerOrder {
        TriggerOrder {
            order_id: "ORDER-001".to_string(),
            mint: "TokenMintAAA".to_string(),
            side: OrderSide::Sell,
            amount: 1_000_000_000,
            target_price: dec!(2.50),
            status: TriggerOrderStatus::Open,
            tier: Some(ExitTier::TakeProfit1),
            created_at: 1_700_000_000,
        }
    }

    fn make_partial_exit() -> PartialExit {
        PartialExit {
            tier: ExitTier::TakeProfit1,
            amount_sold: dec!(330),
            usd_received: dec!(495.0),
            signature: "SIG-001".to_string(),
            timestamp: 1_700_001_000,
        }
    }

    fn make_position() -> Position {
        Position {
            id: "pos-1".to_string(),
            mint: "TokenMintAAA".to_string(),
            symbol: "TKN".to_string(),
            entry_price: dec!(1.00),
            entry_amount_usd: dec!(100.00),
            token_amount: dec!(1000),
            remaining_tokens: dec!(670),
            token_decimals: 9,
            current_price: dec!(1.50),
            highest_price: dec!(1.60),
            pnl_pct: dec!(50.0),
            trigger_orders: vec![make_trigger_order()],
            partial_exits: vec![make_partial_exit()],
            opened_at: 1_700_000_000,
            status: PositionStatus::PartiallyExited,
            exit_retry_count: 0,
            market_sell_retry_count: 0,
            pnl_accumulated: false,
            source_tag: None,
            signal_score: None,
            stranded_tokens: false,
            tp_tiers_fired: Vec::new(),
            volume_at_entry: None,
            recent_volume_5m: None,
        }
    }

    // ── Step 6: Serde round-trip tests ──

    #[test]
    fn edge_candidate_serde_round_trip() {
        let original = make_candidate();
        let json = serde_json::to_string(&original).expect("serialize");
        let restored: EdgeCandidate = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.mint, original.mint);
        assert_eq!(restored.symbol, original.symbol);
        assert_eq!(restored.signal_score, original.signal_score);
        assert_eq!(restored.source, original.source);
        assert_eq!(restored.audit_mint_disabled, original.audit_mint_disabled);
        assert_eq!(
            restored.audit_freeze_disabled,
            original.audit_freeze_disabled
        );
        assert_eq!(restored.holder_count, original.holder_count);
    }

    #[test]
    fn position_with_partial_exits_round_trip() {
        let original = make_position();
        let json = serde_json::to_string_pretty(&original).expect("serialize");
        let restored: Position = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(restored.id, original.id);
        assert_eq!(restored.entry_price, original.entry_price);
        assert_eq!(restored.remaining_tokens, original.remaining_tokens);
        assert_eq!(restored.partial_exits.len(), 1);
        assert_eq!(restored.partial_exits[0].usd_received, dec!(495.0));
        assert_eq!(restored.trigger_orders.len(), 1);
        assert_eq!(restored.trigger_orders[0].target_price, dec!(2.50));
        assert_eq!(restored.status, PositionStatus::PartiallyExited);
    }

    #[test]
    fn trigger_order_status_variants() {
        // Each variant round-trips through JSON correctly.
        for status in [
            TriggerOrderStatus::Open,
            TriggerOrderStatus::Filled,
            TriggerOrderStatus::Cancelled,
        ] {
            let json = serde_json::to_string(&status).expect("serialize");
            let restored: TriggerOrderStatus = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(restored, status);
        }

        // Ensure the Exit tiers also round-trip.
        for tier in [
            ExitTier::TakeProfit1,
            ExitTier::TakeProfit2,
            ExitTier::TakeProfit3,
            ExitTier::TrailingStop,
        ] {
            let json = serde_json::to_string(&tier).expect("serialize tier");
            let restored: ExitTier = serde_json::from_str(&json).expect("deserialize tier");
            assert_eq!(restored, tier);
        }
    }
}
