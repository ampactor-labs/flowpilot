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
//! When `slippageBps` is omitted, Jupiter Ultra V3 uses RTSE (Real-Time Slippage Estimation).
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
use tracing::{debug, error, info, warn};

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
    in_amount: Option<String>,
    out_amount: Option<String>,
    price_impact: Option<f64>,
    error_code: Option<serde_json::Value>,
    error_message: Option<String>,
    /// Bare error field returned when Jupiter can't quote at all.
    error: Option<String>,
}

/// Jupiter Ultra execute response.
#[derive(Debug, Deserialize)]
struct ExecuteResponse {
    /// "Success" or "Failed" — absent in error responses (which use code/error instead).
    #[serde(default)]
    status: Option<String>,
    signature: Option<String>,
    /// Jupiter error code (present in error responses instead of status).
    #[serde(default)]
    code: Option<i32>,
    /// Jupiter error message (present in error responses).
    #[serde(default)]
    error: Option<String>,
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
                .unwrap_or_else(|_| reqwest::Client::new()),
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

    /// Base URL for a specific swap, accounting for Token2022 pump.fun tokens.
    ///
    /// The authenticated Jupiter API (`api.jup.ag`) returns 403 for Token2022
    /// pump.fun tokens. Fall back to `lite-api.jup.ag` (unauthenticated) for
    /// swaps involving pump tokens. This is a known undocumented restriction.
    fn jupiter_base_url_for_swap(&self, input_mint: &str, output_mint: &str) -> &str {
        let involves_pump = input_mint.ends_with("pump") || output_mint.ends_with("pump");
        if involves_pump {
            "https://lite-api.jup.ag"
        } else {
            self.jupiter_base_url()
        }
    }

    /// Add the `x-api-key` header to a request if configured AND not targeting
    /// the lite API (which doesn't accept auth headers).
    fn add_api_key_for_swap(
        &self,
        builder: reqwest::RequestBuilder,
        input_mint: &str,
        output_mint: &str,
    ) -> reqwest::RequestBuilder {
        let involves_pump = input_mint.ends_with("pump") || output_mint.ends_with("pump");
        if involves_pump {
            builder // lite API — no auth
        } else {
            self.add_api_key(builder)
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
                Ok(resp) if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                    warn!(
                        attempt = attempt + 1,
                        "HTTP 429 rate limited by Jupiter — backing off"
                    );
                    if attempt + 1 < MAX_RETRIES {
                        let delay = RETRY_BASE_DELAY * 2u32.pow(attempt + 1);
                        tokio::time::sleep(delay).await;
                    } else {
                        return Ok(resp);
                    }
                }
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
        Err(last_err.expect("send_with_retry: loop ran at least once with transient error"))
    }

