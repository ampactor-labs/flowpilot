//! Dynamic wallet discovery from top-trader APIs.
//!
//! Primary: Solana Tracker structured API (`/top-traders/all`).
//! Fallback: kolscan.io HTML scraping (degraded, used when Solana Tracker unavailable).
//!
//! Discovered wallet addresses are merged with any manually configured `copy_wallets`
//! and shared with the CopyTrader via a thread-safe list.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::RwLock;
use tracing::{info, warn};

const KOLSCAN_LEADERBOARD_URL: &str = "https://kolscan.io/leaderboard";
const SOLANA_TRACKER_TOP_TRADERS_URL: &str =
    "https://data.solanatracker.io/top-traders/all?sortBy=winPercentage";

/// Shared wallet list accessible by both wallet_discovery and CopyTrader.
pub type SharedWalletList = Arc<RwLock<Vec<String>>>;

/// Create a shared wallet list initialized with the manually configured wallets.
pub fn create_shared_wallet_list(manual_wallets: &[String]) -> SharedWalletList {
    Arc::new(RwLock::new(manual_wallets.to_vec()))
}

/// Wallet with quality score from Solana Tracker API.
#[derive(Debug, Clone)]
pub struct WalletScore {
    /// Wallet address (base58).
    pub address: String,
    /// Win percentage (0-100).
    pub win_percentage: f64,
    /// Total PnL in USD.
    pub total_pnl: f64,
    /// Number of winning trades.
    pub total_wins: u32,
    /// Total USD invested.
    pub total_invested: f64,
}

/// Shared scored wallet list accessible by both discovery and CopyTrader.
pub type SharedScoredWalletList = Arc<RwLock<Vec<WalletScore>>>;

/// Create an empty shared scored wallet list.
pub fn create_shared_scored_wallet_list() -> SharedScoredWalletList {
    Arc::new(RwLock::new(Vec::new()))
}

// -- Solana Tracker API types --

#[derive(Debug, Deserialize)]
struct TopTradersResponse {
    wallets: Vec<TopTrader>,
}

#[derive(Debug, Deserialize)]
struct TopTrader {
    wallet: String,
    summary: TraderSummary,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TraderSummary {
    win_percentage: f64,
    total: f64,
    total_wins: u64,
    total_invested: f64,
}

fn qualifies(trader: &TraderSummary, min_win_rate: f64) -> bool {
    trader.win_percentage >= min_win_rate * 100.0
        && trader.total > 0.0
        && trader.total_wins >= 5
        && trader.total_invested > 100.0
}

/// Spawn background wallet discovery that refreshes the shared wallet list
/// at a configurable interval. Uses Solana Tracker API when an API key is
/// provided, falling back to kolscan scraping on error.
#[allow(clippy::too_many_arguments)]
pub fn spawn_discovery(
    shared_wallets: SharedWalletList,
    shared_scores: SharedScoredWalletList,
    manual_wallets: Vec<String>,
    top_n: usize,
    refresh_hours: u64,
    timeframe: u32,
    min_win_rate: f64,
    solana_tracker_api_key: Option<String>,
) {
    tokio::spawn(async move {
        // Initial discovery at startup
        match discover(&solana_tracker_api_key, top_n, timeframe, min_win_rate).await {
            Ok((addresses, scores)) => {
                update_wallet_list(&shared_wallets, &manual_wallets, &addresses).await;
                update_scored_list(&shared_scores, scores).await;
            }
            Err(e) => {
                warn!(error = %e, "wallet discovery: initial fetch failed, using manual wallets only");
            }
        }

        // Periodic refresh
        let interval = Duration::from_secs(refresh_hours * 3600);
        loop {
            tokio::time::sleep(interval).await;

            match discover(&solana_tracker_api_key, top_n, timeframe, min_win_rate).await {
                Ok((addresses, scores)) => {
                    update_wallet_list(&shared_wallets, &manual_wallets, &addresses).await;
                    update_scored_list(&shared_scores, scores).await;
                }
                Err(e) => {
                    warn!(error = %e, "wallet discovery: periodic fetch failed, keeping current list");
                }
            }
        }
    });
}

/// Try Solana Tracker first, fall back to kolscan on error.
/// Returns (addresses, scored_wallets). Kolscan fallback returns empty scores.
async fn discover(
    api_key: &Option<String>,
    top_n: usize,
    timeframe: u32,
    min_win_rate: f64,
) -> anyhow::Result<(Vec<String>, Vec<WalletScore>)> {
    if let Some(key) = api_key {
        match discover_wallets_solana_tracker(key, top_n, min_win_rate).await {
            Ok((wallets, scores)) => return Ok((wallets, scores)),
            Err(e) => {
                warn!(error = %e, "wallet discovery: Solana Tracker failed, falling back to kolscan");
            }
        }
    }
    let wallets = discover_wallets_kolscan(top_n, timeframe, min_win_rate).await?;
    Ok((wallets, Vec::new()))
}

/// Discover top wallets via the Solana Tracker structured API.
/// Returns both the address list and scored wallet data.
async fn discover_wallets_solana_tracker(
    api_key: &str,
    top_n: usize,
    min_win_rate: f64,
) -> anyhow::Result<(Vec<String>, Vec<WalletScore>)> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()?;

