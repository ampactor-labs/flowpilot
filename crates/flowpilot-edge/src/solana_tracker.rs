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
                .expect("failed to build reqwest client"),
            api_key,
            // Start in the past so first request goes through immediately.
            last_request: Arc::new(Mutex::new(Instant::now() - Duration::from_secs(2))),
        }
    }

    /// Rate-limited GET with JSON deserialization.
    async fn get<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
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

        Ok(resp.json().await?)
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
    pub async fn wallet_trades(
        &self,
        wallet: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<WalletTrade>> {
        self.get(&format!("/wallet/trades?wallet={}&limit={}", wallet, limit))
            .await
    }

    /// Fetch token info (price, liquidity, volume, holders, etc.).
    pub async fn token_info(&self, mint: &str) -> anyhow::Result<TokenInfo> {
        self.get(&format!("/tokens/{}", mint)).await
    }

    /// Fetch bundler detection info for a token.
    pub async fn token_bundlers(&self, mint: &str) -> anyhow::Result<BundlerInfo> {
        self.get(&format!("/tokens/bundlers/{}", mint)).await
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
    pub win_percentage: f64,
    /// Total P&L in SOL.
    pub total: f64,
    /// Number of winning trades.
    pub total_wins: u64,
    /// Total SOL invested across all trades.
    pub total_invested: f64,
}

/// A trader entry from `/top-traders/{token}`.
#[derive(Debug, Deserialize)]
pub struct TokenTrader {
    /// Wallet address.
    pub wallet: String,
}

/// A wallet trade from `/wallet/trades`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletTrade {
    /// Transaction signature.
    #[serde(default)]
    pub tx: String,
    /// Token mint involved.
    #[serde(default)]
    pub token_address: String,
    /// "buy" or "sell".
    #[serde(default)]
    pub side: String,
    /// SOL amount.
    #[serde(default)]
    pub sol_amount: f64,
    /// Token amount.
    #[serde(default)]
    pub token_amount: f64,
    /// Unix timestamp.
    #[serde(default)]
    pub timestamp: i64,
}

/// Token info from `/tokens/{address}`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenInfo {
    /// Token mint address.
    #[serde(default)]
    pub token_address: String,
    /// Token ticker symbol.
    #[serde(default)]
    pub symbol: String,
    /// Token display name.
    #[serde(default)]
    pub name: String,
    /// SPL token decimals.
    #[serde(default)]
    pub decimals: u8,
    /// Current price in USD.
    #[serde(default)]
    pub price: f64,
    /// Total liquidity in USD across all pools.
    #[serde(default)]
    pub liquidity: f64,
    /// 24-hour trading volume in USD.
    #[serde(default)]
    pub volume_24h: f64,
    /// Market cap in USD, if available.
    #[serde(default)]
    pub market_cap: Option<f64>,
    /// Number of unique token holders.
    #[serde(default)]
    pub holder_count: Option<u64>,
    /// Unix timestamp of token creation.
    #[serde(default)]
    pub creation_timestamp: Option<i64>,
}

/// Bundler detection from `/tokens/bundlers/{address}`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundlerInfo {
    /// Percentage of supply held by bundlers.
    #[serde(default)]
    pub bundler_holding_pct: f64,
    /// Number of bundler wallets detected.
    #[serde(default)]
    pub bundler_count: u32,
}
