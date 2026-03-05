//! Dynamic wallet discovery from kolscan.io leaderboard.
//!
//! Scrapes the daily KOL leaderboard to discover top-performing pump.fun traders.
//! Wallet addresses are merged with any manually configured `copy_wallets` and
//! shared with the CopyTrader via a thread-safe list.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tracing::{info, warn};

const KOLSCAN_LEADERBOARD_URL: &str = "https://kolscan.io/leaderboard";

/// Shared wallet list accessible by both wallet_discovery and CopyTrader.
pub type SharedWalletList = Arc<RwLock<Vec<String>>>;

/// Create a shared wallet list initialized with the manually configured wallets.
pub fn create_shared_wallet_list(manual_wallets: &[String]) -> SharedWalletList {
    Arc::new(RwLock::new(manual_wallets.to_vec()))
}

/// Spawn background wallet discovery that refreshes the shared wallet list
/// from the kolscan.io leaderboard at a configurable interval.
pub fn spawn_discovery(
    shared_wallets: SharedWalletList,
    manual_wallets: Vec<String>,
    top_n: usize,
    refresh_hours: u64,
) {
    tokio::spawn(async move {
        // Initial discovery at startup
        match discover_wallets(top_n).await {
            Ok(discovered) => {
                update_wallet_list(&shared_wallets, &manual_wallets, &discovered).await;
            }
            Err(e) => {
                warn!(error = %e, "wallet discovery: initial scrape failed, using manual wallets only");
            }
        }

        // Periodic refresh
        let interval = Duration::from_secs(refresh_hours * 3600);
        loop {
            tokio::time::sleep(interval).await;

            match discover_wallets(top_n).await {
                Ok(discovered) => {
                    update_wallet_list(&shared_wallets, &manual_wallets, &discovered).await;
                }
                Err(e) => {
                    warn!(error = %e, "wallet discovery: periodic scrape failed, keeping current list");
                }
            }
        }
    });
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

/// Scrape kolscan.io leaderboard for top KOL wallet addresses.
/// Parses wallet addresses from HTML links in format:
/// `/account/{wallet_address}?timeframe=1`
async fn discover_wallets(top_n: usize) -> anyhow::Result<Vec<String>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("flowpilot-edge/0.1")
        .build()?;

    let resp = client.get(KOLSCAN_LEADERBOARD_URL).send().await?;

    if !resp.status().is_success() {
        return Err(anyhow::anyhow!("kolscan returned status {}", resp.status()));
    }

    let body = resp.text().await?;

    // Extract wallet addresses from kolscan leaderboard page.
    // Links are in format: /account/{wallet_address}?timeframe=1
    // or href="https://kolscan.io/account/{wallet}?timeframe=1"
    let mut wallets = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for segment in body.split("/account/") {
        // Extract the wallet address (everything before the next ? or " or ')
        let wallet: String = segment
            .chars()
            .take_while(|c| c.is_alphanumeric())
            .collect();

        // Solana wallet addresses are 32-44 chars base58
        if wallet.len() >= 32 && wallet.len() <= 44 && seen.insert(wallet.clone()) {
            wallets.push(wallet);
        }

        if wallets.len() >= top_n {
            break;
        }
    }

    info!(
        count = wallets.len(),
        "wallet discovery: scraped kolscan.io leaderboard"
    );

    Ok(wallets)
}