    let resp = client
        .get(SOLANA_TRACKER_TOP_TRADERS_URL)
        .header("x-api-key", api_key)
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(anyhow::anyhow!(
            "Solana Tracker returned status {}",
            resp.status()
        ));
    }

    let response: TopTradersResponse = resp.json().await?;
    let traders = response.wallets;

    let qualified: Vec<(String, WalletScore)> = traders
        .into_iter()
        .filter(|t| qualifies(&t.summary, min_win_rate))
        .take(top_n)
        .map(|t| {
            let score = WalletScore {
                address: t.wallet.clone(),
                win_percentage: t.summary.win_percentage,
                total_pnl: t.summary.total,
                total_wins: t.summary.total_wins as u32,
                total_invested: t.summary.total_invested,
            };
            (t.wallet, score)
        })
        .collect();

    let addresses: Vec<String> = qualified.iter().map(|(a, _)| a.clone()).collect();
    let scores: Vec<WalletScore> = qualified.into_iter().map(|(_, s)| s).collect();

    info!(
        count = addresses.len(),
        "wallet discovery: fetched top traders from Solana Tracker"
    );

    Ok((addresses, scores))
}

/// Update the shared scored wallet list.
async fn update_scored_list(shared: &SharedScoredWalletList, scores: Vec<WalletScore>) {
    if scores.is_empty() {
        return;
    }
    let mut list = shared.write().await;
    *list = scores;
}

/// Merge manual + discovered wallets into the shared list.
/// Manual wallets take priority (always included first).
async fn update_wallet_list(shared: &SharedWalletList, manual: &[String], discovered: &[String]) {
    let mut merged = manual.to_vec();

    // Add discovered wallets not already in manual list
    for wallet in discovered {
        if !merged.iter().any(|w| w == wallet) {
            merged.push(wallet.clone());
        }
    }

    let count = merged.len();
    let new_count = count - manual.len();

    let mut list = shared.write().await;
    *list = merged;

    info!(
        total = count,
        manual = manual.len(),
        discovered = new_count,
        "wallet discovery: updated wallet list"
    );
}

// -- Kolscan fallback (degraded HTML scraping) --

