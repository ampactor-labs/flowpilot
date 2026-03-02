//! Core types and traits for the edge trading strategy.

#[cfg(test)]
use mockall::automock;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// USDC mint address on Solana mainnet.
pub const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

/// Wrapped SOL mint address.
pub const WSOL_MINT: &str = "So11111111111111111111111111111111111111112";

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
    /// Jupiter Token API v2 — top trending.
    JupiterTrending,
    /// DexScreener — tokens with active boosts.
    DexScreenerBoosted,
    /// Jupiter Token API v2 — most traded by volume.
    JupiterTopTraded,
    /// Jupiter Token API v2 — recently listed tokens.
    JupiterRecent,
}

// ── Safety types ──

/// Result of the triple safety gate check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyResult {
    /// Token mint address.
    pub mint: String,
    /// Tokensafe risk score 0-100 (lower is safer).
    pub risk_score: u32,
    /// Warnings from Jupiter Shield.
    pub shield_warnings: Vec<String>,
    /// Whether the token can be sold (honeypot check).
    pub can_sell: Option<bool>,
    /// Whether the token has liquidity.
    pub has_liquidity: bool,
    /// Whether both mint and freeze authorities are renounced.
    pub authorities_renounced: bool,
    /// Composite safety decision (all 3 gates must pass).
    pub is_safe: bool,
    /// Unix timestamp of the check.
    pub checked_at: i64,
}

// ── Execution types ──

/// A swap order to execute via Jupiter Ultra.
#[derive(Debug, Clone)]
pub struct SwapOrder {
    /// Input token mint address.
    pub input_mint: String,
    /// Output token mint address.
    pub output_mint: String,
    /// Amount in the smallest unit of the input token.
    pub amount_lamports: u64,
    /// Slippage tolerance in basis points.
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
    /// Price impact percentage.
    pub price_impact: Option<f64>,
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

/// Order side.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum OrderSide {
    /// Buying tokens.
    Buy,
    /// Selling tokens.
    Sell,
}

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
}

// ── Position types ──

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
    /// Exceeded max position age.
    AgeExpired,
    /// Manually closed by user.
    ManualClose,
    /// Copied wallet exited the position.
    CopyTradeExit,
}

// ── Traits ──

/// Scans for tradeable token candidates from multiple data sources.
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait TokenScanner: Send + Sync {
    /// Discover trending/momentum tokens.
    async fn scan(&self) -> anyhow::Result<Vec<EdgeCandidate>>;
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
}

/// Executes swaps on-chain via Jupiter Ultra.
#[cfg_attr(test, automock)]
#[async_trait::async_trait]
pub trait SwapExecutor: Send + Sync {
    /// Execute a token swap.
    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult>;
    /// Get the current USD price of a token.
    async fn get_price(&self, mint: &str) -> anyhow::Result<f64>;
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
    ) -> anyhow::Result<TriggerOrder>;

    /// Place a stop-loss sell order at floor_price.
    async fn place_stop_loss(
        &self,
        mint: &str,
        amount: u64,
        floor_price: Decimal,
    ) -> anyhow::Result<TriggerOrder>;

    /// Cancel an existing trigger order.
    async fn cancel_order(&self, order_id: &str) -> anyhow::Result<()>;

    /// Get all open trigger orders for our wallet.
    async fn get_open_orders(&self) -> anyhow::Result<Vec<TriggerOrder>>;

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
    ) -> anyhow::Result<TriggerOrder>;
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
            source: SignalSource::JupiterTrending,
            signal_score: 0.8,
            discovered_at: 1_700_000_000,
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
            current_price: dec!(1.50),
            highest_price: dec!(1.60),
            pnl_pct: dec!(50.0),
            trigger_orders: vec![make_trigger_order()],
            partial_exits: vec![make_partial_exit()],
            opened_at: 1_700_000_000,
            status: PositionStatus::PartiallyExited,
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