    /// Fetch a Jupiter Ultra order, sign it, and return all components needed for execution.
    ///
    /// Uses RTSE (Real-Time Slippage Estimation) by default. When `slippage_bps` is set
    /// (emergency exits, force-close escalation), passes it explicitly to override RTSE.
    async fn fetch_and_sign_order(&self, order: &SwapOrder) -> anyhow::Result<SignedOrder> {
        let base = self.jupiter_base_url_for_swap(&order.input_mint, &order.output_mint);
        let mut url = format!(
            "{}/ultra/v1/order?inputMint={}&outputMint={}&amount={}&taker={}",
            base, order.input_mint, order.output_mint, order.amount_lamports, self.wallet_pubkey,
        );
        if let Some(bps) = order.slippage_bps {
            url.push_str(&format!("&slippageBps={}", bps));
            debug!(slippage_bps = bps, "explicit slippage override");
        } else {
            debug!("RTSE: submitting order without slippageBps — Jupiter will auto-estimate");
        }

        let input_mint = order.input_mint.clone();
        let output_mint = order.output_mint.clone();
        let resp_text = self
            .send_with_retry(|| {
                self.add_api_key_for_swap(self.http.get(&url), &input_mint, &output_mint)
            })
            .await?
            .text()
            .await?;

        let order_resp: OrderResponse = serde_json::from_str(&resp_text)
            .map_err(|e| anyhow::anyhow!("failed to parse order response: {e} body={resp_text}"))?;

        // Check bare error field (Jupiter returns this when it can't quote at all)
        if let Some(ref err) = order_resp.error {
            return Err(anyhow::anyhow!("jupiter order error: {}", err));
        }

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

        let tx_bytes = base64::engine::general_purpose::STANDARD
            .decode(&tx_base64)
            .map_err(|e| anyhow::anyhow!("base64 decode: {e}"))?;

        let mut tx: solana_sdk::transaction::VersionedTransaction =
            bincode::deserialize(&tx_bytes).map_err(|e| anyhow::anyhow!("deserialize tx: {e}"))?;

        let recent_blockhash = *tx.message.recent_blockhash();

        let message_bytes = tx.message.serialize();
        let signature = self.wallet.sign_message(&message_bytes);
        tx.signatures[0] = signature;

        let signed_bytes =
            bincode::serialize(&tx).map_err(|e| anyhow::anyhow!("serialize tx: {e}"))?;
        let signed_base64 = base64::engine::general_purpose::STANDARD.encode(&signed_bytes);

        Ok(SignedOrder {
            request_id: order_resp.request_id,
            signed_base64,
            signature,
            in_amount: order_resp.in_amount,
            out_amount: order_resp.out_amount,
            price_impact: order_resp.price_impact,
            recent_blockhash,
        })
    }

    /// Build the Solana RPC URL from the Helius API key if available.
    fn rpc_url(&self) -> Option<String> {
        self.config
            .helius_api_key
            .as_ref()
            .map(|key| format!("https://mainnet.helius-rpc.com/?api-key={key}"))
    }

    /// Verify a transaction landed on-chain by checking its signature status.
    ///
    /// Polls `getSignatureStatuses` up to 8 times (2s apart = 16s). Returns `Ok(())`
    /// if the tx is processed/confirmed/finalized without error, or an error if the tx
    /// failed on-chain or was never confirmed.
    async fn verify_tx_onchain(&self, txid: &str) -> anyhow::Result<()> {
        let rpc_url = match self.rpc_url() {
            Some(url) => url,
            None => {
                warn!("TX_VERIFY_SKIP: no Helius API key — cannot verify {txid} on-chain");
                return Ok(());
            }
        };

        for attempt in 0..8u32 {
            tokio::time::sleep(Duration::from_secs(2)).await;

            let request = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "getSignatureStatuses",
                "params": [[txid], {"searchTransactionHistory": true}]
            });

            let resp = match self.http.post(&rpc_url).json(&request).send().await {
                Ok(r) => r,
                Err(e) => {
                    warn!(attempt, txid, error = %e, "tx verification request failed");
                    continue;
                }
            };

