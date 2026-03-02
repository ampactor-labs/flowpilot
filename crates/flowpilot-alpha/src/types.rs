//! Shared types for the alpha trading strategy.

#[cfg(test)]
use mockall::automock;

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
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait TokenScanner: Send + Sync {
    /// Discover trending/momentum tokens.
    async fn scan(&self) -> anyhow::Result<Vec<TokenCandidate>>;
}

/// Safety gate that checks tokens before trading.
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait SafetyGate: Send + Sync {
    /// Check a token's safety (rug risk, honeypot, liquidity).
    async fn check_token(&self, mint: &str) -> anyhow::Result<SafetyCheck>;
}

/// Executes swaps on-chain via Jupiter.
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait SwapExecutor: Send + Sync {
    /// Execute a token swap.
    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult>;
    /// Get the current USD price of a token.
    async fn get_price(&self, mint: &str) -> anyhow::Result<f64>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn make_token_candidate() -> TokenCandidate {
        TokenCandidate {
            mint: "TokenMintAddr1111111111111111111111111111".to_string(),
            symbol: "TST".to_string(),
            name: "Test Token".to_string(),
            price_usd: 1.23,
            price_change_1h: 5.5,
            price_change_24h: -2.1,
            volume_24h: 100_000.0,
            liquidity_usd: 50_000.0,
            market_cap: Some(1_000_000.0),
            organic_score: Some(72.5),
            source: SignalSource::JupiterTrending,
            discovered_at: 1_700_000_000,
        }
    }

    fn make_position() -> Position {
        Position {
            id: "pos-001".to_string(),
            mint: "TokenMintAddr1111111111111111111111111111".to_string(),
            symbol: "TST".to_string(),
            entry_price: dec!(1.00),
            entry_amount_usd: dec!(5.00),
            token_amount: dec!(5.0),
            current_price: dec!(1.10),
            highest_price: dec!(1.10),
            pnl_pct: dec!(10),
            trailing_stop_pct: dec!(15),
            take_profit_pct: dec!(100),
            opened_at: 1_700_000_000,
            status: PositionStatus::Open,
        }
    }

    #[test]
    fn token_candidate_serde_round_trip() {
        let original = make_token_candidate();
        let json = serde_json::to_string(&original).expect("serialize failed");
        let restored: TokenCandidate = serde_json::from_str(&json).expect("deserialize failed");
        assert_eq!(restored.mint, original.mint);
        assert_eq!(restored.symbol, original.symbol);
        assert_eq!(restored.name, original.name);
        assert_eq!(restored.source, original.source);
        assert_eq!(restored.discovered_at, original.discovered_at);
        // f64 fields — compare via bit-identical representation
        assert_eq!(
            restored.price_change_1h.to_bits(),
            original.price_change_1h.to_bits()
        );
        assert_eq!(restored.volume_24h.to_bits(), original.volume_24h.to_bits());
        assert_eq!(restored.organic_score, original.organic_score);
    }

    #[test]
    fn position_serde_round_trip() {
        let original = make_position();
        let json = serde_json::to_string(&original).expect("serialize failed");
        let restored: Position = serde_json::from_str(&json).expect("deserialize failed");
        assert_eq!(restored.id, original.id);
        assert_eq!(restored.mint, original.mint);
        assert_eq!(restored.entry_price, original.entry_price);
        assert_eq!(restored.entry_amount_usd, original.entry_amount_usd);
        assert_eq!(restored.token_amount, original.token_amount);
        assert_eq!(restored.pnl_pct, original.pnl_pct);
        assert_eq!(restored.trailing_stop_pct, original.trailing_stop_pct);
        assert_eq!(restored.take_profit_pct, original.take_profit_pct);
        assert_eq!(restored.status, original.status);
    }

    #[test]
    fn position_status_variants_serialize() {
        let cases = [
            (PositionStatus::Open, "\"Open\""),
            (PositionStatus::TakeProfitHit, "\"TakeProfitHit\""),
            (PositionStatus::StopLossHit, "\"StopLossHit\""),
            (PositionStatus::TrailingStopHit, "\"TrailingStopHit\""),
            (PositionStatus::AgeExpired, "\"AgeExpired\""),
            (PositionStatus::ManualClose, "\"ManualClose\""),
        ];
        for (variant, expected_json) in cases {
            let json = serde_json::to_string(&variant).expect("serialize failed");
            assert_eq!(json, expected_json);
            let restored: PositionStatus = serde_json::from_str(&json).expect("deserialize failed");
            assert_eq!(restored, variant);
        }
    }
}
