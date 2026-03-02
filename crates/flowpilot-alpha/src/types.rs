//! Shared types for the alpha trading strategy.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// USDC mint address on Solana mainnet.
pub const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

/// Wrapped SOL mint address.
pub const WSOL_MINT: &str = "So11111111111111111111111111111111111111112";

// ── Signal types ──

/// A token discovered by the scanner as a potential trade candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenCandidate {
    /// Token mint address (base58).
    pub mint: String,
    /// Token symbol (e.g., "JUP").
    pub symbol: String,
    /// Token name.
    pub name: String,
    /// Current price in USD.
    pub price_usd: f64,
    /// 1-hour price change percentage.
    pub price_change_1h: f64,
    /// 24-hour price change percentage.
    pub price_change_24h: f64,
    /// 24-hour trading volume in USD.
    pub volume_24h: f64,
    /// Total liquidity in USD.
    pub liquidity_usd: f64,
    /// Fully diluted valuation.
    pub market_cap: Option<f64>,
    /// Jupiter organic score (filters bot/wash trading). Higher = more organic.
    pub organic_score: Option<f64>,
    /// Which data source discovered this token.
    pub source: SignalSource,
    /// Unix timestamp when discovered.
    pub discovered_at: i64,
}

/// Data source that surfaced a token candidate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum SignalSource {
    /// Jupiter Token API v2 — top trending.
    JupiterTrending,
    /// Jupiter Token API v2 — most traded by volume.
    JupiterTopTraded,
    /// Jupiter Token API v2 — highest organic (non-bot) score.
    JupiterOrganicScore,
    /// Jupiter Token API v2 — recently listed tokens.
    JupiterRecent,
    /// DexScreener — tokens with active boosts (paid promotion).
    DexScreenerBoosted,
}

// ── Safety types ──

/// Result of a token safety check via Tokensafe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyCheck {
    /// Token mint address.
    pub mint: String,
    /// Risk score 0-100 (lower is safer).
    pub risk_score: u32,
    /// Risk level label (LOW, MODERATE, HIGH, CRITICAL, EXTREME).
    pub risk_level: String,
    /// Whether the token can be sold (honeypot check).
    pub can_sell: Option<bool>,
    /// Whether the token has liquidity on DEXes.
    pub has_liquidity: bool,
    /// Whether mint and freeze authorities are renounced.
    pub authorities_renounced: bool,
    /// Composite safety decision.
    pub is_safe: bool,
    /// Unix timestamp of the check.
    pub checked_at: i64,
}

// ── Execution types ──

/// A swap order to execute via Jupiter.
#[derive(Debug, Clone)]
pub struct SwapOrder {
    /// Input token mint address.
    pub input_mint: String,
    /// Output token mint address.
    pub output_mint: String,
    /// Amount in the smallest unit of the input token.
    pub amount_lamports: u64,
    /// Optional slippage tolerance in basis points.
    pub slippage_bps: Option<u16>,
}

/// Result of an executed swap.
#[derive(Debug, Clone)]
pub struct SwapResult {
    /// On-chain transaction signature.
    pub signature: String,
    /// Input token mint.
    pub input_mint: String,
    /// Output token mint.
    pub output_mint: String,
    /// Amount of input token spent (raw string from Jupiter).
    pub in_amount: String,
    /// Amount of output token received (raw string from Jupiter).
    pub out_amount: String,
    /// Price impact percentage, if available.
    pub price_impact: Option<f64>,
}

// ── Position types ──

/// A tracked trading position.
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
    /// Number of tokens received.
    pub token_amount: Decimal,
    /// Current price in USD.
    pub current_price: Decimal,
    /// Highest price seen since entry.
    pub highest_price: Decimal,
    /// Current P&L percentage.
    pub pnl_pct: Decimal,
    /// Trailing stop percentage from peak.
    pub trailing_stop_pct: Decimal,
    /// Take-profit target percentage.
    pub take_profit_pct: Decimal,
    /// Unix timestamp when position was opened.
    pub opened_at: i64,
    /// Current position status.
    pub status: PositionStatus,
}

/// Why a position was closed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum PositionStatus {
    /// Position is active.
    Open,
    /// Closed because take-profit target was hit.
    TakeProfitHit,
    /// Closed because fixed stop-loss was hit.
    StopLossHit,
    /// Closed because trailing stop triggered (price fell from peak).
    TrailingStopHit,
    /// Closed because max position age exceeded.
    AgeExpired,
    /// Closed manually by user.
    ManualClose,
}

// ── Traits ──

/// Scans for tradeable token candidates from various data sources.
#[async_trait::async_trait]
pub trait TokenScanner: Send + Sync {
    /// Discover trending/momentum tokens.
    async fn scan(&self) -> anyhow::Result<Vec<TokenCandidate>>;
}

/// Safety gate that checks tokens before trading.
#[async_trait::async_trait]
pub trait SafetyGate: Send + Sync {
    /// Check a token's safety (rug risk, honeypot, liquidity).
    async fn check_token(&self, mint: &str) -> anyhow::Result<SafetyCheck>;
}

/// Executes swaps on-chain via Jupiter.
#[async_trait::async_trait]
pub trait SwapExecutor: Send + Sync {
    /// Execute a token swap.
    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult>;
    /// Get the current USD price of a token.
    async fn get_price(&self, mint: &str) -> anyhow::Result<f64>;
}
