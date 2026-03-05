//! Swap execution via Jupiter Ultra API.
//!
//! The Ultra API provides a simplified 2-step swap flow:
//! 1. `GET /ultra/v1/order` -- get unsigned transaction + requestId
//! 2. Sign the transaction with the wallet keypair
//! 3. `POST /ultra/v1/execute` -- submit signed transaction
//!
//! ## Jupiter Ultra API
//!
//! ### GET /ultra/v1/order
//! Query params: `inputMint`, `outputMint`, `amount` (lamports), `taker` (wallet pubkey)
//! Optional: `slippageBps`
//! Response: `{ requestId, transaction (base64), inAmount, outAmount, priceImpact, ... }`
//! Error codes in response body: 1=insufficient funds, 2=need SOL for gas
//!
//! ### POST /ultra/v1/execute
//! Body: `{ signedTransaction (base64), requestId }`
//! Response: `{ status: "Success", signature: "..." }`
//!
//! ## Jupiter Price API v3
//!
//! `GET /price/v3?ids={mint1},{mint2}`
//! Response: `{ "<mint>": { usdPrice: f64, priceChange24h: f64 } }`
//!
//! ## Authentication
//! All endpoints accept `x-api-key` header. Free keys from portal.jup.ag.
//! Without key, use `lite-api.jup.ag` (lower rate limits).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use solana_sdk::signer::Signer;
use solana_sdk::signer::keypair::Keypair;
use tracing::{debug, info, warn};

const MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(1);

use crate::config::EdgeConfig;
use crate::types::{SwapExecutor, SwapOrder, SwapResult};

/// Jupiter Ultra order response.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderResponse {
    request_id: String,
    transaction: Option<String>,
    in_amount: String,
    out_amount: String,
    price_impact: Option<f64>,
    error_code: Option<serde_json::Value>,
    error_message: Option<String>,
}

/// Jupiter Ultra execute response.
#[derive(Debug, Deserialize)]
struct ExecuteResponse {
    status: String,
    signature: Option<String>,
}

/// Body for the execute POST request.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteRequest {
    signed_transaction: String,
    request_id: String,
}

/// Jupiter Price API v3 entry.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceEntry {
    usd_price: Option<f64>,
}

/// Jupiter Ultra API swap executor for the edge strategy.
pub struct EdgeExecutor {
    config: EdgeConfig,
    http: reqwest::Client,
    wallet: Arc<Keypair>,
    wallet_pubkey: String,
    jito_client: Option<crate::jito::JitoClient>,
}

