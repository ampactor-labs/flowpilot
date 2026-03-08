//! Unified intelligence report for pump.fun candidate tokens.
//!
//! Every intel module enriches a shared `IntelReport`. Scoring, safety gating,
//! and position management all read from it. No component duplicates another's work.

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::dev_intel;
use crate::holder_intel;
use crate::solana_tracker::SolanaTrackerClient;

/// Unified intelligence report for a candidate token.
/// Every intel module enriches this shared struct.
/// Scoring, safety gating, and position management all read from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntelReport {
    /// Token mint address.
    pub mint: String,

    // ── dev_intel.rs ──
    /// Creator/deployer wallet address.
    pub creator: Option<String>,
    /// Number of token deployments by creator in last 24h.
    pub creator_deploy_count_24h: u32,
    /// Number of previous tokens by creator that dumped within 1h.
    pub creator_prev_rug_count: u32,
    /// Creator wallet age in hours.
    pub creator_wallet_age_hours: f64,

    // ── holder_intel.rs ──
    /// Percentage of supply held by top holder.
    pub top1_holder_pct: f64,
    /// Percentage of supply held by top 5 holders.
    pub top5_holder_pct: f64,
    /// Percentage of supply held by top 10 holders.
    pub top10_holder_pct: f64,
    /// Total number of unique holders.
    pub holder_count: u32,

    // ── DexScreener (scanner.rs enrichment) ──
    /// Token symbol.
    pub symbol: String,
    /// Token name.
    pub name: String,
    /// Liquidity in USD.
    pub liquidity_usd: f64,
    /// 24h trading volume in USD.
    pub volume_24h: f64,
    /// Current price in USD.
    pub price_usd: f64,
    /// 1h price change percentage.
    pub price_change_1h: f64,
    /// Market capitalization in USD.
    pub market_cap: Option<f64>,
    /// Token has a linked website.
    pub has_website: bool,
    /// Token has a linked Twitter/X account.
    pub has_twitter: bool,
    /// Token has a linked Telegram group.
    pub has_telegram: bool,
}

impl Default for IntelReport {
    fn default() -> Self {
        Self {
            mint: String::new(),
            creator: None,
            creator_deploy_count_24h: 0,
            creator_prev_rug_count: 0,
            creator_wallet_age_hours: f64::MAX, // unknown = old (safe default, matches DevReport)
            top1_holder_pct: 0.0,
            top5_holder_pct: 0.0,
            top10_holder_pct: 0.0,
            holder_count: 0,
            symbol: String::new(),
            name: String::new(),
            liquidity_usd: 0.0,
            volume_24h: 0.0,
            price_usd: 0.0,
            price_change_1h: 0.0,
            market_cap: None,
            has_website: false,
            has_twitter: false,
            has_telegram: false,
        }
    }
}

