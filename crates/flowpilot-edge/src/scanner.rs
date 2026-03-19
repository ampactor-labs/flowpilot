//! Multi-source token scanner (Jupiter Token API v2 + DexScreener).
//!
//! Scans four data sources concurrently for trending, high-momentum tokens on
//! Solana, deduplicates by mint, applies pre-filters, scores each candidate,
//! and returns the top 20 sorted by signal score.
//!
//! ## Data Sources
//!
//! 1. Jupiter top organic score (1h)
//! 2. Jupiter top traded (1h)
//! 3. Jupiter recently listed
//! 4. DexScreener boosted tokens (Solana only)

use std::collections::HashMap;
use std::time::Duration;

use rust_decimal::Decimal;
use serde::Deserialize;

use crate::config::EdgeConfig;
use crate::scoring;
use crate::types::{EdgeCandidate, SignalSource, TokenScanner, detect_token_decimals};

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
            .unwrap_or_else(|_| reqwest::Client::new());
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
            creation_timestamp: None,
        }
    }

    /// Scan all 3 Jupiter Token API v2 endpoints concurrently.
    async fn scan_jupiter(&self) -> Vec<EdgeCandidate> {
        let base = self.jupiter_base_url();

        let url_organic = format!("{base}/tokens/v2/toporganicscore/1h?limit=20");
        let url_traded = format!("{base}/tokens/v2/toptraded/1h?limit=20");
        let url_recent = format!("{base}/tokens/v2/recent?limit=20");

        let (organic, traded, recent) = tokio::join!(
            self.fetch_jupiter_tokens(&url_organic, "organic"),
            self.fetch_jupiter_tokens(&url_traded, "traded"),
            self.fetch_jupiter_tokens(&url_recent, "recent"),
        );

        let now = chrono::Utc::now().timestamp();
        let mut candidates = Vec::new();

        let sources = [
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
            Ok(resp) => {
                if !resp.status().is_success() {
                    tracing::warn!(status = %resp.status(), "DexScreener boosts HTTP error");
                    return Vec::new();
                }
                match resp.json::<Vec<DexBoost>>().await {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::warn!(error = %e, "DexScreener boosts JSON parse failed");
                        return Vec::new();
                    }
                }
            }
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
                Ok(resp) => {
                    if !resp.status().is_success() {
                        tracing::warn!(status = %resp.status(), "DexScreener pairs HTTP error");
                        continue;
                    }
                    match resp.json().await {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!(error = %e, "DexScreener pairs JSON parse failed");
                            continue;
                        }
                    }
                }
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
                    decimals: detect_token_decimals(&base.address),
                    buy_pressure_1h: None, // DexScreener doesn't provide buy/sell split
                    creation_timestamp: None,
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
                    decimals: detect_token_decimals(&base.address),
                    buy_pressure_1h: None,
                    creation_timestamp: None,
                });
            }
        }

        tracing::info!(
            count = candidates.len(),
            "DexScreener new listings scan complete"
        );
        candidates
    }

    /// Micro-budget scanner: skips Jupiter and DexScreener boosted endpoints,
    /// focuses on fresh new-listing micro-cap tokens only, then filters by
    /// market cap and token age.
    async fn scan_micro(&self) -> Vec<EdgeCandidate> {
        // Only new listings — boosted tokens are paid promotions that
        // correlate with wanting exit liquidity, not genuine momentum.
        let new_listing_candidates = self.scan_dexscreener_new_listings().await;

        let max_mcap = self.config.scanner_max_mcap_usd;
        let max_age_secs = (self.config.scanner_max_age_hours * 3600.0) as i64;
        let now = chrono::Utc::now().timestamp();

        let candidates: Vec<EdgeCandidate> = new_listing_candidates
            .into_iter()
            .filter(|c| c.market_cap.is_none_or(|mc| mc < max_mcap))
            .filter(|c| {
                c.creation_timestamp
                    .is_none_or(|ts| (now - ts) < max_age_secs)
            })
            .collect();

        tracing::info!(
            count = candidates.len(),
            max_mcap,
            max_age_secs,
            "Micro scan filtered candidates"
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
                    decimals: detect_token_decimals(&base.address),
                    buy_pressure_1h: None,
                    creation_timestamp: None,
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
        let all_candidates: Vec<EdgeCandidate> = if self.config.scanner_micro_mode {
            self.scan_micro().await
        } else {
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

            jup_candidates
                .into_iter()
                .chain(dex_candidates)
                .chain(new_listing_candidates)
                .collect()
        };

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

        // Pre-filter: liquidity and volume thresholds.
        // EdgeCandidate stores raw API f64 values; convert to Decimal to compare
        // against the financial config thresholds.
        let mut candidates: Vec<EdgeCandidate> = deduped
            .into_values()
            .filter(|c| {
                let liq = Decimal::try_from(c.liquidity_usd).unwrap_or(Decimal::ZERO);
                let vol = Decimal::try_from(c.volume_24h).unwrap_or(Decimal::ZERO);
                liq >= self.config.min_liquidity_usd && vol >= self.config.min_volume_24h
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SignalSource;

    fn make_config() -> EdgeConfig {
        EdgeConfig {
            enabled: true,
            scan_interval_secs: 300,
            fast_tick_secs: 15,
            telegram_summary_interval_ticks: 20,
            max_positions: 4,
            seed_budget_usd: rust_decimal_macros::dec!(100),
            compound_profits: true,
            min_position_usd: rust_decimal_macros::dec!(5),
            max_position_usd: rust_decimal_macros::dec!(500),
            wallet_discovery_enabled: false,
            wallet_discovery_top_n: 10,
            wallet_discovery_refresh_hours: 4,
            max_position_liquidity_pct: 2.0,
            target_position_usd: rust_decimal::Decimal::ZERO,
            min_positions: 2,
            max_positions_cap: 20,
            min_exit_order_usd: rust_decimal_macros::dec!(5),
            min_signal_score: 0.3,
            scanner_min_signal_score: 0.70,
            min_liquidity_usd: rust_decimal_macros::dec!(10_000),
            min_volume_24h: rust_decimal_macros::dec!(5_000),
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: rust_decimal_macros::dec!(15),
            pumpfun_trailing_stop_pct: rust_decimal_macros::dec!(20),
            take_profit_tier1_pct: rust_decimal_macros::dec!(50),
            take_profit_tier2_pct: rust_decimal_macros::dec!(100),
            take_profit_tier3_pct: rust_decimal_macros::dec!(200),
            pump_take_profit_tier1_pct: rust_decimal_macros::dec!(50),
            pump_take_profit_tier2_pct: rust_decimal_macros::dec!(150),
            pump_take_profit_tier3_pct: rust_decimal_macros::dec!(400),
            tp_fee_buffer_pct: rust_decimal_macros::dec!(3),
            max_position_age_hours: 48,
            hard_stop_loss_pct: rust_decimal_macros::dec!(20),
            daily_summary_hour_utc: 0,
            circuit_breaker_pct: rust_decimal_macros::dec!(20),
            slippage_entry_bps: 100,
            slippage_exit_bps: 200,
            slippage_emergency_bps: 500,
            trigger_slippage_bps: 200,
            trigger_order_expiry_hours: 24,
            shield_block_severity: "warn".to_string(),
            copy_trade_enabled: false,
            copy_wallets: vec![],
            copy_fixed_amount_usd: rust_decimal_macros::dec!(10),
            min_token_age_hours: 1.0,
            min_sol_reserve: rust_decimal_macros::dec!(0.01),
            gas_topup_enabled: false,
            est_sol_per_trade: rust_decimal_macros::dec!(0.005),
            gas_topup_runway_trades: 5,
            paper_mode: true,
            jupiter_api_key: None,
            helius_api_key: None,
            data_dir: "/tmp/test-scanner".to_string(),
            jito_enabled: false,
            jito_tip_lamports: 100_000,
            jito_max_retries: 3,
            scout_buy_usd: rust_decimal_macros::dec!(2),
            dev_intel_enabled: false,
            holder_intel_enabled: false,
            max_creator_deploys_24h: 5,
            max_top1_holder_pct: 30.0,
            stagnation_exit_after_mins: 120,
            stagnation_exit_threshold_pct: rust_decimal_macros::dec!(5),
            deploy_reserve_pct: rust_decimal_macros::dec!(10),
            max_entries_per_scan: 2,
            loss_cooldown_secs: 120,
            est_round_trip_fee_usd: rust_decimal_macros::dec!(1.50),
            smart_money_confirmation_multiplier: 1.5,
            smart_money_cache_ttl_secs: 600,
            wallet_discovery_timeframe: 7,
            wallet_min_win_rate: 0.50,
            solana_tracker_api_key: None,
            moralis_api_key: None,
            curve_trading_enabled: false,
            curve_scout_buy_sol: rust_decimal_macros::dec!(0.005),
            curve_scale_in_sol: rust_decimal_macros::dec!(0.03),
            curve_min_velocity_sol_5m: 0.5,
            curve_min_unique_buyers: 3,
            curve_max_tracked_tokens: 50,
            curve_tracking_window_secs: 300,
            curve_min_bonding_pct: 30.0,
            curve_max_bonding_pct: 70.0,
            dump_detect_enabled: true,
            dump_sell_threshold_pct: 5.0,
            dump_pattern_window_secs: 60,
            max_bundler_pct: 30.0,
            copy_trade_poll_interval_secs: 60,
            copy_trade_max_wallets_per_cycle: 5,
            adaptive_drawdown_scaling: true,
            kelly_enabled: false,
            kelly_min_trades: 10,
            adaptive_wallets: false,
            adaptive_wallet_min_entries: 3,
            adaptive_source_weights: false,
            adaptive_source_min_trades: 20,
            scout_pre_screen: true,
            wave_analysis_enabled: false,
            wave_observation_secs: 5,
            wave_min_kol_pct: 15.0,
            wave_max_sniper_pct: 60.0,
            scanner_micro_mode: false,
            scanner_max_mcap_usd: 500_000.0,
            scanner_max_age_hours: 2.0,
            tier1_reserved_slots: 3,
            quick_profit_pct: rust_decimal_macros::dec!(15.0),
            quick_profit_min_age_secs: 120,
            scout_stagnation_secs: 180,
            helius_ws_enabled: false,
            stagnation_exit_secs: None,
            tp_sell_pct_tier1: 40,
            tp_sell_pct_tier2: 30,
            tp_sell_pct_tier3: 30,
            stagnation_volume_decay_pct: 50.0,
            daily_loss_limit_pct: None,
            scout_buy_pct: None,
            max_sniper_markup_pct: 40.0,
        }
    }

    fn make_jupiter_token(id: &str, symbol: &str) -> JupiterToken {
        JupiterToken {
            id: id.to_string(),
            name: format!("{symbol} Token"),
            symbol: symbol.to_string(),
            usd_price: Some(1.23),
            liquidity: Some(50_000.0),
            fdv: Some(1_000_000.0),
            mcap: Some(800_000.0),
            organic_score: Some(75.0),
            holder_count: Some(500),
            decimals: Some(9),
            audit: Some(JupiterAudit {
                mint_authority_disabled: Some(true),
                freeze_authority_disabled: Some(true),
            }),
            stats_5m: Some(JupiterStats {
                price_change: Some(2.5),
                buy_volume: Some(10_000.0),
                sell_volume: Some(5_000.0),
            }),
            stats_1h: Some(JupiterStats {
                price_change: Some(8.0),
                buy_volume: Some(80_000.0),
                sell_volume: Some(40_000.0),
            }),
            stats_6h: None,
            stats_24h: Some(JupiterStats {
                price_change: Some(25.0),
                buy_volume: Some(300_000.0),
                sell_volume: Some(200_000.0),
            }),
        }
    }

    #[test]
    fn jupiter_to_candidate_maps_all_fields() {
        let scanner = EdgeScanner::new(make_config());
        let token = make_jupiter_token("MINT123", "TKN");
        let now = 1700000000;

        let candidate =
            scanner.jupiter_to_candidate(&token, SignalSource::JupiterOrganicScore, now);

        assert_eq!(candidate.mint, "MINT123");
        assert_eq!(candidate.symbol, "TKN");
        assert_eq!(candidate.name, "TKN Token");
        assert!((candidate.price_usd - 1.23).abs() < 1e-9);
        assert!((candidate.liquidity_usd - 50_000.0).abs() < 1e-9);
        assert_eq!(candidate.market_cap, Some(800_000.0)); // mcap preferred over fdv
        assert_eq!(candidate.organic_score, Some(75.0));
        assert_eq!(candidate.holder_count, Some(500));
        assert_eq!(candidate.decimals, 9);
        assert_eq!(candidate.audit_mint_disabled, Some(true));
        assert_eq!(candidate.audit_freeze_disabled, Some(true));
        assert_eq!(candidate.discovered_at, now);
        assert_eq!(candidate.source, SignalSource::JupiterOrganicScore);
    }

    #[test]
    fn jupiter_to_candidate_volume_24h_sums_buy_and_sell() {
        let scanner = EdgeScanner::new(make_config());
        let token = make_jupiter_token("MINT1", "A");
        let now = 0;

        let candidate = scanner.jupiter_to_candidate(&token, SignalSource::JupiterTopTraded, now);

        // buy_volume=300_000 + sell_volume=200_000 = 500_000
        assert!((candidate.volume_24h - 500_000.0).abs() < 1e-9);
    }

    #[test]
    fn jupiter_to_candidate_buy_pressure_ratio() {
        let scanner = EdgeScanner::new(make_config());
        let token = make_jupiter_token("MINT1", "A");
        let now = 0;

        let candidate =
            scanner.jupiter_to_candidate(&token, SignalSource::JupiterOrganicScore, now);

        // 1h buy_volume=80_000, sell_volume=40_000, total=120_000
        // buy_pressure = 80_000/120_000 = 0.6667
        let bp = candidate.buy_pressure_1h.unwrap();
        assert!(
            (bp - 0.6667).abs() < 0.001,
            "buy pressure should be ~0.667, got {bp}"
        );
    }

    #[test]
    fn jupiter_to_candidate_missing_stats_defaults() {
        let scanner = EdgeScanner::new(make_config());
        let token = JupiterToken {
            id: "BARE".to_string(),
            name: String::new(),
            symbol: "BARE".to_string(),
            usd_price: None,
            liquidity: None,
            fdv: None,
            mcap: None,
            organic_score: None,
            holder_count: None,
            decimals: None,
            audit: None,
            stats_5m: None,
            stats_1h: None,
            stats_6h: None,
            stats_24h: None,
        };

        let candidate = scanner.jupiter_to_candidate(&token, SignalSource::JupiterRecent, 0);

        assert_eq!(candidate.price_usd, 0.0);
        assert_eq!(candidate.liquidity_usd, 0.0);
        assert_eq!(candidate.volume_24h, 0.0);
        assert_eq!(candidate.price_change_5m, 0.0);
        assert_eq!(candidate.price_change_1h, 0.0);
        assert_eq!(candidate.price_change_24h, 0.0);
        assert!(candidate.buy_pressure_1h.is_none());
        assert!(candidate.organic_score.is_none());
        assert_eq!(candidate.decimals, 9); // default
        assert!(candidate.market_cap.is_none());
    }

    #[test]
    fn jupiter_to_candidate_fdv_fallback_when_no_mcap() {
        let scanner = EdgeScanner::new(make_config());
        let mut token = make_jupiter_token("MINT1", "A");
        token.mcap = None;
        token.fdv = Some(2_000_000.0);

        let candidate = scanner.jupiter_to_candidate(&token, SignalSource::JupiterRecent, 0);

        assert_eq!(candidate.market_cap, Some(2_000_000.0));
    }

    #[test]
    fn jupiter_base_url_with_and_without_api_key() {
        let mut config = make_config();
        config.jupiter_api_key = None;
        let scanner = EdgeScanner::new(config);
        assert_eq!(scanner.jupiter_base_url(), "https://lite-api.jup.ag");

        let mut config2 = make_config();
        config2.jupiter_api_key = Some("test-key".to_string());
        let scanner2 = EdgeScanner::new(config2);
        assert_eq!(scanner2.jupiter_base_url(), "https://api.jup.ag");
    }
}