impl EdgeExecutor {
    /// Create a new executor with the given config and wallet keypair.
    pub fn new(config: EdgeConfig, wallet: Arc<Keypair>) -> Self {
        let wallet_pubkey = wallet.pubkey().to_string();

        let jito_client = if config.jito_enabled {
            Some(crate::jito::JitoClient::new(
                config.jito_tip_lamports,
                config.jito_max_retries,
            ))
        } else {
            None
        };

        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("failed to build reqwest client"),
            wallet,
            wallet_pubkey,
            jito_client,
        }
    }

    /// Base URL for Jupiter API: uses `api.jup.ag` if an API key is configured,
    /// otherwise `lite-api.jup.ag`.
    fn jupiter_base_url(&self) -> &str {
        if self.config.jupiter_api_key.is_some() {
            "https://api.jup.ag"
        } else {
            "https://lite-api.jup.ag"
        }
    }

    /// Add the `x-api-key` header to a request if configured.
    fn add_api_key(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.config.jupiter_api_key {
            Some(key) => builder.header("x-api-key", key),
            None => builder,
        }
    }

    /// Send an HTTP request with retry on transient network errors.
    async fn send_with_retry(
        &self,
        build_request: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut last_err = None;
        for attempt in 0..MAX_RETRIES {
            let req = build_request();
            match req.send().await {
                Ok(resp) => return Ok(resp),
                Err(e) if e.is_connect() || e.is_timeout() || e.is_request() => {
                    last_err = Some(e);
                    if attempt + 1 < MAX_RETRIES {
                        let delay = RETRY_BASE_DELAY * 2u32.pow(attempt);
                        warn!(
                            attempt = attempt + 1,
                            delay_ms = delay.as_millis(),
                            "jupiter request failed, retrying"
                        );
                        tokio::time::sleep(delay).await;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap())
    }
}

#[async_trait::async_trait]
impl SwapExecutor for EdgeExecutor {
    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult> {
        let base = self.jupiter_base_url();

        // Step 1: Get unsigned transaction from Jupiter Ultra.
        let slippage = order.slippage_bps.unwrap_or(self.config.slippage_exit_bps);
        let url = format!(
            "{}/ultra/v1/order?inputMint={}&outputMint={}&amount={}&taker={}&slippageBps={}",
            base,
            order.input_mint,
            order.output_mint,
            order.amount_lamports,
            self.wallet_pubkey,
            slippage,
        );

        let order_resp: OrderResponse = self
            .send_with_retry(|| self.add_api_key(self.http.get(&url)))
            .await?
            .json()
            .await?;

        // Check for error in response.
        if let Some(ref code) = order_resp.error_code {
            let msg = order_resp
                .error_message
                .unwrap_or_else(|| "unknown Jupiter error".to_string());
            return Err(anyhow::anyhow!(
                "jupiter order error (code={}): {}",
                code,
                msg
            ));
        }

        let tx_base64 = order_resp
            .transaction
            .ok_or_else(|| anyhow::anyhow!("no transaction returned from Jupiter"))?;

        // Step 2: Decode, sign, re-encode the transaction.
        let tx_bytes = base64::engine::general_purpose::STANDARD
            .decode(&tx_base64)
            .map_err(|e| anyhow::anyhow!("base64 decode: {e}"))?;

        let mut tx: solana_sdk::transaction::VersionedTransaction =
            bincode::deserialize(&tx_bytes).map_err(|e| anyhow::anyhow!("deserialize tx: {e}"))?;

        // Store the recent blockhash for the Jito tip transaction
        let recent_blockhash = *tx.message.recent_blockhash();

        // Sign the transaction: serialize the message, sign with keypair, set signature[0].
        let message_bytes = tx.message.serialize();
        let signature = self.wallet.sign_message(&message_bytes);
        tx.signatures[0] = signature;

        // Serialize signed transaction back to base64.
        let signed_bytes =
            bincode::serialize(&tx).map_err(|e| anyhow::anyhow!("serialize tx: {e}"))?;
        let signed_base64 = base64::engine::general_purpose::STANDARD.encode(&signed_bytes);

        // Step 3: Fast-path execution via Jito if enabled
        if let Some(jito) = &self.jito_client {
            debug!(
                request_id = %order_resp.request_id,
                "attempting execution via Jito bundle"
            );

            match jito
                .send_bundle_with_tip(signed_base64.clone(), &self.wallet, recent_blockhash)
                .await
            {
                Ok(bundle_id) => {
                    info!(
                        request_id = %order_resp.request_id,
                        bundle_id = %bundle_id,
                        "swap executed via jito bundle"
                    );

                    // Note: The bundle ID is not the transaction signature.
                    // The actual swap transaction signature is what we signed above.
                    return Ok(SwapResult {
                        signature: signature.to_string(),
                        input_mint: order.input_mint.clone(),
                        output_mint: order.output_mint.clone(),
                        in_amount: order_resp.in_amount,
                        out_amount: order_resp.out_amount,
                        price_impact: order_resp.price_impact,
                    });
                }
                Err(e) => {
                    warn!(
                        request_id = %order_resp.request_id,
                        error = %e,
                        "jito bundle failed, falling back to Jupiter Ultra"
                    );
                }
            }
        }

        debug!(
            request_id = %order_resp.request_id,
            "submitting signed transaction to jupiter"
        );

        // Step 4: Fallback (or default) execution via Jupiter Ultra
        let execute_url = format!("{}/ultra/v1/execute", base);
        let body = ExecuteRequest {
            signed_transaction: signed_base64,
            request_id: order_resp.request_id,
        };

        let exec_resp: ExecuteResponse = self
            .send_with_retry(|| self.add_api_key(self.http.post(&execute_url).json(&body)))
            .await?
            .json()
            .await?;

        if exec_resp.status != "Success" {
            return Err(anyhow::anyhow!(
                "jupiter execute failed: status={}",
                exec_resp.status
            ));
        }

        let signature = exec_resp
            .signature
            .ok_or_else(|| anyhow::anyhow!("no signature in execute response"))?;

        Ok(SwapResult {
            signature,
            input_mint: order.input_mint.clone(),
            output_mint: order.output_mint.clone(),
            in_amount: order_resp.in_amount,
            out_amount: order_resp.out_amount,
            price_impact: order_resp.price_impact,
        })
    }

    async fn price(&self, mint: &str) -> anyhow::Result<f64> {
        let base = self.jupiter_base_url();
        let url = format!("{}/price/v3?ids={}", base, mint);

        let req = self.http.get(&url);
        let req = self.add_api_key(req);
        let resp: HashMap<String, PriceEntry> = req.send().await?.json().await?;

        let entry = resp
            .get(mint)
            .ok_or_else(|| anyhow::anyhow!("no price data for mint {}", mint))?;

        entry
            .usd_price
            .ok_or_else(|| anyhow::anyhow!("usd_price is null for mint {}", mint))
    }
}