/// Gather intelligence from all sources in parallel.
/// Runs dev_intel + holder_intel + DexScreener enrichment concurrently with a 3-second timeout.
/// If a `SolanaTrackerClient` is provided, tries ST token_info first for price/liquidity/volume
/// data, then falls back to DexScreener for remaining fields (symbol, name, socials).
pub async fn gather_intel(
    rpc_url: &str,
    mint: &str,
    http: &reqwest::Client,
    st_client: Option<&SolanaTrackerClient>,
) -> IntelReport {
    let mut report = IntelReport {
        mint: mint.to_string(),
        ..Default::default()
    };

    // Try Solana Tracker token_info first (richer data, rate-limited).
    if let Some(st) = st_client {
        match st.token_info(mint).await {
            Ok(info) => {
                debug!(
                    mint,
                    price = info.price,
                    liquidity = info.liquidity,
                    "ST token_info enriched"
                );
                report.price_usd = info.price;
                report.liquidity_usd = info.liquidity;
                report.volume_24h = info.volume_24h;
                report.market_cap = info.market_cap;
                if let Some(holders) = info.holder_count {
                    report.holder_count = holders as u32;
                }
                if !info.symbol.is_empty() {
                    report.symbol = info.symbol;
                }
                if !info.name.is_empty() {
                    report.name = info.name;
                }
            }
            Err(e) => {
                warn!(mint, error = %e, "ST token_info failed, falling back to DexScreener");
            }
        }
    }

    // Run dev wallet check + holder analysis + DexScreener enrichment in parallel (3s timeout).
    let timeout = std::time::Duration::from_secs(3);

    let dev_fut = dev_intel::check_creator(rpc_url, mint, http);
    let holder_fut = holder_intel::check_holders(rpc_url, mint, http);
    let dex_fut = fetch_dexscreener_pair(mint, http);

    let (dev_result, holder_result, dex_result) = tokio::join!(
        async {
            match tokio::time::timeout(timeout, dev_fut).await {
                Ok(r) => Some(r),
                Err(_) => {
                    warn!(mint, "dev_intel timed out after 3s");
                    None
                }
            }
        },
        async {
            match tokio::time::timeout(timeout, holder_fut).await {
                Ok(r) => Some(r),
                Err(_) => {
                    warn!(mint, "holder_intel timed out after 3s");
                    None
                }
            }
        },
        async {
            match tokio::time::timeout(timeout, dex_fut).await {
                Ok(r) => r,
                Err(_) => {
                    warn!(mint, "dexscreener enrichment timed out after 3s");
                    None
                }
            }
        },
    );

    // Merge dev intel.
    if let Some(Ok(dev)) = dev_result {
        info!(
            mint,
            deploy_count_24h = dev.deploy_count_24h,
            prev_rug_count = dev.prev_rug_count,
            wallet_age_hours = dev.wallet_age_hours,
            "dev intel gathered"
        );
        report.creator = dev.creator;
        report.creator_deploy_count_24h = dev.deploy_count_24h;
        report.creator_prev_rug_count = dev.prev_rug_count;
        report.creator_wallet_age_hours = dev.wallet_age_hours;
    }

    // Merge holder intel.
    if let Some(Ok(holder)) = holder_result {
        info!(
            mint,
            top1_pct = holder.top1_pct,
            top5_pct = holder.top5_pct,
            holder_count = holder.holder_count,
            "holder intel gathered"
        );
        report.top1_holder_pct = holder.top1_pct;
        report.top5_holder_pct = holder.top5_pct;
        report.top10_holder_pct = holder.top10_pct;
        report.holder_count = holder.holder_count;
    }

    // Merge DexScreener data — fill gaps left by Solana Tracker.
    // DexScreener always provides socials and price_change_1h (which ST lacks).
    // Numerical fields only overwrite if ST didn't populate them.
    if let Some(dex) = dex_result {
        if report.symbol.is_empty() {
            report.symbol = dex.symbol;
        }
        if report.name.is_empty() {
            report.name = dex.name;
        }
        if report.liquidity_usd == 0.0 {
            report.liquidity_usd = dex.liquidity_usd;
        }
        if report.volume_24h == 0.0 {
            report.volume_24h = dex.volume_24h;
        }
        if report.price_usd == 0.0 {
            report.price_usd = dex.price_usd;
        }
        // price_change_1h always from DexScreener (ST doesn't provide it).
        report.price_change_1h = dex.price_change_1h;
        if report.market_cap.is_none() {
            report.market_cap = dex.market_cap;
        }
        // Socials always from DexScreener.
        report.has_website = dex.has_website;
        report.has_twitter = dex.has_twitter;
        report.has_telegram = dex.has_telegram;
    }

    report
}

/// Minimal DexScreener data for enriching scout positions.
struct DexEnrichment {
    symbol: String,
    name: String,
    liquidity_usd: f64,
    volume_24h: f64,
    price_usd: f64,
    price_change_1h: f64,
    market_cap: Option<f64>,
    has_website: bool,
    has_twitter: bool,
    has_telegram: bool,
}

/// Fetch symbol/name/liquidity from DexScreener for a single token.
async fn fetch_dexscreener_pair(mint: &str, http: &reqwest::Client) -> Option<DexEnrichment> {
    let url = format!("https://api.dexscreener.com/tokens/v1/solana/{mint}");
    let resp = http.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let pairs: Vec<serde_json::Value> = resp.json().await.ok()?;
    let pair = pairs.first()?;

    let base = pair.get("baseToken")?;
    let symbol = base.get("symbol")?.as_str().unwrap_or("").to_string();
    let name = base.get("name")?.as_str().unwrap_or("").to_string();

    let liquidity_usd = pair
        .get("liquidity")
        .and_then(|l| l.get("usd"))
        .and_then(|u| u.as_f64())
        .unwrap_or(0.0);
    let volume_24h = pair
        .get("volume")
        .and_then(|v| v.get("h24"))
        .and_then(|h| h.as_f64())
        .unwrap_or(0.0);
    let price_usd = pair
        .get("priceUsd")
        .and_then(|p| p.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let price_change_1h = pair
        .get("priceChange")
        .and_then(|p| p.get("h1"))
        .and_then(|h| h.as_f64())
        .unwrap_or(0.0);
    let market_cap = pair.get("marketCap").and_then(|m| m.as_f64());

    // Check social links
    let info = pair.get("info");
    let has_website = info
        .and_then(|i| i.get("websites"))
        .and_then(|w| w.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let socials = info
        .and_then(|i| i.get("socials"))
        .and_then(|s| s.as_array());
    let has_twitter = socials
        .map(|s| {
            s.iter()
                .any(|x| x.get("type").and_then(|t| t.as_str()) == Some("twitter"))
        })
        .unwrap_or(false);
    let has_telegram = socials
        .map(|s| {
            s.iter()
                .any(|x| x.get("type").and_then(|t| t.as_str()) == Some("telegram"))
        })
        .unwrap_or(false);

    Some(DexEnrichment {
        symbol,
        name,
        liquidity_usd,
        volume_24h,
        price_usd,
        price_change_1h,
        market_cap,
        has_website,
        has_twitter,
        has_telegram,
    })
}
