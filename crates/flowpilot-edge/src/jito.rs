//! Jito bundle execution engine for MEV-protected swaps.
//!
//! Constructs and sends transaction bundles through the Jito block engine for:
//! - MEV protection via tip transactions (validators prioritize bundled txs)
//! - Atomic execution (if the swap fails, no gas is spent)
//! - Front-running protection (bundle is executed atomically)
//!
//! Used for pump.fun scout buys and scale-in entries where speed is critical.
//! Falls back to Jupiter Ultra if Jito bundle submission fails.

use anyhow::{Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use solana_sdk::signer::Signer;
use tracing::{debug, info, warn};

/// Jito block engine endpoints.
const JITO_BLOCK_ENGINE_URL: &str = "https://mainnet.block-engine.jito.wtf";

/// Jito tip accounts — one is randomly selected for each bundle.
/// These are the official Jito tip accounts that validators check.
const JITO_TIP_ACCOUNTS: &[&str] = &[
    "96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5",
    "HFqU5x63VTqvQss8hp11i4wVV8bD44PvwucfZ2bU7gRe",
    "Cw8CFyM9FkoMi7K7Crf6HNQqf4uEMzpKw6QNghXLvLkY",
    "ADaUMid9yfUytqMBgopwjb2DTLSokTSzL1zt6iGPaS49",
    "DfXygSm4jCyNCybVYYK6DwvWqjKee8pbDmJGcLWNDXjh",
    "ADuUkR4vqLUMWXxW9gh6D6L8pMSawimctcNZ5pGwDcEt",
    "DttWaMuVvTiduZRnguLF7jNxTgiMBZ1hyAumKUiL2KRL",
    "3AVi9Tg9Uo68tJfuvoKvqKNWKkC5wPdSSdeBnizKZ6jT",
];

/// Jito bundle submission request.
#[derive(Debug, Serialize)]
struct BundleRequest {
    jsonrpc: String,
    id: u64,
    method: String,
    params: serde_json::Value, // [["<base64_tx>", ...], {"encoding": "base64"}]
}

/// Jito bundle submission response.
#[derive(Debug, Deserialize)]
struct BundleResponse {
    result: Option<String>, // bundle ID
    error: Option<serde_json::Value>,
}

/// Jito bundle status response from `getBundleStatuses`.
#[derive(Debug, Deserialize)]
struct BundleStatusResponse {
    result: Option<BundleStatusResult>,
    error: Option<serde_json::Value>,
}

/// Wrapper for the `value` array in `getBundleStatuses`.
#[derive(Debug, Deserialize)]
struct BundleStatusResult {
    value: Vec<BundleStatusEntry>,
}

/// Status of a single submitted Jito bundle.
#[derive(Debug, Clone, Deserialize)]
pub struct BundleStatusEntry {
    /// Unique bundle identifier.
    pub bundle_id: String,
    /// Current status: "Invalid", "Failed", "Landed", etc.
    pub status: String,
    /// Slot number where the bundle landed, if successful.
    pub landed_slot: Option<u64>,
}

/// Jito bundle engine client.
pub struct JitoClient {
    http: reqwest::Client,
    tip_lamports: u64,
    max_retries: u32,
    /// Tip accounts — fetched dynamically, falls back to hardcoded.
    tip_accounts: std::sync::RwLock<Vec<String>>,
}

impl JitoClient {
    /// Create a new Jito client with the given tip amount.
    pub fn new(tip_lamports: u64, max_retries: u32) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            tip_lamports,
            max_retries,
            tip_accounts: std::sync::RwLock::new(
                JITO_TIP_ACCOUNTS.iter().map(|s| s.to_string()).collect(),
            ),
        }
    }

    /// Fetch live tip accounts from Jito block engine and update cache.
    /// Falls back to hardcoded list on failure.
    pub async fn refresh_tip_accounts(&self) {
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getTipAccounts",
            "params": [],
        });

        match self
            .http
            .post(format!("{}/api/v1/bundles", JITO_BLOCK_ENGINE_URL))
            .json(&req)
            .send()
            .await
        {
            Ok(resp) => match resp.json::<serde_json::Value>().await {
                Ok(val) => {
                    if let Some(accounts) = val["result"].as_array() {
                        let parsed: Vec<String> = accounts
                            .iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect();
                        if !parsed.is_empty() {
                            info!(count = parsed.len(), "fetched live Jito tip accounts");
                            *self.tip_accounts.write().unwrap_or_else(|e| e.into_inner()) = parsed;
                            return;
                        }
                    }
                    warn!("getTipAccounts returned no accounts, keeping hardcoded");
                }
                Err(e) => warn!(error = %e, "failed to parse getTipAccounts response"),
            },
            Err(e) => warn!(error = %e, "failed to fetch Jito tip accounts"),
        }
    }

    /// Select a random tip account.
    fn random_tip_account(&self) -> String {
        use std::time::SystemTime;
        let accounts = self.tip_accounts.read().unwrap_or_else(|e| e.into_inner());
        let seed = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as usize;
        accounts[seed % accounts.len()].clone()
    }

    /// Create a tip transfer instruction to a Jito validator.
    /// This instruction is added to the swap transaction to incentivize
    /// validators to include our bundle.
    pub fn create_tip_instruction(
        &self,
        from_pubkey: &solana_sdk::pubkey::Pubkey,
        tip_lamports: u64,
    ) -> Result<solana_sdk::instruction::Instruction> {
        let tip_account = self.random_tip_account();
        let tip_pubkey: solana_sdk::pubkey::Pubkey = tip_account
            .parse()
            .context("invalid tip account pubkey")?;

        Ok(solana_system_interface::instruction::transfer(
            from_pubkey,
            &tip_pubkey,
            tip_lamports,
        ))
    }

    /// Submit a bundle of signed transactions to the Jito block engine.
    ///
    /// Returns the bundle ID on success.
    pub async fn send_bundle(&self, signed_txs_base64: Vec<String>) -> Result<String> {
        let request = BundleRequest {
            jsonrpc: "2.0".to_string(),
            id: 1,
            method: "sendBundle".to_string(),
            params: serde_json::json!([signed_txs_base64, {"encoding": "base64"}]),
        };

        let url = format!("{}/api/v1/bundles", JITO_BLOCK_ENGINE_URL);

        let mut last_err = None;

        for attempt in 0..self.max_retries {
            let response = match self.http.post(&url).json(&request).send().await {
                Ok(r) => r,
                Err(e) => {
                    warn!(attempt, error = %e, "jito bundle send failed, retrying");
                    last_err = Some(anyhow::anyhow!("jito request failed: {e}"));
                    tokio::time::sleep(std::time::Duration::from_millis(
                        200 * (attempt as u64 + 1),
                    ))
                    .await;
                    continue;
                }
            };

            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                warn!(attempt, %status, body = %body, "jito returned non-200");
                last_err = Some(anyhow::anyhow!("jito HTTP {status}: {body}"));
                tokio::time::sleep(std::time::Duration::from_millis(200 * (attempt as u64 + 1)))
                    .await;
                continue;
            }

            let resp: BundleResponse = response
                .json()
                .await
                .context("failed to parse jito bundle response")?;

            if let Some(err) = resp.error {
                warn!(attempt, error = %err, "jito bundle error");
                last_err = Some(anyhow::anyhow!("jito bundle error: {err}"));
                tokio::time::sleep(std::time::Duration::from_millis(200 * (attempt as u64 + 1)))
                    .await;
                continue;
            }

            if let Some(bundle_id) = resp.result {
                info!(bundle_id = %bundle_id, "jito bundle submitted successfully");
                return Ok(bundle_id);
            } else {
                last_err = Some(anyhow::anyhow!("jito returned empty result"));
            }
        }

        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("jito bundle failed after all retries")))
    }

    /// Submit a swap transaction alongside a tip transaction via Jito bundle.
    ///
    /// Jito requires bundles to include a tip to validators. Since Jupiter
    /// returns a compiled VersionedTransaction, it's safer to send a 2-tx bundle
    /// (swap tx, tip tx) rather than decompiling the swap tx to insert the tip.
    pub async fn send_bundle_with_tip(
        &self,
        swap_tx_base64: String,
        payer: &solana_sdk::signer::keypair::Keypair,
        recent_blockhash: solana_sdk::hash::Hash,
    ) -> Result<String> {
        // Create the tip transaction.
        let tip_ix = self.create_tip_instruction(&payer.pubkey(), self.tip_lamports)?;
        let tip_msg = solana_sdk::message::Message::new(&[tip_ix], Some(&payer.pubkey()));
        let mut tip_tx = solana_sdk::transaction::Transaction::new_unsigned(tip_msg);
        tip_tx.sign(&[payer], recent_blockhash);

        // Serialize and encode the tip transaction.
        let tip_bytes = bincode::serialize(&tip_tx).context("serialize tip tx")?;
        let tip_base64 = base64::engine::general_purpose::STANDARD.encode(&tip_bytes);

        debug!(
            tip_lamports = self.tip_lamports,
            "submitting swap + tip via jito bundle"
        );

        self.send_bundle(vec![swap_tx_base64, tip_base64]).await
    }

    /// Check the status of submitted bundles by their IDs.
    ///
    /// Returns a list of statuses. Bundles not found are omitted.
    pub async fn get_bundle_statuses(
        &self,
        bundle_ids: &[String],
    ) -> Result<Vec<BundleStatusEntry>> {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getBundleStatuses",
            "params": [bundle_ids]
        });

        let url = format!("{}/api/v1/bundles", JITO_BLOCK_ENGINE_URL);

        let response = self
            .http
            .post(&url)
            .json(&request)
            .send()
            .await
            .context("jito get_bundle_statuses request failed")?;

        if !response.status().is_success() {
            let body = response.text().await.unwrap_or_default();
            warn!(body = %body, "bundle status check returned error");
            return Ok(Vec::new());
        }

        let resp: BundleStatusResponse = response
            .json()
            .await
            .context("failed to parse bundle status response")?;

        if let Some(err) = resp.error {
            warn!(error = %err, "bundle status error");
            return Ok(Vec::new());
        }

        Ok(resp.result.map(|r| r.value).unwrap_or_default())
    }

    /// Get the current tip amount.
    pub fn tip_lamports(&self) -> u64 {
        self.tip_lamports
    }
}
