//! Token discovery via Jupiter Token API v2 and DexScreener.
//!
//! Scans multiple data sources for trending, high-momentum tokens on Solana,
//! then merges and ranks them by a composite signal score.
//!
//! ## Data Sources
//!
//! - **Jupiter Token API v2**: trending, top traded, organic score, recently listed
//! - **DexScreener**: boosted tokens (paid promotion = community interest)
//!
//! ## Jupiter Token API v2 Endpoints
//!
//! - `GET /tokens/v2/toptrending/{interval}` — top trending tokens
//! - `GET /tokens/v2/toptraded/{interval}` — most traded by volume
//! - `GET /tokens/v2/toporganicscore/{interval}` — highest organic (non-bot) activity
//! - `GET /tokens/v2/recent?limit=20` — recently listed
//!
//! Base URL: `https://api.jup.ag` with `x-api-key` header, or `https://lite-api.jup.ag` without.
//!
//! Jupiter token response fields: `id` (mint), `name`, `symbol`, `usdPrice`, `liquidity`,
//! `fdv`, `mcap`, `organicScore`, `organicScoreLabel`, `stats1h { priceChange, buyVolume,
//! sellVolume }`, `stats24h`, `audit { mintAuthorityDisabled, freezeAuthorityDisabled }`.
//!
//! ## DexScreener Endpoints
//!
//! - `GET https://api.dexscreener.com/token-boosts/top/v1` — most boosted tokens
//! - `GET https://api.dexscreener.com/tokens/v1/solana/{addr1,addr2,...}` — batch pair data
//!
//! DexScreener pair fields: `priceUsd` (String!), `volume.h24`, `liquidity.usd`,
//! `priceChange.h1/h24`, `txns.h24.buys/sells`, `fdv`, `marketCap`.
//! Filter: `chainId == "solana"`.

use std::collections::HashMap;

use rust_decimal::Decimal;
use serde::Deserialize;

use crate::config::AlphaConfig;
use crate::types::{SignalSource, TokenCandidate, TokenScanner};

/// Multi-source token scanner combining Jupiter and DexScreener signals.
pub struct AlphaScanner {
    config: AlphaConfig,
    http: reqwest::Client,
}

// ── Jupiter response structs ──

#[derive(Debug, Deserialize)]
struct JupiterToken {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    symbol: String,
    #[serde(default, rename = "usdPrice")]
    usd_price: Option<f64>,
    #[serde(default)]
    liquidity: Option<f64>,
    #[serde(default)]
    fdv: Option<f64>,
    #[serde(default)]
    mcap: Option<f64>,
    #[serde(default, rename = "organicScore")]
    organic_score: Option<f64>,
    #[serde(default)]
    decimals: Option<u8>,
    #[serde(default, rename = "stats1h")]
    stats_1h: Option<JupiterStats>,
    #[serde(default, rename = "stats24h")]
    stats_24h: Option<JupiterStats>,
}

#[derive(Debug, Deserialize)]
struct JupiterStats {
    #[serde(default, rename = "priceChange")]
    price_change: Option<f64>,
    #[serde(default, rename = "buyVolume")]
    buy_volume: Option<f64>,
    #[serde(default, rename = "sellVolume")]
    sell_volume: Option<f64>,
}

// ── DexScreener response structs ──

#[derive(Debug, Deserialize)]
struct DexBoost {
    #[serde(default, rename = "chainId")]
    chain_id: String,
    #[serde(default, rename = "tokenAddress")]
    token_address: String,
}

