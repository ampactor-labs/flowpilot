//! Multi-source token scanner (Jupiter Token API v2 + DexScreener).
//!
//! Scans five data sources concurrently for trending, high-momentum tokens on
//! Solana, deduplicates by mint, applies pre-filters, scores each candidate,
//! and returns the top 20 sorted by signal score.
//!
//! ## Data Sources
//!
//! 1. Jupiter top trending (1h)
//! 2. Jupiter top organic score (1h)
//! 3. Jupiter top traded (1h)
//! 4. Jupiter recently listed
//! 5. DexScreener boosted tokens (Solana only)

use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;

use crate::config::EdgeConfig;
use crate::scoring;
use crate::types::{EdgeCandidate, SignalSource, TokenScanner};

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Multi-source token scanner combining Jupiter and DexScreener signals.
pub struct EdgeScanner {
    config: EdgeConfig,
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
    #[serde(default, rename = "holderCount")]
    holder_count: Option<u64>,
    #[serde(default)]
    decimals: Option<u8>,
    #[serde(default)]
    audit: Option<JupiterAudit>,
    #[serde(default, rename = "stats5m")]
    stats_5m: Option<JupiterStats>,
    #[serde(default, rename = "stats1h")]
    stats_1h: Option<JupiterStats>,
    #[allow(dead_code)]
    #[serde(default, rename = "stats6h")]
    stats_6h: Option<JupiterStats>,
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

#[derive(Debug, Deserialize)]
struct JupiterAudit {
    #[serde(default, rename = "mintAuthorityDisabled")]
    mint_authority_disabled: Option<bool>,
    #[serde(default, rename = "freezeAuthorityDisabled")]
    freeze_authority_disabled: Option<bool>,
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

impl EdgeScanner {
    /// Create a new scanner with the given config.
    pub fn new(config: EdgeConfig) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("flowpilot-edge/0.1")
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
    /// if configured, with a 10-second timeout.
    fn jupiter_request(&self, url: &str) -> reqwest::RequestBuilder {
        let mut req = self.http.get(url).timeout(HTTP_TIMEOUT);
        if let Some(ref key) = self.config.jupiter_api_key {
            req = req.header("x-api-key", key);
        }
        req
    }

    /// Fetch and parse a Jupiter token list endpoint. Returns empty vec on failure.
    async fn fetch_jupiter_tokens(&self, url: &str, label: &str) -> Vec<JupiterToken> {
        match self.jupiter_request(url).send().await {
            Ok(resp) => match resp.json::<Vec<JupiterToken>>().await {
                Ok(tokens) => {
                    tracing::info!(count = tokens.len(), source = label, "Jupiter fetch OK");
                    tokens
                }
                Err(e) => {
                    tracing::warn!(error = %e, source = label, "Jupiter JSON parse failed");
                    Vec::new()
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, source = label, "Jupiter request failed");
                Vec::new()
            }
        }
    }

    /// Map a Jupiter token to an EdgeCandidate with the given signal source.
    fn jupiter_to_candidate(
        &self,
        t: &JupiterToken,
        source: SignalSource,
        now: i64,
    ) -> EdgeCandidate {
        let volume_24h = t
            .stats_24h
            .as_ref()
            .map(|s| s.buy_volume.unwrap_or(0.0) + s.sell_volume.unwrap_or(0.0))
            .unwrap_or(0.0);

        let buy_pressure_1h = t.stats_1h.as_ref().and_then(|s| {
            let buy = s.buy_volume.unwrap_or(0.0);
            let sell = s.sell_volume.unwrap_or(0.0);
            let total = buy + sell;
            if total > 0.0 { Some(buy / total) } else { None }
        });

        let price_change_5m = t
            .stats_5m
            .as_ref()
            .and_then(|s| s.price_change)
            .unwrap_or(0.0);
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

        EdgeCandidate {
            mint: t.id.clone(),
            symbol: t.symbol.clone(),
            name: t.name.clone(),
            price_usd: t.usd_price.unwrap_or(0.0),
            price_change_5m,
            price_change_1h,
            price_change_24h,
            volume_24h,
            liquidity_usd: t.liquidity.unwrap_or(0.0),
            market_cap: t.mcap.or(t.fdv),
            organic_score: t.organic_score,
            holder_count: t.holder_count,
            audit_mint_disabled: t.audit.as_ref().and_then(|a| a.mint_authority_disabled),
            audit_freeze_disabled: t.audit.as_ref().and_then(|a| a.freeze_authority_disabled),
            source,
            signal_score: 0.0,
            discovered_at: now,
            decimals: t.decimals.unwrap_or(9),
            buy_pressure_1h,
        }
    }

