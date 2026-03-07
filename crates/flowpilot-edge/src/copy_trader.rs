//! Copy trading via Helius enhanced transactions API.
//!
//! Polls tracked smart-money wallets for recent swap activity, converting
//! their token purchases into EdgeCandidate signals with the highest source
//! quality bonus.
//!
//! For v1: polls Helius enhanced transactions API every scan cycle.
//! For v2: would set up a Helius webhook endpoint for real-time push.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tracing::{debug, info, warn};

use crate::config::EdgeConfig;
use crate::solana_tracker::SolanaTrackerClient;
use crate::types::{EdgeCandidate, SignalSource};
use crate::wallet_discovery::SharedWalletList;

/// Smart-money copy trader using Helius transaction polling.
///
/// When a `SolanaTrackerClient` is available, uses it as the primary source
/// for wallet trade data (`/wallet/trades`), falling back to Helius enhanced
/// transactions API on failure.
pub struct CopyTrader {
    config: EdgeConfig,
    http: reqwest::Client,
    shared_wallets: Option<SharedWalletList>,
    solana_tracker: Option<Arc<SolanaTrackerClient>>,
}

// v0 enhanced endpoint returns a bare array, no JSON-RPC wrapper needed.

/// Helius enriched transaction (from gTFA).
#[derive(Debug, Deserialize)]
struct HeliusTransaction {
    #[serde(default)]
    timestamp: Option<i64>,
    #[allow(dead_code)]
    #[serde(default, rename = "type")]
    tx_type: String,
    #[serde(default, rename = "tokenTransfers")]
    token_transfers: Vec<HeliusTokenTransfer>,
}

/// Helius token transfer within a transaction.
#[derive(Debug, Deserialize)]
struct HeliusTokenTransfer {
    #[serde(default)]
    mint: String,
    #[allow(dead_code)]
    #[serde(default, rename = "fromUserAccount")]
    from_user_account: String,
    #[serde(default, rename = "toUserAccount")]
    to_user_account: String,
    #[serde(default, rename = "tokenAmount")]
    token_amount: f64,
    #[allow(dead_code)]
    #[serde(default, rename = "tokenStandard")]
    token_standard: String,
}

