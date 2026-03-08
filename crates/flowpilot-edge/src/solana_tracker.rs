//! Shared rate-limited HTTP client for all Solana Tracker API calls.
//!
//! Central abstraction used by wallet_discovery, copy_trader, safety, intel,
//! and scoring modules. Enforces 1 req/sec rate limit and provides domain
//! methods for each API endpoint.
//!
//! # Rate Budget
//!
//! Solana Tracker: 10k req/month, 1 req/sec ceiling.
//! See plan for per-endpoint monthly estimates (~4,120 total).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use tracing::debug;

const BASE_URL: &str = "https://data.solanatracker.io";

/// Shared rate-limited client for all Solana Tracker API calls.
///
/// Pass as `Arc<SolanaTrackerClient>` through EdgeDeps so every module
/// shares one connection pool and one rate limiter.
pub struct SolanaTrackerClient {
    http: reqwest::Client,
    api_key: String,
    /// Simple token-bucket: track last request time, enforce 1/sec.
    last_request: Arc<Mutex<Instant>>,
}

impl SolanaTrackerClient {
    /// Create a new client with the given API key.
    pub fn new(api_key: String) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            api_key,
            // Start in the past so first request goes through immediately.
            last_request: Arc::new(Mutex::new(Instant::now() - Duration::from_secs(2))),
        }
    }

    /// Rate-limited GET with JSON deserialization.
    async fn get<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        let raw = self.get_raw(path).await?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// Rate-limited GET returning the raw response body as a String.
    /// Useful when deserialization may fail on unexpected response shapes.
    async fn get_raw(&self, path: &str) -> anyhow::Result<String> {
        // Enforce 1 req/sec rate limit.
        {
            let mut last = self.last_request.lock().await;
            let elapsed = last.elapsed();
            if elapsed < Duration::from_secs(1) {
                tokio::time::sleep(Duration::from_secs(1) - elapsed).await;
            }
            *last = Instant::now();
        }

        let url = format!("{}{}", BASE_URL, path);
        debug!(url = %url, "solana tracker request");

        let resp = self
            .http
            .get(&url)
            .header("x-api-key", &self.api_key)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "solana tracker {} returned {}: {}",
                path,
                status,
                body
            ));
        }

        Ok(resp.text().await?)
    }

    // ── Domain methods ──

    /// Fetch top traders sorted by the given field (e.g. "winPercentage").
    pub async fn top_traders(&self, sort_by: &str) -> anyhow::Result<Vec<TopTrader>> {
        let resp: TopTradersResponse = self
            .get(&format!("/top-traders/all?sortBy={}", sort_by))
            .await?;
        Ok(resp.wallets)
    }

    /// Fetch top traders for a specific token.
    pub async fn top_traders_for_token(&self, mint: &str) -> anyhow::Result<Vec<TokenTrader>> {
        self.get(&format!("/top-traders/{}", mint)).await
    }

    /// Fetch recent trades for a wallet.
    pub async fn wallet_trades(&self, wallet: &str) -> anyhow::Result<Vec<WalletTrade>> {
        let resp: WalletTradesResponse = self.get(&format!("/wallet/{}/trades", wallet)).await?;
        Ok(resp.trades.into_iter().map(WalletTrade::from).collect())
    }

    /// Fetch token info (price, liquidity, volume, holders, etc.).
    /// Uses raw response + manual deser to log body on parse failure (common for fresh tokens).
    pub async fn token_info(&self, mint: &str) -> anyhow::Result<TokenInfo> {
        let raw = self.get_raw(&format!("/tokens/{}", mint)).await?;
        match serde_json::from_str::<TokenDetailResponse>(&raw) {
            Ok(resp) => Ok(TokenInfo::from(resp)),
            Err(e) => {
                tracing::warn!(
                    mint,
                    body_preview = &raw[..200.min(raw.len())],
                    "token_info parse failed"
                );
                Err(e.into())
            }
        }
    }

    /// Fetch bundler detection info for a token.
    pub async fn token_bundlers(&self, mint: &str) -> anyhow::Result<BundlerInfo> {
        self.get(&format!("/tokens/{}/bundlers", mint)).await
    }
}

// ── Response types ──