/// Scrape kolscan.io leaderboard for top KOL wallet addresses.
async fn discover_wallets_kolscan(
    top_n: usize,
    timeframe: u32,
    min_win_rate: f64,
) -> anyhow::Result<Vec<String>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("flowpilot-edge/0.1")
        .build()?;

    let url = format!("{}?timeframe={}", KOLSCAN_LEADERBOARD_URL, timeframe);
    let resp = client.get(&url).send().await?;

    if !resp.status().is_success() {
        return Err(anyhow::anyhow!("kolscan returned status {}", resp.status()));
    }

    let body = resp.text().await?;

    // Extract wallet addresses from kolscan leaderboard page.
    let mut raw_wallets = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for segment in body.split("/account/") {
        let wallet: String = segment
            .chars()
            .take_while(|c| c.is_alphanumeric())
            .collect();

        // Solana wallet addresses are 32-44 chars base58
        if wallet.len() >= 32 && wallet.len() <= 44 && seen.insert(wallet.clone()) {
            raw_wallets.push(wallet);
        }

        // Fetch more than top_n so we still have enough after win rate filtering
        if raw_wallets.len() >= top_n * 3 {
            break;
        }
    }

    info!(
        raw = raw_wallets.len(),
        "wallet discovery: scraped kolscan.io leaderboard (timeframe={}d)", timeframe
    );

    // Filter by win rate from profile pages
    let mut qualified = Vec::new();
    for wallet in &raw_wallets {
        if qualified.len() >= top_n {
            break;
        }
        match fetch_win_rate(&client, wallet, timeframe).await {
            Ok(win_rate) => {
                if win_rate >= min_win_rate {
                    qualified.push(wallet.clone());
                } else {
                    info!(
                        wallet = &wallet[..8.min(wallet.len())],
                        win_rate = format!("{:.0}%", win_rate * 100.0),
                        min = format!("{:.0}%", min_win_rate * 100.0),
                        "wallet discovery: filtered out (low win rate)"
                    );
                }
            }
            Err(e) => {
                // If we can't fetch profile, include the wallet anyway (fail open)
                warn!(
                    wallet = &wallet[..8.min(wallet.len())],
                    error = %e,
                    "wallet discovery: couldn't fetch win rate, including anyway"
                );
                qualified.push(wallet.clone());
            }
        }
        // Rate limit between profile fetches
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    info!(
        kept = qualified.len(),
        total = raw_wallets.len(),
        min_win_rate = format!("{:.0}%", min_win_rate * 100.0),
        "wallet discovery: {}/{} wallets passed win rate filter",
        qualified.len(),
        raw_wallets.len()
    );

    Ok(qualified)
}

/// Fetch win rate for a specific wallet from kolscan.io profile page.
/// Returns win rate as 0.0-1.0 float.
async fn fetch_win_rate(
    client: &reqwest::Client,
    wallet: &str,
    timeframe: u32,
) -> anyhow::Result<f64> {
    let url = format!(
        "https://kolscan.io/account/{}?timeframe={}",
        wallet, timeframe
    );
    let resp = client.get(&url).send().await?;

    if !resp.status().is_success() {
        return Err(anyhow::anyhow!(
            "kolscan profile returned status {}",
            resp.status()
        ));
    }

    let body = resp.text().await?;

    parse_win_rate_from_html(&body)
        .ok_or_else(|| anyhow::anyhow!("win rate not found in profile HTML"))
}

/// Extract win rate percentage from kolscan profile HTML.
fn parse_win_rate_from_html(html: &str) -> Option<f64> {
    let lower = html.to_lowercase();
    if let Some(idx) = lower.find("win rate") {
        let search_region = &html[idx..html.len().min(idx + 200)];
        if let Some(pct) = extract_percentage(search_region) {
            return Some(pct / 100.0);
        }
    }
    if let Some(idx) = lower.find("win-rate") {
        let search_region = &html[idx..html.len().min(idx + 200)];
        if let Some(pct) = extract_percentage(search_region) {
            return Some(pct / 100.0);
        }
    }
    if let Some(idx) = lower.find("winrate") {
        let search_region = &html[idx..html.len().min(idx + 100)];
        if let Some(pct) = extract_percentage(search_region) {
            return Some(pct / 100.0);
        }
    }
    None
}

/// Extract the first percentage value (e.g., "65.3%") from a string slice.
fn extract_percentage(s: &str) -> Option<f64> {
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            if i < bytes.len()
                && bytes[i] == b'%'
                && let Ok(val) = s[start..i].parse::<f64>()
            {
                return Some(val);
            }
        }
        i += 1;
    }
    None
}