#[derive(Debug, Deserialize)]
struct DexPair {
    #[serde(default, rename = "baseToken")]
    base_token: Option<DexBaseToken>,
    #[serde(default, rename = "priceUsd")]
    price_usd: Option<String>,
    #[serde(default)]
    volume: Option<DexVolume>,
    #[serde(default, rename = "priceChange")]
    price_change: Option<DexPriceChange>,
    #[serde(default)]
    liquidity: Option<DexLiquidity>,
    #[serde(default)]
    fdv: Option<f64>,
    #[serde(default, rename = "marketCap")]
    market_cap: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct DexBaseToken {
    #[serde(default)]
    address: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    symbol: String,
}

#[derive(Debug, Deserialize)]
struct DexVolume {
    #[serde(default)]
    h24: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct DexPriceChange {
    #[serde(default)]
    h1: Option<f64>,
    #[serde(default)]
    h24: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct DexLiquidity {
    #[serde(default)]
    usd: Option<f64>,
}

impl AlphaScanner {
    /// Create a new scanner with the given config.
    pub fn new(config: AlphaConfig) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("flowpilot-alpha/0.1")
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("failed to build reqwest client");
        Self { config, http }
    }

    /// Returns the appropriate Jupiter API base URL based on whether an API key
    /// is configured.
    fn jupiter_base_url(&self) -> &str {
        if self.config.jupiter_api_key.is_some() {
            "https://api.jup.ag"
        } else {
            "https://lite-api.jup.ag"
        }
    }

    /// Build a GET request to a Jupiter endpoint, attaching the API key header
    /// if configured.
    fn jupiter_request(&self, url: &str) -> reqwest::RequestBuilder {
        let mut req = self.http.get(url);
        if let Some(ref key) = self.config.jupiter_api_key {
            req = req.header("x-api-key", key);
        }
        req
    }

    /// Scan all 4 Jupiter Token API v2 endpoints concurrently.
    async fn scan_jupiter(&self) -> anyhow::Result<Vec<TokenCandidate>> {
        let base = self.jupiter_base_url();

        let url_trending = format!("{base}/tokens/v2/toptrending/1h");
        let url_traded = format!("{base}/tokens/v2/toptraded/1h");
        let url_organic = format!("{base}/tokens/v2/toporganicscore/1h");
        let url_recent = format!("{base}/tokens/v2/recent?limit=20");

        let (resp_trending, resp_traded, resp_organic, resp_recent) = tokio::try_join!(
            self.jupiter_request(&url_trending).send(),
            self.jupiter_request(&url_traded).send(),
            self.jupiter_request(&url_organic).send(),
            self.jupiter_request(&url_recent).send(),
        )?;

        let (tokens_trending, tokens_traded, tokens_organic, tokens_recent) = tokio::try_join!(
            resp_trending.json::<Vec<JupiterToken>>(),
            resp_traded.json::<Vec<JupiterToken>>(),
            resp_organic.json::<Vec<JupiterToken>>(),
            resp_recent.json::<Vec<JupiterToken>>(),
        )?;

        let now = chrono::Utc::now().timestamp();
        let mut candidates = Vec::new();

        let sources = [
            (tokens_trending, SignalSource::JupiterTrending),
            (tokens_traded, SignalSource::JupiterTopTraded),
            (tokens_organic, SignalSource::JupiterOrganicScore),
            (tokens_recent, SignalSource::JupiterRecent),
        ];

        for (tokens, source) in sources {
            for t in tokens {
                let volume_24h = t
                    .stats_24h
                    .as_ref()
                    .map(|s| s.buy_volume.unwrap_or(0.0) + s.sell_volume.unwrap_or(0.0))
                    .unwrap_or(0.0);
                let liquidity = t.liquidity.unwrap_or(0.0);

                // Pre-filter: convert API f64 values to Decimal for comparison against
                // the USD threshold (financial config fields).
                let liquidity_dec = Decimal::try_from(liquidity).unwrap_or(Decimal::ZERO);
                let volume_dec = Decimal::try_from(volume_24h).unwrap_or(Decimal::ZERO);
                if liquidity_dec < self.config.min_liquidity_usd
                    || volume_dec < self.config.min_volume_24h
                {
                    continue;
                }

                let price_change_1h = t
                    .stats_1h
                    .as_ref()
                    .and_then(|s| s.price_change)
                    .unwrap_or(0.0);
                let price_change_24h = t
                    .stats_24h
                    .as_ref()
                    .and_then(|s| s.price_change)
                    .unwrap_or(0.0);

                candidates.push(TokenCandidate {
                    mint: t.id,
                    symbol: t.symbol,
                    name: t.name,
                    price_usd: t.usd_price.unwrap_or(0.0),
                    price_change_1h,
                    price_change_24h,
                    volume_24h,
                    liquidity_usd: liquidity,
                    market_cap: t.mcap.or(t.fdv),
                    organic_score: t.organic_score,
                    decimals: t.decimals.unwrap_or(9),
                    source: source.clone(),
                    discovered_at: now,
                });
            }
        }

        Ok(candidates)
    }

    /// Scan DexScreener for boosted tokens, then enrich with pair data.
    async fn scan_dexscreener(&self) -> anyhow::Result<Vec<TokenCandidate>> {
        let boosts: Vec<DexBoost> = self
            .http
            .get("https://api.dexscreener.com/token-boosts/top/v1")
            .send()
            .await?
            .json()
            .await?;

        // Filter Solana-only and collect unique addresses
        let addresses: Vec<String> = boosts
            .into_iter()
            .filter(|b| b.chain_id == "solana")
            .map(|b| b.token_address)
            .collect::<Vec<_>>();

        // Deduplicate addresses while preserving order
        let mut seen = std::collections::HashSet::new();
        let unique_addresses: Vec<&str> = addresses
            .iter()
            .filter(|a| seen.insert(a.as_str()))
            .map(String::as_str)
            .collect();

        if unique_addresses.is_empty() {
            return Ok(Vec::new());
        }

        // Batch into groups of 30
        let now = chrono::Utc::now().timestamp();
        let mut candidates = Vec::new();

        for batch in unique_addresses.chunks(30) {
            let joined = batch.join(",");
            let url = format!("https://api.dexscreener.com/tokens/v1/solana/{joined}");

            let pairs: Vec<DexPair> = self.http.get(&url).send().await?.json().await?;

            // Deduplicate pairs by base token address — keep the first (highest
            // liquidity pair typically comes first from DexScreener).
            let mut seen_mints = std::collections::HashSet::new();

            for pair in pairs {
                let base = match pair.base_token {
                    Some(ref bt) if !bt.address.is_empty() => bt,
                    _ => continue,
                };

                if !seen_mints.insert(base.address.clone()) {
                    continue;
                }

                let liquidity = pair.liquidity.as_ref().and_then(|l| l.usd).unwrap_or(0.0);
                let volume_24h = pair.volume.as_ref().and_then(|v| v.h24).unwrap_or(0.0);

                // Pre-filter: convert API f64 values to Decimal for comparison against
                // the USD threshold (financial config fields).
                let liquidity_dec = Decimal::try_from(liquidity).unwrap_or(Decimal::ZERO);
                let volume_dec = Decimal::try_from(volume_24h).unwrap_or(Decimal::ZERO);
                if liquidity_dec < self.config.min_liquidity_usd
                    || volume_dec < self.config.min_volume_24h
                {
                    continue;
                }

                let price_usd = pair
                    .price_usd
                    .as_deref()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let price_change_1h = pair.price_change.as_ref().and_then(|p| p.h1).unwrap_or(0.0);
                let price_change_24h = pair
                    .price_change
                    .as_ref()
                    .and_then(|p| p.h24)
                    .unwrap_or(0.0);

                candidates.push(TokenCandidate {
                    mint: base.address.clone(),
                    symbol: base.symbol.clone(),
                    name: base.name.clone(),
                    price_usd,
                    price_change_1h,
                    price_change_24h,
                    volume_24h,
                    liquidity_usd: liquidity,
                    market_cap: pair.market_cap.or(pair.fdv),
                    organic_score: None,
                    decimals: 9,
                    source: SignalSource::DexScreenerBoosted,
                    discovered_at: now,
                });
            }
        }

        Ok(candidates)
    }
}

#[async_trait::async_trait]
impl TokenScanner for AlphaScanner {
    async fn scan(&self) -> anyhow::Result<Vec<TokenCandidate>> {
        let (jup_result, dex_result) = tokio::join!(self.scan_jupiter(), self.scan_dexscreener());

        let mut all_candidates: Vec<TokenCandidate> = Vec::new();

        match jup_result {
            Ok(tokens) => {
                tracing::info!(count = tokens.len(), "Jupiter scan complete");
                all_candidates.extend(tokens);
            }
            Err(e) => {
                tracing::error!(error = %e, "Jupiter scan failed");
            }
        }

        match dex_result {
            Ok(tokens) => {
                tracing::info!(count = tokens.len(), "DexScreener scan complete");
                all_candidates.extend(tokens);
            }
            Err(e) => {
                tracing::error!(error = %e, "DexScreener scan failed");
            }
        }

        // Deduplicate by mint address: keep the candidate with higher
        // price_change_1h when there are duplicates.
        let mut deduped: HashMap<String, TokenCandidate> = HashMap::new();
        for candidate in all_candidates {
            deduped
                .entry(candidate.mint.clone())
                .and_modify(|existing| {
                    if candidate.price_change_1h.abs() > existing.price_change_1h.abs() {
                        *existing = candidate.clone();
                    }
                })
                .or_insert(candidate);
        }

        let mut candidates: Vec<TokenCandidate> = deduped.into_values().collect();

        if candidates.is_empty() {
            return Ok(candidates);
        }

        // Compute volume percentile ranks for scoring.
        // Sort volumes ascending to assign ranks.
        let mut sorted_volumes: Vec<f64> = candidates.iter().map(|c| c.volume_24h).collect();
        sorted_volumes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = sorted_volumes.len() as f64;

        // Pre-compute scores for each candidate.
        let scores: Vec<f64> = candidates
            .iter()
            .map(|c| {
                let pos = sorted_volumes
                    .iter()
                    .position(|&v| v >= c.volume_24h)
                    .unwrap_or(0);
                let volume_rank = if n > 1.0 {
                    (pos as f64) / (n - 1.0) * 100.0
                } else {
                    50.0
                };
                composite_score(c, volume_rank)
            })
            .collect();

        // Create index-based sort to avoid borrowing issues.
        let mut indices: Vec<usize> = (0..candidates.len()).collect();
        indices.sort_by(|&a, &b| {
            scores[b]
                .partial_cmp(&scores[a])
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Reorder candidates by sorted indices.
        let sorted: Vec<TokenCandidate> =
            indices.into_iter().map(|i| candidates[i].clone()).collect();
        candidates = sorted;

        candidates.truncate(20);

        tracing::info!(
            count = candidates.len(),
            "Scan complete — top candidates selected"
        );

        Ok(candidates)
    }
}

/// Compute composite ranking score for a token candidate.
fn composite_score(candidate: &TokenCandidate, volume_rank: f64) -> f64 {
    let price_component = candidate.price_change_1h.abs() * 0.4;
    let organic_component = candidate.organic_score.unwrap_or(50.0) / 100.0 * 0.3 * 100.0;
    let volume_component = volume_rank * 0.3;
    price_component + organic_component + volume_component
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SignalSource;

    fn make_candidate(
        mint: &str,
        price_change_1h: f64,
        volume_24h: f64,
        organic_score: Option<f64>,
    ) -> TokenCandidate {
        TokenCandidate {
            mint: mint.to_string(),
            symbol: "TST".to_string(),
            name: "Test Token".to_string(),
            price_usd: 1.0,
            price_change_1h,
            price_change_24h: 0.0,
            volume_24h,
            liquidity_usd: 50_000.0,
            market_cap: None,
            organic_score,
            decimals: 9,
            source: SignalSource::JupiterTrending,
            discovered_at: 1_700_000_000,
        }
    }

    // ── composite_score ────────────────────────────────────────────────────

    #[test]
    fn composite_score_balanced_inputs() {
        // price_change_1h = 10 → price_component = 10 * 0.4 = 4.0
        // organic_score = 100 → organic_component = 100/100 * 0.3 * 100 = 30.0
        // volume_rank = 100 → volume_component = 100 * 0.3 = 30.0
        // expected total = 64.0
        let c = make_candidate("MINT1", 10.0, 1_000.0, Some(100.0));
        let score = composite_score(&c, 100.0);
        assert!((score - 64.0).abs() < 1e-9, "expected 64.0, got {score}");
    }

    #[test]
    fn composite_score_zero_organic() {
        // organic_score = None → falls back to 50.0
        // organic_component = 50/100 * 0.3 * 100 = 15.0
        // price_change_1h = 0 → price_component = 0.0
        // volume_rank = 0 → volume_component = 0.0
        // expected total = 15.0
        let c = make_candidate("MINT2", 0.0, 500.0, None);
        let score = composite_score(&c, 0.0);
        assert!(
            (score - 15.0).abs() < 1e-9,
            "expected 15.0 fallback for None organic, got {score}"
        );
    }

    // ── dedup_keeps_highest_change ─────────────────────────────────────────
    // The deduplication logic lives inside `scan()` which calls external APIs,
    // so we reproduce the same logic inline to unit-test it in isolation.

    #[test]
    fn dedup_keeps_highest_change() {
        let c1 = make_candidate("SAME_MINT", 5.0, 100_000.0, Some(60.0));
        let c2 = make_candidate("SAME_MINT", 20.0, 80_000.0, Some(40.0)); // bigger |price_change_1h|

        let all_candidates = vec![c1, c2];

        // Reproduce the dedup logic from AlphaScanner::scan
        let mut deduped: HashMap<String, TokenCandidate> = HashMap::new();
        for candidate in all_candidates {
            deduped
                .entry(candidate.mint.clone())
                .and_modify(|existing| {
                    if candidate.price_change_1h.abs() > existing.price_change_1h.abs() {
                        *existing = candidate.clone();
                    }
                })
                .or_insert(candidate);
        }

        assert_eq!(deduped.len(), 1, "should deduplicate to a single entry");
        let kept = &deduped["SAME_MINT"];
        assert!(
            (kept.price_change_1h - 20.0).abs() < f64::EPSILON,
            "should keep the candidate with larger |price_change_1h|, got {}",
            kept.price_change_1h
        );
    }
}