/// Top traders response wrapper.
#[derive(Debug, Deserialize)]
pub struct TopTradersResponse {
    /// List of top trader entries.
    pub wallets: Vec<TopTrader>,
}

/// A top trader entry from `/top-traders/all`.
#[derive(Debug, Deserialize)]
pub struct TopTrader {
    /// Wallet address.
    pub wallet: String,
    /// Aggregated trading stats.
    pub summary: TraderSummary,
}

/// Summary stats for a top trader.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraderSummary {
    /// Win rate as a percentage (0–100).
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
    pub win_percentage: f64,
    /// Total P&L in SOL.
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
    pub total: f64,
    /// Number of winning trades.
    #[serde(default)]
    pub total_wins: u64,
    /// Total SOL invested across all trades.
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
    pub total_invested: f64,
}

/// A trader entry from `/top-traders/{token}`.
#[derive(Debug, Deserialize)]
pub struct TokenTrader {
    /// Wallet address.
    pub wallet: String,
}

// ── Wallet trades: raw API types + public flattened type ──

const WSOL_MINT: &str = "So11111111111111111111111111111111111111112";
const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

/// Raw wrapper for `/wallet/{addr}/trades`.
#[derive(Debug, Deserialize)]
struct WalletTradesResponse {
    #[serde(default)]
    trades: Vec<WalletTradeRaw>,
}

/// Raw per-trade entry with nested from/to.
#[derive(Debug, Deserialize)]
struct WalletTradeRaw {
    #[serde(default)]
    tx: String,
    #[serde(default)]
    from: TradeToken,
    #[serde(default)]
    to: TradeToken,
    #[serde(default)]
    time: i64,
}

/// Nested token info inside a wallet trade.
#[derive(Debug, Default, Deserialize)]
struct TradeToken {
    #[serde(default)]
    address: String,
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
    amount: f64,
    #[serde(default)]
    token: TradeTokenMeta,
}

/// Token metadata inside a wallet trade leg.
#[derive(Debug, Default, Deserialize)]
struct TradeTokenMeta {
    #[serde(default)]
    symbol: String,
}

/// A wallet trade (public, flattened).
#[derive(Debug)]
pub struct WalletTrade {
    /// Transaction signature.
    pub tx: String,
    /// Token mint involved (non-SOL side).
    pub token_address: String,
    /// Token symbol.
    pub symbol: String,
    /// "buy" or "sell".
    pub side: String,
    /// SOL amount.
    pub sol_amount: f64,
    /// Token amount.
    pub token_amount: f64,
    /// Unix timestamp.
    pub timestamp: i64,
}

impl From<WalletTradeRaw> for WalletTrade {
    fn from(raw: WalletTradeRaw) -> Self {
        let is_buy = raw.from.address == WSOL_MINT || raw.from.address == USDC_MINT;
        if is_buy {
            WalletTrade {
                tx: raw.tx,
                token_address: raw.to.address,
                symbol: raw.to.token.symbol,
                side: "buy".to_string(),
                sol_amount: raw.from.amount,
                token_amount: raw.to.amount,
                timestamp: raw.time,
            }
        } else {
            WalletTrade {
                tx: raw.tx,
                token_address: raw.from.address,
                symbol: raw.from.token.symbol,
                side: "sell".to_string(),
                sol_amount: raw.to.amount,
                token_amount: raw.from.amount,
                timestamp: raw.time,
            }
        }
    }
}

// ── Token info: raw API types + public flattened type ──

/// Raw response from `/tokens/{mint}`.
#[derive(Debug, Deserialize)]
struct TokenDetailResponse {
    #[serde(default)]
    token: TokenDetailToken,
    #[serde(default)]
    pools: Vec<TokenDetailPool>,
    #[serde(default)]
    holders: Option<u64>,
}

/// Nested token object in token detail response.
#[derive(Debug, Default, Deserialize)]
struct TokenDetailToken {
    #[serde(default)]
    mint: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    symbol: String,
    #[serde(default)]
    decimals: u8,
    #[serde(default)]
    creation: Option<TokenCreation>,
}

/// Token creation metadata.
#[derive(Debug, Default, Deserialize)]
struct TokenCreation {
    #[serde(default)]
    created_time: Option<i64>,
}

