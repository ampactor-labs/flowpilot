//! On-chain holder concentration analysis for pump.fun tokens.
//!
//! Uses the standard Solana RPC `getTokenLargestAccounts` method to check
//! the top-20 token holders. This is a free, fast (< 200ms) way to detect:
//! - Whale concentration (top holder > 30% → likely dump)
//! - Insider accumulation (top 5 > 50% → coordinated dump risk)
//! - Low holder count (< 10 holders → no real community)

use anyhow::Result;
use serde::Deserialize;
use tracing::warn;

/// Result of holder concentration analysis.
#[derive(Debug, Clone)]
pub struct HolderReport {
    /// Percentage of supply held by the largest holder.
    pub top1_pct: f64,
    /// Percentage of supply held by top 5 holders.
    pub top5_pct: f64,
    /// Percentage of supply held by top 10 holders.
    pub top10_pct: f64,
    /// Total unique holder count (capped at 20 from this method).
    pub holder_count: u32,
}

impl Default for HolderReport {
    fn default() -> Self {
        Self {
            top1_pct: 0.0, // unknown = neutral (holder_count=0 signals data gap)
            top5_pct: 0.0,
            top10_pct: 0.0,
            holder_count: 0,
        }
    }
}

/// RPC response for getTokenLargestAccounts.
#[derive(Debug, Deserialize)]
struct RpcResponse {
    result: Option<TokenLargestAccountsResult>,
    #[allow(dead_code)]
    error: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct TokenLargestAccountsResult {
    value: Vec<TokenAccountBalance>,
}

#[derive(Debug, Deserialize)]
struct TokenAccountBalance {
    /// Token account address (NOT the owner wallet).
    #[allow(dead_code)]
    address: String,
    /// Token amount as a string with decimals applied.
    amount: String,
    /// Number of decimals for the token.
    #[allow(dead_code)]
    decimals: u8,
    /// Parsed UI amount.
    #[serde(rename = "uiAmountString")]
    ui_amount_string: Option<String>,
}

/// Check the top-20 holder distribution for a token.
///
/// Uses `getTokenLargestAccounts` — standard Solana RPC, no API key required.
/// Returns holder concentration metrics that feed into the IntelReport.
pub async fn check_holders(
    rpc_url: &str,
    mint: &str,
    http: &reqwest::Client,
) -> Result<HolderReport> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getTokenLargestAccounts",
        "params": [mint]
    });

    let response = match http.post(rpc_url).json(&body).send().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, error = %e, "holder_intel: getTokenLargestAccounts failed");
            return Ok(HolderReport::default());
        }
    };

    let rpc_resp: RpcResponse = match response.json().await {
        Ok(r) => r,
        Err(e) => {
            warn!(mint, error = %e, "holder_intel: failed to parse RPC response");
            return Ok(HolderReport::default());
        }
    };

    let accounts = match rpc_resp.result {
        Some(r) => r.value,
        None => {
            warn!(mint, "holder_intel: no result in RPC response");
            return Ok(HolderReport::default());
        }
    };

    if accounts.is_empty() {
        return Ok(HolderReport::default());
    }

    // Parse amounts. Use ui_amount_string for human-readable amounts,
    // fall back to raw amount parsing.
    let mut amounts: Vec<f64> = accounts
        .iter()
        .filter_map(|a| {
            a.ui_amount_string
                .as_deref()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| a.amount.parse::<f64>().ok())
        })
        .collect();

    // Sort descending (largest holders first).
    amounts.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));

    if amounts.is_empty() {
        return Ok(HolderReport::default());
    }

    // Get total supply via getTokenSupply for accurate percentages.
    // Falls back to sum of top-20 if the RPC call fails.
    let total: f64 = match get_token_supply(rpc_url, mint, http).await {
        Ok(supply) if supply > 0.0 => supply,
        _ => {
            // Fallback: sum of top-20 (overestimates percentages but better than nothing)
            let sum: f64 = amounts.iter().sum();
            if sum <= 0.0 {
                return Ok(HolderReport::default());
            }
            sum
        }
    };

    let top1_pct = amounts[0] / total * 100.0;
    let top5_pct = amounts.iter().take(5).sum::<f64>() / total * 100.0;
    let top10_pct = amounts.iter().take(10).sum::<f64>() / total * 100.0;

    Ok(HolderReport {
        top1_pct,
        top5_pct,
        top10_pct,
        holder_count: accounts.len() as u32,
    })
}

/// Fetch total token supply via getTokenSupply RPC.
async fn get_token_supply(rpc_url: &str, mint: &str, http: &reqwest::Client) -> Result<f64> {
    #[derive(Deserialize)]
    struct SupplyResponse {
        result: Option<SupplyResult>,
    }
    #[derive(Deserialize)]
    struct SupplyResult {
        value: SupplyValue,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SupplyValue {
        ui_amount_string: Option<String>,
    }

    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getTokenSupply",
        "params": [mint]
    });

    let resp: SupplyResponse = http.post(rpc_url).json(&body).send().await?.json().await?;
    let supply = resp
        .result
        .and_then(|r| r.value.ui_amount_string)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    Ok(supply)
}