    /// Scan all 4 Jupiter Token API v2 endpoints concurrently.
    async fn scan_jupiter(&self) -> Vec<EdgeCandidate> {
        let base = self.jupiter_base_url();

        let url_trending = format!("{base}/tokens/v2/toptrending/1h?limit=20");
        let url_organic = format!("{base}/tokens/v2/toporganicscore/1h?limit=20");
        let url_traded = format!("{base}/tokens/v2/toptraded/1h?limit=20");
        let url_recent = format!("{base}/tokens/v2/recent?limit=20");

        let (trending, organic, traded, recent) = tokio::join!(
            self.fetch_jupiter_tokens(&url_trending, "trending"),
            self.fetch_jupiter_tokens(&url_organic, "organic"),
            self.fetch_jupiter_tokens(&url_traded, "traded"),
            self.fetch_jupiter_tokens(&url_recent, "recent"),
        );

        let now = chrono::Utc::now().timestamp();
        let mut candidates = Vec::new();

        let sources = [
            (trending, SignalSource::JupiterTrending),
            (organic, SignalSource::JupiterOrganicScore),
            (traded, SignalSource::JupiterTopTraded),
            (recent, SignalSource::JupiterRecent),
        ];

        for (tokens, source) in sources {
            for t in &tokens {
                candidates.push(self.jupiter_to_candidate(t, source.clone(), now));
            }
        }

        candidates
    }

    /// Scan DexScreener for boosted tokens, then enrich with pair data.
    async fn scan_dexscreener(&self) -> Vec<EdgeCandidate> {
        let boosts = match self
            .http
            .get("https://api.dexscreener.com/token-boosts/top/v1")
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
        {
            Ok(resp) => match resp.json::<Vec<DexBoost>>().await {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(error = %e, "DexScreener boosts JSON parse failed");
                    return Vec::new();
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "DexScreener boosts request failed");
                return Vec::new();
            }
        };

        // Filter Solana-only and deduplicate addresses
        let mut seen = std::collections::HashSet::new();
        let addresses: Vec<String> = boosts
            .into_iter()
            .filter(|b| b.chain_id == "solana")
            .filter(|b| seen.insert(b.token_address.clone()))
            .map(|b| b.token_address)
            .collect();

        if addresses.is_empty() {
            return Vec::new();
        }

        // Batch lookup via DexScreener pairs endpoint (up to 30 per request)
        let now = chrono::Utc::now().timestamp();
        let mut candidates = Vec::new();

        for batch in addresses.chunks(30) {
            let joined = batch.join(",");
            let url = format!("https://api.dexscreener.com/tokens/v1/solana/{joined}");

            let pairs: Vec<DexPair> = match self.http.get(&url).timeout(HTTP_TIMEOUT).send().await {
                Ok(resp) => match resp.json().await {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(error = %e, "DexScreener pairs JSON parse failed");
                        continue;
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, "DexScreener pairs request failed");
                    continue;
                }
            };

            // Deduplicate pairs by base token address — keep the first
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

                candidates.push(EdgeCandidate {
                    mint: base.address.clone(),
                    symbol: base.symbol.clone(),
                    name: base.name.clone(),
                    price_usd,
                    price_change_5m: 0.0, // DexScreener doesn't provide 5m
                    price_change_1h,
                    price_change_24h,
                    volume_24h,
                    liquidity_usd: liquidity,
                    market_cap: pair.market_cap.or(pair.fdv),
                    organic_score: None,
                    holder_count: None,
                    audit_mint_disabled: None,
                    audit_freeze_disabled: None,
                    source: SignalSource::DexScreenerBoosted,
                    signal_score: 0.0,
                    discovered_at: now,
                    decimals: if base.address.ends_with("pump") { 6 } else { 9 },
                    buy_pressure_1h: None, // DexScreener doesn't provide buy/sell split
                });
            }
        }