            let body: serde_json::Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    warn!(attempt, txid, error = %e, "tx verification parse failed");
                    continue;
                }
            };

            let status = &body["result"]["value"][0];
            if status.is_null() {
                debug!(attempt, txid, "tx not yet found, retrying");
                continue;
            }

            // Check for on-chain error
            if !status["err"].is_null() {
                error!(txid, err = %status["err"], "SWAP_FAILED_ONCHAIN");
                return Err(anyhow::anyhow!(
                    "tx {txid} failed on-chain: {}",
                    status["err"]
                ));
            }

            let confirmation = status["confirmationStatus"].as_str().unwrap_or("unknown");

            // Only accept "confirmed" or "finalized" — "processed" means the validator
            // accepted locally but the tx may still be dropped or rolled back.
            if confirmation == "confirmed" || confirmation == "finalized" {
                info!(txid, confirmation, "TX_CONFIRMED on-chain");
                return Ok(());
            }

            debug!(attempt, txid, confirmation, "tx not yet confirmed");
        }

        error!(txid, "SWAP_NEVER_LANDED: tx not confirmed after 8 attempts");
        Err(anyhow::anyhow!(
            "tx {txid} never confirmed on-chain after 16s"
        ))
    }

    /// Submit a signed order to Jupiter Ultra execute endpoint.
    async fn execute_via_jupiter(
        &self,
        signed: &SignedOrder,
        order: &SwapOrder,
    ) -> anyhow::Result<SwapResult> {
        let base = self.jupiter_base_url_for_swap(&order.input_mint, &order.output_mint);
        let execute_url = format!("{}/ultra/v1/execute", base);

        debug!(
            request_id = %signed.request_id,
            "submitting signed transaction to jupiter"
        );

        let body = ExecuteRequest {
            signed_transaction: signed.signed_base64.clone(),
            request_id: signed.request_id.clone(),
        };

        // Do NOT retry the execute POST — it's not idempotent.
        // If it times out, fall through to on-chain verification.
        let resp_result = self
            .add_api_key_for_swap(
                self.http.post(&execute_url).json(&body),
                &order.input_mint,
                &order.output_mint,
            )
            .send()
            .await;

        let (exec_resp, resp_text) = match resp_result {
            Ok(resp) => {
                let text = resp.text().await?;
                let parsed: ExecuteResponse = serde_json::from_str(&text).map_err(|e| {
                    anyhow::anyhow!("failed to parse execute response: {e} body={text}")
                })?;
                (parsed, text)
            }
            Err(e) if e.is_timeout() || e.is_connect() => {
                // Timeout: tx may have been submitted. Check on-chain using pre-computed signature.
                warn!(
                    request_id = %signed.request_id,
                    error = %e,
                    "execute POST timed out — checking on-chain status"
                );
                // The signature is deterministic from the signed tx, available before execute
                let sig = signed.signature.to_string();
                match self.verify_tx_onchain(&sig).await {
                    Ok(()) => {
                        info!(signature = %sig, "timeout recovery: tx confirmed on-chain");
                        return Ok(SwapResult {
                            signature: sig,
                            input_mint: order.input_mint.clone(),
                            output_mint: order.output_mint.clone(),
                            in_amount: signed.in_amount.clone().unwrap_or_default(),
                            out_amount: signed.out_amount.clone().unwrap_or_default(),
                            price_impact: signed.price_impact,
                        });
                    }
                    Err(_) => {
                        return Err(anyhow::anyhow!(
                            "execute POST timed out and tx {} not confirmed on-chain",
                            sig
                        ));
                    }
                }
            }
            Err(e) => return Err(e.into()),
        };

        // Check for error response (code/error fields instead of status)
        if let Some(ref err) = exec_resp.error {
            // If Jupiter returned a signature despite the error, verify on-chain.
            // Slippage errors (code 6001) and other non-fatal errors can still land.
            if let Some(ref sig) = exec_resp.signature {
                warn!(
                    signature = %sig,
                    error = %err,
                    code = ?exec_resp.code,
                    "jupiter execute error WITH signature — verifying on-chain"
                );
                if self.verify_tx_onchain(sig).await.is_ok() {
                    info!(signature = %sig, "error recovery: tx confirmed on-chain despite error");
                    return Ok(SwapResult {
                        signature: sig.clone(),
                        input_mint: order.input_mint.clone(),
                        output_mint: order.output_mint.clone(),
                        in_amount: signed.in_amount.clone().unwrap_or_default(),
                        out_amount: signed.out_amount.clone().unwrap_or_default(),
                        price_impact: signed.price_impact,
                    });
                }
            }
            return Err(anyhow::anyhow!(
                "jupiter execute error (code={}): {}",
                exec_resp.code.unwrap_or(-1),
                err
            ));
        }

        let status = exec_resp.status.as_deref().unwrap_or("Unknown");
        if status != "Success" {
            // If Jupiter returned a signature despite "Failed" status, verify on-chain.
            // Some transactions land despite Jupiter reporting failure (e.g. slippage exceeded
            // error code 6001 but swap still executed).
            if let Some(ref sig) = exec_resp.signature {
                warn!(
                    signature = %sig,
                    status,
                    "jupiter execute failed WITH signature — verifying on-chain"
                );
                if self.verify_tx_onchain(sig).await.is_ok() {
                    info!(signature = %sig, "failure recovery: tx confirmed on-chain despite Failed status");
                    return Ok(SwapResult {
                        signature: sig.clone(),
                        input_mint: order.input_mint.clone(),
                        output_mint: order.output_mint.clone(),
                        in_amount: signed.in_amount.clone().unwrap_or_default(),
                        out_amount: signed.out_amount.clone().unwrap_or_default(),
                        price_impact: signed.price_impact,
                    });
                }
            }
            return Err(anyhow::anyhow!(
                "jupiter execute failed: status={} body={}",
                status,
                resp_text
            ));
        }

        let signature = exec_resp
            .signature
            .ok_or_else(|| anyhow::anyhow!("no signature in execute response"))?;

        // Verify the swap actually landed on-chain
        self.verify_tx_onchain(&signature).await?;

        // Validate that Jupiter returned actual amounts — empty/null means
        // the API acknowledged the tx but couldn't determine amounts yet.
        let out_amount = signed
            .out_amount
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                warn!(signature = %signature, "Jupiter returned empty outAmount for confirmed tx");
                "0".to_string()
            });
        let in_amount = signed
            .in_amount
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                warn!(signature = %signature, "Jupiter returned empty inAmount for confirmed tx");
                "0".to_string()
            });

        Ok(SwapResult {
            signature,
            input_mint: order.input_mint.clone(),
            output_mint: order.output_mint.clone(),
            in_amount,
            out_amount,
            price_impact: signed.price_impact,
        })
    }
}

