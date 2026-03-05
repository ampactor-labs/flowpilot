//! Unified intelligence report for pump.fun candidate tokens.
//!
//! Every intel module enriches a shared `IntelReport`. Scoring, safety gating,
//! and position management all read from it. No component duplicates another's work.

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::dev_intel;
use crate::holder_intel;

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
            creator_wallet_age_hours: 0.0,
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
/// Runs dev_intel + holder_intel concurrently with a 3-second timeout.
/// Whatever data arrives within the timeout is merged into the report.
pub async fn gather_intel(rpc_url: &str, mint: &str, http: &reqwest::Client) -> IntelReport {
    let mut report = IntelReport {
        mint: mint.to_string(),
        ..Default::default()
    };

    // Run dev wallet check + holder analysis in parallel (3s timeout).
    let timeout = std::time::Duration::from_secs(3);

    let dev_fut = dev_intel::check_creator(rpc_url, mint, http);
    let holder_fut = holder_intel::check_holders(rpc_url, mint, http);

    let (dev_result, holder_result) = tokio::join!(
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

    report
}