impl CopyTrader {
    /// Create a new copy trader.
    pub fn new(config: EdgeConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            shared_wallets: None,
            solana_tracker: None,
        }
    }

    /// Set the shared wallet list (used when dynamic discovery is enabled).
    pub fn set_shared_wallets(&mut self, list: SharedWalletList) {
        self.shared_wallets = Some(list);
    }

    /// Set the Solana Tracker client for primary wallet trade fetching.
    pub fn set_solana_tracker(&mut self, client: Arc<SolanaTrackerClient>) {
        self.solana_tracker = Some(client);
    }

    /// Poll tracked wallets for recent swap activity.
    /// Returns EdgeCandidates with CopyTrade source for tokens recently bought.
    pub async fn check_wallet_activity(&self) -> anyhow::Result<Vec<EdgeCandidate>> {
        if !self.config.copy_trade_enabled {
            return Ok(Vec::new());
        }

        let mut wallets = self.config.copy_wallets.clone();
        if let Some(ref shared) = self.shared_wallets {
            let list = shared.read().await;
            wallets = list.clone();
        }

        if wallets.is_empty() {
            return Ok(Vec::new());
        }

        // Respect max_wallets_per_cycle to limit API usage per scan
        let max_wallets = self.config.copy_trade_max_wallets_per_cycle;
        if wallets.len() > max_wallets {
            wallets.truncate(max_wallets);
        }

        let now = chrono::Utc::now().timestamp();
        let five_min_ago = now - 300;
        let mut candidates = Vec::new();

        for (i, wallet) in wallets.iter().enumerate() {
            let label = if wallet.len() >= 8 {
                format!("{}...{}", &wallet[..4], &wallet[wallet.len() - 4..])
            } else {
                wallet.to_string()
            };
            // Try Solana Tracker first, fall back to Helius
            if let Some(ref st) = self.solana_tracker {
                match st.wallet_trades(wallet).await {
                    Ok(trades) => {
                        let wallet_pre_count = trades.iter().filter(|t| t.side == "buy").count();
                        let mut wallet_post_count = 0usize;
                        for trade in &trades {
                            if trade.side != "buy" {
                                continue;
                            }
                            // Normalize timestamp: if > 1e12, assume milliseconds
                            let ts = if trade.timestamp > 1_000_000_000_000 {
                                trade.timestamp / 1000
                            } else {
                                trade.timestamp
                            };
                            if ts < five_min_ago {
                                continue;
                            }
                            if trade.token_address.is_empty() {
                                continue;
                            }
                            candidates.push(self.make_candidate(
                                &trade.token_address,
                                wallet,
                                &label,
                                now,
                            ));
                            wallet_post_count += 1;
                        }
                        debug!(
                            wallet = %label,
                            pre_filter = wallet_pre_count,
                            post_filter = wallet_post_count,
                            "copy trade: ST wallet scan"
                        );
                        continue; // ST succeeded, skip Helius for this wallet
                    }
                    Err(e) if e.to_string().contains("429") => {
                        warn!(
                            wallet = &wallet[..8],
                            remaining = wallets.len() - (i + 1),
                            "ST rate limited, falling back to Helius for remaining wallets"
                        );
                        // Don't break — fall through to Helius fallback below
                    }
                    Err(e) => {
                        warn!(wallet = &wallet[..8], error = %e, "solana tracker wallet_trades failed, trying helius");
                    }
                }
            }

            // Helius fallback
            let api_key = match &self.config.helius_api_key {
                Some(key) => key,
                None => {
                    warn!(
                        "copy trading enabled but no helius_api_key configured and ST unavailable"
                    );
                    continue;
                }
            };

            match self.fetch_wallet_swaps(wallet, api_key).await {
                Ok(txs) => {
                    for tx in txs {
                        let tx_time = tx.timestamp.unwrap_or(0);
                        // Normalize: Helius returns seconds, but guard against ms
                        let tx_time = if tx_time > 1_000_000_000_000 {
                            tx_time / 1000
                        } else {
                            tx_time
                        };
                        if tx_time < five_min_ago {
                            continue;
                        }

                        // Look for token transfers TO the tracked wallet (= buys)
                        for transfer in &tx.token_transfers {
                            if transfer.to_user_account != *wallet {
                                continue;
                            }
                            if transfer.mint.is_empty() || transfer.token_amount <= 0.0 {
                                continue;
                            }
                            candidates.push(self.make_candidate(
                                &transfer.mint,
                                wallet,
                                &label,
                                now,
                            ));
                        }
                    }
                }
                Err(e) => {
                    warn!(wallet = &wallet[..8], error = %e, "failed to fetch wallet activity");
                }
            }
        }

        let pre_dedup = candidates.len();

        // Deduplicate by mint
        let mut seen = std::collections::HashSet::new();
        candidates.retain(|c| seen.insert(c.mint.clone()));

        // Cap at 20 signals per cycle to prevent overwhelming the entry pipeline
        if candidates.len() > 20 {
            warn!(
                pre_cap = candidates.len(),
                "copy trade: too many signals, capping at 20"
            );
            candidates.truncate(20);
        }

        if candidates.is_empty() {
            info!(
                wallets = wallets.len(),
                "copy trade: no recent swaps from tracked wallets"
            );
        } else {
            for c in &candidates {
                debug!(mint = %c.mint, "copy signal: smart money bought token");
            }
            info!(
                count = candidates.len(),
                pre_dedup = pre_dedup,
                wallets = wallets.len(),
                "copy trade signals found"
            );
        }
        Ok(candidates)
    }

    /// Build an EdgeCandidate from a detected copy-trade buy.
    fn make_candidate(&self, mint: &str, wallet: &str, label: &str, now: i64) -> EdgeCandidate {
        EdgeCandidate {
            mint: mint.to_string(),
            symbol: String::new(),
            name: String::new(),
            price_usd: 0.0,
            price_change_5m: 0.0,
            price_change_1h: 0.0,
            price_change_24h: 0.0,
            volume_24h: 0.0,
            liquidity_usd: 0.0,
            market_cap: None,
            organic_score: None,
            holder_count: None,
            audit_mint_disabled: None,
            audit_freeze_disabled: None,
            source: SignalSource::CopyTrade {
                wallet: wallet.to_string(),
                wallet_label: label.to_string(),
            },
            signal_score: 0.0,
            discovered_at: now,
            decimals: 9,
            buy_pressure_1h: None,
        }
    }

    /// Fetch recent swap transactions for a wallet via Helius v0 enhanced transactions API.
    async fn fetch_wallet_swaps(
        &self,
        wallet: &str,
        api_key: &str,
    ) -> anyhow::Result<Vec<HeliusTransaction>> {
        let url = format!(
            "https://api-mainnet.helius-rpc.com/v0/addresses/{}/transactions?api-key={}&limit=10&type=SWAP",
            wallet, api_key
        );

        let resp = self
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await?;

        if !resp.status().is_success() {
            return Err(anyhow::anyhow!(
                "helius enhanced txns returned {}",
                resp.status()
            ));
        }

        let txns: Vec<HeliusTransaction> = resp.json().await?;
        Ok(txns)
    }
}