/// Internal result from fetching and signing a Jupiter Ultra order.
struct SignedOrder {
    request_id: String,
    signed_base64: String,
    signature: solana_sdk::signature::Signature,
    in_amount: Option<String>,
    out_amount: Option<String>,
    price_impact: Option<f64>,
    recent_blockhash: solana_sdk::hash::Hash,
}

#[async_trait::async_trait]
impl SwapExecutor for EdgeExecutor {
    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult> {
        let signed = self.fetch_and_sign_order(order).await?;

        // Fast-path: Jito bundle execution
        if let Some(jito) = &self.jito_client {
            debug!(
                request_id = %signed.request_id,
                "attempting execution via Jito bundle"
            );

            match jito
                .send_bundle_with_tip(
                    signed.signed_base64.clone(),
                    &self.wallet,
                    signed.recent_blockhash,
                )
                .await
            {
                Ok(bundle_id) => {
                    info!(
                        request_id = %signed.request_id,
                        bundle_id = %bundle_id,
                        "jito bundle submitted, verifying on-chain"
                    );

                    // Verify the bundle actually landed
                    let mut bundle_landed = false;
                    for attempt in 0..5u32 {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        match jito
                            .get_bundle_statuses(std::slice::from_ref(&bundle_id))
                            .await
                        {
                            Ok(statuses) if !statuses.is_empty() => {
                                let status = &statuses[0];
                                match status.status.as_str() {
                                    "Landed" => {
                                        info!(
                                            bundle_id = %bundle_id,
                                            slot = ?status.landed_slot,
                                            "BUNDLE_LANDED"
                                        );
                                        // Verify the tx signature on-chain too
                                        let txid = signed.signature.to_string();
                                        match self.verify_tx_onchain(&txid).await {
                                            Ok(()) => {
                                                bundle_landed = true;
                                                break;
                                            }
                                            Err(e) => {
                                                warn!(
                                                    bundle_id = %bundle_id,
                                                    error = %e,
                                                    "bundle landed but tx verification failed"
                                                );
                                                break;
                                            }
                                        }
                                    }
                                    "Invalid" | "Failed" => {
                                        warn!(
                                            bundle_id = %bundle_id,
                                            status = %status.status,
                                            "BUNDLE_FAILED"
                                        );
                                        break;
                                    }
                                    _ => {
                                        debug!(
                                            attempt,
                                            bundle_id = %bundle_id,
                                            status = %status.status,
                                            "bundle not yet landed"
                                        );
                                    }
                                }
                            }
                            Ok(_) => {
                                debug!(attempt, "bundle status not yet available");
                            }
                            Err(e) => {
                                warn!(attempt, error = %e, "bundle status check failed");
                            }
                        }
                    }

                    if bundle_landed {
                        return Ok(SwapResult {
                            signature: signed.signature.to_string(),
                            input_mint: order.input_mint.clone(),
                            output_mint: order.output_mint.clone(),
                            in_amount: signed.in_amount.unwrap_or_default(),
                            out_amount: signed.out_amount.unwrap_or_default(),
                            price_impact: signed.price_impact,
                        });
                    }

                    // Bundle status is unreliable — check the tx signature directly
                    // before falling back to Jupiter (prevents double-swap).
                    let txid = signed.signature.to_string();
                    match self.verify_tx_onchain(&txid).await {
                        Ok(()) => {
                            info!(
                                txid,
                                "JITO_TX_CONFIRMED: bundle status missed but tx landed"
                            );
                            return Ok(SwapResult {
                                signature: txid,
                                input_mint: order.input_mint.clone(),
                                output_mint: order.output_mint.clone(),
                                in_amount: signed.in_amount.unwrap_or_default(),
                                out_amount: signed.out_amount.unwrap_or_default(),
                                price_impact: signed.price_impact,
                            });
                        }
                        Err(_) => {
                            warn!(txid, "JITO_TX_NOT_LANDED: proceeding to Jupiter fallback");
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        request_id = %signed.request_id,
                        error = %e,
                        "jito bundle failed, fetching fresh order for Jupiter fallback"
                    );
                }
            }

            // Fetch a fresh order — the original requestId/tx may be stale after Jito retries.
            let fresh = self.fetch_and_sign_order(order).await?;
            return self.execute_via_jupiter(&fresh, order).await;
        }

        // Default path: Jupiter Ultra execute
        self.execute_via_jupiter(&signed, order).await
    }

    async fn price(&self, mint: &str) -> anyhow::Result<f64> {
        // Use lite API for pump tokens to avoid 403 on authenticated endpoint
        let base = if mint.ends_with("pump") {
            "https://lite-api.jup.ag"
        } else {
            self.jupiter_base_url()
        };
        let url = format!("{}/price/v3?ids={}", base, mint);

        let req = self.http.get(&url);
        let req = if mint.ends_with("pump") {
            req
        } else {
            self.add_api_key(req)
        };
        let resp: HashMap<String, PriceEntry> = req.send().await?.json().await?;

        let entry = resp
            .get(mint)
            .ok_or_else(|| anyhow::anyhow!("no price data for mint {}", mint))?;

        entry
            .usd_price
            .ok_or_else(|| anyhow::anyhow!("usd_price is null for mint {}", mint))
    }

    async fn init(&self) {
        if let Some(ref jito) = self.jito_client {
            jito.refresh_tip_accounts().await;
        }
    }

    async fn batch_prices(&self, mints: &[String]) -> anyhow::Result<HashMap<String, f64>> {
        if mints.is_empty() {
            return Ok(HashMap::new());
        }
        // If any mint is a pump token, use lite API for the whole batch
        let has_pump = mints.iter().any(|m| m.ends_with("pump"));
        let base = if has_pump {
            "https://lite-api.jup.ag"
        } else {
            self.jupiter_base_url()
        };
        let ids = mints.join(",");
        let url = format!("{}/price/v3?ids={}", base, ids);
        let req = if has_pump {
            self.http.get(&url)
        } else {
            self.add_api_key(self.http.get(&url))
        };
        let resp: HashMap<String, PriceEntry> = req.send().await?.json().await?;
        let mut prices = HashMap::new();
        for (mint, entry) in &resp {
            if let Some(p) = entry.usd_price {
                prices.insert(mint.clone(), p);
            }
        }
        Ok(prices)
    }
}