/// Pool entry in token detail response.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenDetailPool {
    #[serde(default)]
    price: PoolPrice,
    #[serde(
        default = "default_zero",
        deserialize_with = "deserialize_flexible_usd"
    )]
    liquidity: f64,
    #[serde(
        default = "default_zero",
        deserialize_with = "deserialize_flexible_usd"
    )]
    market_cap: f64,
    #[serde(default)]
    txns: PoolTxns,
}

#[derive(Debug, Default, Deserialize)]
struct PoolPrice {
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
    usd: f64,
}

#[derive(Debug, Default, Deserialize)]
struct PoolTxns {
    #[serde(
        default = "default_zero",
        deserialize_with = "deserialize_flexible_usd"
    )]
    volume: f64,
}

fn default_zero() -> f64 {
    0.0
}

/// Deserialize an f64 that may be null (returns 0.0 for null).
///
/// The ST API returns null for many numeric fields on freshly graduated tokens.
/// `#[serde(default)]` only handles *missing* keys, not keys present with a null value.
fn deserialize_f64_or_null<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<f64>::deserialize(deserializer).map(|opt| opt.unwrap_or(0.0))
}

/// Deserialize a USD value that can be either `{"usd": f64}` or a bare `f64`/`i64`.
fn deserialize_flexible_usd<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de;

    struct FlexVisitor;

    impl<'de> de::Visitor<'de> for FlexVisitor {
        type Value = f64;

        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a number, null, or {\"usd\": number}")
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<f64, E> {
            Ok(v as f64)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<f64, E> {
            Ok(v as f64)
        }

        fn visit_f64<E: de::Error>(self, v: f64) -> Result<f64, E> {
            Ok(v)
        }

        fn visit_unit<E: de::Error>(self) -> Result<f64, E> {
            Ok(0.0)
        }

        fn visit_none<E: de::Error>(self) -> Result<f64, E> {
            Ok(0.0)
        }

        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<f64, A::Error> {
            let mut usd = 0.0;
            while let Some(key) = map.next_key::<String>()? {
                if key == "usd" {
                    usd = map.next_value()?;
                } else {
                    let _ = map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(usd)
        }
    }

    deserializer.deserialize_any(FlexVisitor)
}

/// Token info (public, flattened from nested API response).
#[derive(Debug)]
pub struct TokenInfo {
    /// Token mint address.
    pub token_address: String,
    /// Token ticker symbol.
    pub symbol: String,
    /// Token display name.
    pub name: String,
    /// SPL token decimals.
    pub decimals: u8,
    /// Current price in USD.
    pub price: f64,
    /// Total liquidity in USD across all pools.
    pub liquidity: f64,
    /// 24-hour trading volume in USD.
    pub volume_24h: f64,
    /// Market cap in USD, if available.
    pub market_cap: Option<f64>,
    /// Number of unique token holders.
    pub holder_count: Option<u64>,
    /// Unix timestamp of token creation.
    pub creation_timestamp: Option<i64>,
}

impl From<TokenDetailResponse> for TokenInfo {
    fn from(resp: TokenDetailResponse) -> Self {
        let pool = resp.pools.first();
        TokenInfo {
            token_address: resp.token.mint,
            symbol: resp.token.symbol,
            name: resp.token.name,
            decimals: resp.token.decimals,
            price: pool.map(|p| p.price.usd).unwrap_or(0.0),
            liquidity: pool.map(|p| p.liquidity).unwrap_or(0.0),
            volume_24h: pool.map(|p| p.txns.volume).unwrap_or(0.0),
            market_cap: pool.map(|p| p.market_cap),
            holder_count: resp.holders,
            creation_timestamp: resp.token.creation.and_then(|c| c.created_time),
        }
    }
}

// ── Bundler detection ──

/// Bundler detection from `/tokens/{mint}/bundlers`.
#[derive(Debug, Deserialize)]
pub struct BundlerInfo {
    /// Number of bundler wallets detected.
    #[serde(default)]
    pub total: u32,
    /// Current percentage of supply held by bundlers.
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
    pub percentage: f64,
    /// Initial percentage of supply held by bundlers at launch.
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
    pub initial_percentage: f64,
}
