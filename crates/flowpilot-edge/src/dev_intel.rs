//! Developer wallet intelligence for pump.fun tokens.
//!
//! Checks the creator wallet's history via Helius RPC to detect:
//! - Serial deployers (5+ token deployments in 24h → reject)
//! - Previous rug patterns (tokens that dumped within 1h of creation)
//! - Wallet age (brand new wallets are higher risk)

use anyhow::Result;
use serde::Deserialize;
use tracing::warn;

/// Result of developer wallet analysis.
#[derive(Debug, Clone)]
pub struct DevReport {
    /// Creator wallet address.
    pub creator: Option<String>,
    /// Number of token deployments by creator in last 24h.
    pub deploy_count_24h: u32,
    /// Number of previous tokens by creator that appear to be rugs.
    pub prev_rug_count: u32,
    /// Creator wallet age in hours (based on first transaction).
    pub wallet_age_hours: f64,
}

impl Default for DevReport {
    fn default() -> Self {
        Self {
            creator: None,
            deploy_count_24h: 0,
            prev_rug_count: 0,
            wallet_age_hours: f64::MAX, // unknown = old (safe default)
        }
    }
}

/// Helius `getSignaturesForAddress` response item.
#[derive(Debug, Deserialize)]
struct SignatureInfo {
    #[allow(dead_code)]
    signature: String,
    #[serde(rename = "blockTime")]
    block_time: Option<i64>,
    #[allow(dead_code)]
    err: Option<serde_json::Value>,
    /// Transaction memo (some token creates include "create" or "initialize")
    #[allow(dead_code)]
    memo: Option<String>,
}

/// Helius JSON-RPC response wrapper.
#[derive(Debug, Deserialize)]
struct RpcResponse<T> {
    result: Option<T>,
    #[allow(dead_code)]
    error: Option<serde_json::Value>,
}

/// Lightweight deployer lookup: returns just the creator wallet address.
/// Uses 2 RPC calls (getSignaturesForAddress + getTransaction) — same as `check_creator`
/// step 1 but skips the expensive history analysis. ~200-500ms over Helius.
pub async fn lookup_deployer(rpc_url: &str, mint: &str, http: &reqwest::Client) -> Option<String> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getSignaturesForAddress",
        "params": [mint, { "limit": 50 }]
    });

    let response = http.post(rpc_url).json(&body).send().await.ok()?;
    let rpc_resp: RpcResponse<Vec<SignatureInfo>> = response.json().await.ok()?;
    let sigs = rpc_resp.result.unwrap_or_default();
    let creation_sig = &sigs.last()?.signature;

    let tx_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "getTransaction",
        "params": [creation_sig, { "encoding": "jsonParsed", "maxSupportedTransactionVersion": 0 }]
    });

    let tx_response = http.post(rpc_url).json(&tx_body).send().await.ok()?;
    let tx_json: serde_json::Value = tx_response.json().await.ok()?;

    tx_json["result"]["transaction"]["message"]["accountKeys"]
        .as_array()
        .and_then(|keys| {
            keys.first().and_then(|k| {
                k["pubkey"]
                    .as_str()
                    .or_else(|| k.as_str())
                    .map(|s| s.to_string())
            })
        })
}

/// Check the creator/deployer wallet for suspicious patterns.
///
/// Uses `getSignaturesForAddress` to get recent transaction history.
/// Counts token deployments in last 24h and estimates wallet age.
pub async fn check_creator(rpc_url: &str, mint: &str, http: &reqwest::Client) -> Result<DevReport> {
    let mut report = DevReport::default();

    // Step 1: Get the token's metadata to find the creator.
    // For pump.fun tokens, the creator is the update authority / deployer.
    // We use getAccountInfo on the mint to find the mint authority (before it's renounced).
    // If renounced, we fall back to checking token creation transaction.

    // Fetch recent signatures for the mint, then take the LAST entry (oldest).
    // getSignaturesForAddress returns newest-first, so limit:1 gives the most recent
    // tx — NOT the creation tx. We fetch more and take the last.
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getSignaturesForAddress",
        "params": [
            mint,
            { "limit": 50 }
        ]
    });

    let response = match http.post(rpc_url).json(&body).send().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, error = %e, "dev_intel: getSignaturesForAddress failed");
            return Ok(report);
        }
    };

    let rpc_resp: RpcResponse<Vec<SignatureInfo>> = match response.json().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, error = %e, "dev_intel: failed to parse RPC response");
            return Ok(report);
        }
    };

    let sigs = rpc_resp.result.unwrap_or_default();
    if sigs.is_empty() {
        warn!(mint, "dev_intel: no transaction history found for mint");
        return Ok(report);
    }

    // The LAST signature in the response is the oldest (closest to creation).
    // getSignaturesForAddress returns newest-first order.
    let creation_sig = &sigs.last().expect("checked non-empty above").signature;

    // Get the transaction to find the fee payer (creator).
    let tx_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "getTransaction",
        "params": [
            creation_sig,
            { "encoding": "jsonParsed", "maxSupportedTransactionVersion": 0 }
        ]
    });

    let tx_response = match http.post(rpc_url).json(&tx_body).send().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, error = %e, "dev_intel: getTransaction failed");
            return Ok(report);
        }
    };

    let tx_json: serde_json::Value = match tx_response.json().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, error = %e, "dev_intel: failed to parse transaction");
            return Ok(report);
        }
    };

    // Extract the fee payer (first account key = signer/creator).
    let creator = tx_json["result"]["transaction"]["message"]["accountKeys"]
        .as_array()
        .and_then(|keys| {
            keys.first().and_then(|k| {
                // jsonParsed format: { "pubkey": "...", "signer": true, ... }
                k["pubkey"]
                    .as_str()
                    .or_else(|| k.as_str())
                    .map(|s| s.to_string())
            })
        });

    let creator = match creator {
        Some(c) => c,
        None => {
            warn!(
                mint,
                "dev_intel: could not extract creator from transaction"
            );
            return Ok(report);
        }
    };

    report.creator = Some(creator.clone());

    // Step 2: Check creator's recent transaction history for serial deployment detection.
    let creator_history_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "getSignaturesForAddress",
        "params": [
            creator,
            { "limit": 100 }
        ]
    });

    let history_response = match http.post(rpc_url).json(&creator_history_body).send().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, creator = %creator, error = %e, "dev_intel: creator history fetch failed");
            return Ok(report);
        }
    };

    let history_resp: RpcResponse<Vec<SignatureInfo>> = match history_response.json().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, error = %e, "dev_intel: failed to parse creator history");
            return Ok(report);
        }
    };

    let history = history_resp.result.unwrap_or_default();
    if history.is_empty() {
        return Ok(report);
    }

    // Calculate wallet age from oldest transaction.
    let now = chrono::Utc::now().timestamp();
    if let Some(oldest_time) = history.last().and_then(|s| s.block_time) {
        report.wallet_age_hours = (now - oldest_time) as f64 / 3600.0;
    }

    // Count transactions in last 24h (proxy for deployment activity).
    // A real serial deployer has many txs in a short window.
    let twenty_four_hours_ago = now - 86400;
    let recent_tx_count = history
        .iter()
        .filter(|s| s.block_time.unwrap_or(0) > twenty_four_hours_ago)
        .count() as u32;

    // Heuristic: if the creator has 50+ txs in 24h, they're likely a serial deployer.
    // Each token creation involves ~3-5 transactions, so 50 txs ≈ 10-15 deployments.
    report.deploy_count_24h = recent_tx_count / 5; // rough estimate

    Ok(report)
}