        tracing::info!(count = candidates.len(), "DexScreener scan complete");
        candidates
    }

    /// Scan DexScreener latest token profiles for freshly listed tokens.
    /// Catches pump.fun graduated tokens before they appear on trending lists.
    async fn scan_dexscreener_new_listings(&self) -> Vec<EdgeCandidate> {
        #[derive(Debug, Deserialize)]
        struct NewProfile {
            #[serde(default, rename = "chainId")]
            chain_id: String,
            #[serde(default, rename = "tokenAddress")]
            token_address: String,
        }

        let profiles: Vec<NewProfile> = match self
            .http
            .get("https://api.dexscreener.com/token-profiles/latest/v1")
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
        {
            Ok(resp) => match resp.json().await {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(error = %e, "DexScreener new listings JSON parse failed");
                    return Vec::new();
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "DexScreener new listings request failed");
                return Vec::new();
            }
        };

        // Filter Solana tokens only, deduplicate
        let mut seen = std::collections::HashSet::new();
        let addresses: Vec<String> = profiles
            .into_iter()
            .filter(|p| p.chain_id == "solana")
            .filter(|p| seen.insert(p.token_address.clone()))
            .map(|p| p.token_address)
            .take(30)
            .collect();

        if addresses.is_empty() {
            return Vec::new();
        }

        // Enrich via DexScreener pairs endpoint
        let now = chrono::Utc::now().timestamp();
        let mut candidates = Vec::new();

        for batch in addresses.chunks(30) {
            let joined = batch.join(",");
            let url = format!("https://api.dexscreener.com/tokens/v1/solana/{joined}");

            let pairs: Vec<DexPair> = match self.http.get(&url).timeout(HTTP_TIMEOUT).send().await {
                Ok(resp) => match resp.json().await {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(error = %e, "DexScreener new listing pairs parse failed");
                        continue;
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, "DexScreener new listing pairs request failed");
                    continue;
                }
            };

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

                candidates.push(EdgeCandidate {
                    mint: base.address.clone(),
                    symbol: base.symbol.clone(),
                    name: base.name.clone(),
                    price_usd,
                    price_change_5m: 0.0,
                    price_change_1h,
                    price_change_24h,
                    volume_24h,
                    liquidity_usd: liquidity,
                    market_cap: pair.market_cap.or(pair.fdv),
                    organic_score: None,
                    holder_count: None,
                    audit_mint_disabled: None,
                    audit_freeze_disabled: None,
                    source: SignalSource::DexScreenerNewListing,
                    signal_score: 0.0,
                    discovered_at: now,
                    decimals: if base.address.ends_with("pump") { 6 } else { 9 },
                    buy_pressure_1h: None,
                });
            }
        }

        tracing::info!(
            count = candidates.len(),
            "DexScreener new listings scan complete"
        );
        candidates
    }

    /// Enrich a list of mint addresses via DexScreener pairs API.
    ///
    /// Reuses the same enrichment pipeline as `scan_dexscreener_new_listings()`.
    /// Returns fully-populated `EdgeCandidate`s tagged with the given `source`.
    /// Mints that fail enrichment (no DexScreener data) are silently skipped.
    pub async fn enrich_mints(
        &self,
        mints: Vec<String>,
        source: SignalSource,
    ) -> Vec<EdgeCandidate> {
        if mints.is_empty() {
            return Vec::new();
        }

        let now = chrono::Utc::now().timestamp();
        let mut candidates = Vec::new();

        for batch in mints.chunks(30) {
            let joined = batch.join(",");
            let url = format!("https://api.dexscreener.com/tokens/v1/solana/{joined}");

            let pairs: Vec<DexPair> = match self.http.get(&url).timeout(HTTP_TIMEOUT).send().await {
                Ok(resp) => match resp.json().await {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(error = %e, "enrich_mints: DexScreener pairs parse failed");
                        continue;
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, "enrich_mints: DexScreener pairs request failed");
                    continue;
                }
            };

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

                candidates.push(EdgeCandidate {
                    mint: base.address.clone(),
                    symbol: base.symbol.clone(),
                    name: base.name.clone(),
                    price_usd,
                    price_change_5m: 0.0,
                    price_change_1h,
                    price_change_24h,
                    volume_24h,
                    liquidity_usd: liquidity,
                    market_cap: pair.market_cap.or(pair.fdv),
                    organic_score: None,
                    holder_count: None,
                    audit_mint_disabled: None,
                    audit_freeze_disabled: None,
                    source: source.clone(),
                    signal_score: 0.0,
                    discovered_at: now,
                    decimals: if base.address.ends_with("pump") { 6 } else { 9 },
                    buy_pressure_1h: None,
                });
            }
        }

        tracing::info!(
            count = candidates.len(),
            requested = mints.len(),
            source = ?source,
            "enrich_mints complete"
        );
        candidates
    }
}

#[async_trait::async_trait]
impl TokenScanner for EdgeScanner {
    async fn scan(&self) -> anyhow::Result<Vec<EdgeCandidate>> {
        let (jup_candidates, dex_candidates, new_listing_candidates) = tokio::join!(
            self.scan_jupiter(),
            self.scan_dexscreener(),
            self.scan_dexscreener_new_listings()
        );

        tracing::info!(
            jupiter = jup_candidates.len(),
            dexscreener = dex_candidates.len(),
            new_listings = new_listing_candidates.len(),
            "Raw scan results"
        );

        let all_candidates = jup_candidates
            .into_iter()
            .chain(dex_candidates)
            .chain(new_listing_candidates);

        // Deduplicate by mint — keep candidate with higher organic_score
        let mut deduped: HashMap<String, EdgeCandidate> = HashMap::new();
        for candidate in all_candidates {
            deduped
                .entry(candidate.mint.clone())
                .and_modify(|existing| {
                    let new_score = candidate.organic_score.unwrap_or(-1.0);
                    let old_score = existing.organic_score.unwrap_or(-1.0);
                    if new_score > old_score {
                        *existing = candidate.clone();
                    }
                })
                .or_insert(candidate);
        }

        // Pre-filter: liquidity and volume thresholds
        let mut candidates: Vec<EdgeCandidate> = deduped
            .into_values()
            .filter(|c| {
                c.liquidity_usd >= self.config.min_liquidity_usd
                    && c.volume_24h >= self.config.min_volume_24h
            })
            .collect();

        // Score each candidate
        for c in &mut candidates {
            c.signal_score = scoring::score_candidate(c);
        }

        // Sort by signal_score descending
        candidates.sort_by(|a, b| {
            b.signal_score
                .partial_cmp(&a.signal_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Truncate to top 20
        candidates.truncate(20);

        tracing::info!(
            count = candidates.len(),
            "Scan complete — top candidates selected"
        );

        Ok(candidates)
    }
}
