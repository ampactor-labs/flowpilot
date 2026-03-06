//! Copy trading via Helius enhanced transactions API.
//!
//! Polls tracked smart-money wallets for recent swap activity, converting
//! their token purchases into EdgeCandidate signals with the highest source
//! quality bonus.
//!
//! For v1: polls Helius enhanced transactions API every scan cycle.
//! For v2: would set up a Helius webhook endpoint for real-time push.

use std::time::Duration;

use serde::Deserialize;
use tracing::{info, warn};

use crate::config::EdgeConfig;
use crate::types::{EdgeCandidate, SignalSource};
use crate::wallet_discovery::SharedWalletList;

/// Smart-money copy trader using Helius transaction polling.
pub struct CopyTrader {
    config: EdgeConfig,
    http: reqwest::Client,
    shared_wallets: Option<SharedWalletList>,
}

/// JSON-RPC response wrapper for getTransactionsForAddress.
#[derive(Debug, Deserialize)]
struct GtfaResponse {
    result: Vec<HeliusTransaction>,
}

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
                .expect("failed to build reqwest client"),
            shared_wallets: None,
        }
    }

    /// Set the shared wallet list (used when dynamic discovery is enabled).
    pub fn set_shared_wallets(&mut self, list: SharedWalletList) {
        self.shared_wallets = Some(list);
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

        let api_key = match &self.config.helius_api_key {
            Some(key) => key,
            None => {
                warn!("copy trading enabled but no helius_api_key configured");
                return Ok(Vec::new());
            }
        };

        let now = chrono::Utc::now().timestamp();
        let five_min_ago = now - 300;
        let mut candidates = Vec::new();

        for wallet in &wallets {
            match self.fetch_wallet_swaps(wallet, api_key).await {
                Ok(txs) => {
                    for tx in txs {
                        let tx_time = tx.timestamp.unwrap_or(0);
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

                            let label =
                                format!("{}...{}", &wallet[..4], &wallet[wallet.len() - 4..]);

                            candidates.push(EdgeCandidate {
                                mint: transfer.mint.clone(),
                                symbol: String::new(), // Will be enriched by scanner
                                name: String::new(),
                                price_usd: 0.0, // Will be fetched later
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
                                    wallet: wallet.clone(),
                                    wallet_label: label,
                                },
                                signal_score: 0.0,
                                discovered_at: now,
                                decimals: 9,
                                buy_pressure_1h: None,
                            });
                        }
                    }
                }
                Err(e) => {
                    warn!(wallet = &wallet[..8], error = %e, "failed to fetch wallet activity");
                }
            }
        }

        // Deduplicate by mint
        let mut seen = std::collections::HashSet::new();
        candidates.retain(|c| seen.insert(c.mint.clone()));

        if candidates.is_empty() {
            info!(
                wallets = wallets.len(),
                "copy trade: no recent swaps from tracked wallets"
            );
        } else {
            for c in &candidates {
                info!(mint = %c.mint, "copy signal: smart money bought token");
            }
            info!(count = candidates.len(), "copy trade signals found");
        }
        Ok(candidates)
    }

    /// Fetch recent transactions for a wallet via Helius getTransactionsForAddress (gTFA).
    async fn fetch_wallet_swaps(
        &self,
        wallet: &str,
        api_key: &str,
    ) -> anyhow::Result<Vec<HeliusTransaction>> {
        let url = format!("https://mainnet.helius-rpc.com/?api-key={}", api_key);

        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": "flowpilot",
            "method": "getTransactionsForAddress",
            "params": {
                "address": wallet,
                "options": {
                    "limit": 10
                }
            }
        });

        let resp = self
            .http
            .post(&url)
            .json(&body)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await?;

        if !resp.status().is_success() {
            return Err(anyhow::anyhow!("helius gTFA returned {}", resp.status()));
        }

        let gtfa: GtfaResponse = resp.json().await?;
        Ok(gtfa.result)
    }
}
