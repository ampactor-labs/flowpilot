//! Jupiter Trigger API v1 client for on-chain limit orders.
//!
//! The Trigger API uses a 2-step flow (like Ultra):
//! 1. `POST /trigger/v1/createOrder` — returns unsigned transaction + requestId
//! 2. Sign the transaction with the wallet keypair
//! 3. `POST /trigger/v1/execute` — submit signed transaction
//!
//! Cancel follows the same pattern:
//! 1. `POST /trigger/v1/cancelOrder` — returns unsigned transaction + requestId
//! 2. Sign + execute
//!
//! Query: `GET /trigger/v1/getTriggerOrders?wallet=...&orderStatus=active`

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use solana_sdk::signer::Signer;
use solana_sdk::signer::keypair::Keypair;
use tracing::{debug, info, warn};

use crate::config::EdgeConfig;
use crate::types::{
    ExitTier, OrderSide, Position, TriggerManager, TriggerOrder, TriggerOrderStatus, USDC_MINT,
    detect_token_decimals,
};

const MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(1);

// ── Request / Response structs ──

/// Params for creating a trigger order.
/// NOTE: Jupiter Trigger API requires expiredAt and slippageBps as strings.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OrderParams {
    making_amount: String,
    taking_amount: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    expired_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slippage_bps: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateOrderRequest {
    input_mint: String,
    output_mint: String,
    maker: String,
    payer: String,
    params: OrderParams,
    compute_unit_price: String,
}

/// Response from createOrder — returns a transaction to sign.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateOrderResponse {
    order: Option<String>,
    transaction: Option<String>,
    request_id: Option<String>,
    // Error fields
    #[serde(default)]
    error: Option<serde_json::Value>,
    #[serde(default)]
    code: Option<i32>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    success: Option<bool>,
}

/// Request body for execute endpoint.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteRequest {
    signed_transaction: String,
    request_id: String,
}

/// Response from execute endpoint.
#[derive(Debug, Deserialize)]
struct ExecuteResponse {
    status: Option<String>,
    signature: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Cancel a single order — returns transaction to sign.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelOrderRequest {
    maker: String,
    compute_unit_price: String,
    order: String,
}

/// Request body for batch cancelOrders (plural).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelOrdersBatchRequest {
    maker: String,
    compute_unit_price: String,
    orders: Vec<String>,
}

/// Response from batch cancelOrders — returns multiple transactions.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelOrdersBatchResponse {
    #[serde(default)]
    transactions: Vec<String>,
    request_id: Option<String>,
}

/// Response from cancelOrder.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelOrderResponse {
    transaction: Option<String>,
    request_id: Option<String>,
    #[serde(default)]
    error: Option<serde_json::Value>,
    #[serde(default)]
    message: Option<String>,
}

/// Response from getTriggerOrders.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetOrdersResponse {
    orders: Vec<ApiTriggerOrder>,
    #[serde(default)]
    #[allow(dead_code)]
    total_pages: Option<u32>,
    #[serde(default)]
    #[allow(dead_code)]
    page: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiTriggerOrder {
    order_key: String,
    input_mint: String,
    #[allow(dead_code)]
    output_mint: String,
    making_amount: String,
    taking_amount: String,
    status: String,
}

// ── EdgeTriggerManager ──

/// Jupiter Trigger API manager for on-chain limit orders.
pub struct EdgeTriggerManager {
    config: EdgeConfig,
    http: reqwest::Client,
    wallet: Arc<Keypair>,
    wallet_pubkey: String,
}

impl EdgeTriggerManager {
    /// Create a new trigger manager.
    pub fn new(config: EdgeConfig, wallet: Arc<Keypair>) -> Self {
        let wallet_pubkey = wallet.pubkey().to_string();
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            wallet,
            wallet_pubkey,
        }
    }

    /// Base URL for Jupiter API.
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
                Ok(resp) if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                    warn!(
                        attempt = attempt + 1,
                        "HTTP 429 rate limited by Jupiter Trigger — backing off"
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
                            "trigger api request failed, retrying"
                        );
                        tokio::time::sleep(delay).await;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.expect("send_with_retry: loop ran at least once with transient error"))
    }

    /// Sign a base64-encoded transaction and return the signed base64.
    fn sign_transaction(&self, tx_base64: &str) -> anyhow::Result<String> {
        let tx_bytes = base64::engine::general_purpose::STANDARD
            .decode(tx_base64)
            .map_err(|e| anyhow::anyhow!("base64 decode: {e}"))?;

        let mut tx: solana_sdk::transaction::VersionedTransaction =
            bincode::deserialize(&tx_bytes).map_err(|e| anyhow::anyhow!("deserialize tx: {e}"))?;

        let message_bytes = tx.message.serialize();
        let signature = self.wallet.sign_message(&message_bytes);
        tx.signatures[0] = signature;

        let signed_bytes =
            bincode::serialize(&tx).map_err(|e| anyhow::anyhow!("serialize tx: {e}"))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(&signed_bytes))
    }

    /// Submit a signed transaction via /trigger/v1/execute.
    async fn execute_signed_tx(
        &self,
        signed_tx: String,
        request_id: String,
    ) -> anyhow::Result<String> {
        let url = format!("{}/trigger/v1/execute", self.jupiter_base_url());
        let body = ExecuteRequest {
            signed_transaction: signed_tx,
            request_id,
        };

        let resp: ExecuteResponse = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?
            .json()
            .await?;

        if resp.status.as_deref() != Some("Success") {
            return Err(anyhow::anyhow!(
                "trigger execute failed: status={:?} error={:?}",
                resp.status,
                resp.error,
            ));
        }

        resp.signature
            .ok_or_else(|| anyhow::anyhow!("no signature in trigger execute response"))
    }

    /// Create an order: POST createOrder → sign → POST execute. Returns order key.
    async fn create_and_execute_order(
        &self,
        input_mint: &str,
        output_mint: &str,
        making_amount: u64,
        taking_amount: u64,
    ) -> anyhow::Result<String> {
        let body = CreateOrderRequest {
            input_mint: input_mint.to_string(),
            output_mint: output_mint.to_string(),
            maker: self.wallet_pubkey.clone(),
            payer: self.wallet_pubkey.clone(),
            params: OrderParams {
                making_amount: making_amount.to_string(),
                taking_amount: taking_amount.to_string(),
                expired_at: if self.config.trigger_order_expiry_hours > 0 {
                    Some(
                        ((chrono::Utc::now()
                            + chrono::Duration::hours(
                                self.config.trigger_order_expiry_hours as i64,
                            ))
                        .timestamp() as u64)
                            .to_string(),
                    )
                } else {
                    None
                },
                slippage_bps: if self.config.trigger_slippage_bps > 0 {
                    Some(self.config.trigger_slippage_bps.to_string())
                } else {
                    None
                },
            },
            compute_unit_price: "auto".to_string(),
        };

        let url = format!("{}/trigger/v1/createOrder", self.jupiter_base_url());

        let resp_text = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?
            .text()
            .await?;

        let resp: CreateOrderResponse = serde_json::from_str(&resp_text).map_err(|e| {
            anyhow::anyhow!("failed to parse createOrder response: {e} body={resp_text}")
        })?;

        // Check for errors (code=0 is success, only nonzero codes are errors)
        if resp.success == Some(false) || resp.code.is_some_and(|c| c != 0) {
            return Err(anyhow::anyhow!(
                "trigger createOrder error: code={:?} message={:?} error={:?}",
                resp.code,
                resp.message,
                resp.error,
            ));
        }

        let tx_base64 = resp.transaction.ok_or_else(|| {
            anyhow::anyhow!(
                "no transaction in createOrder response: order={:?} error={:?} message={:?} body={}",
                resp.order,
                resp.error,
                resp.message,
                resp_text,
            )
        })?;

        let request_id = resp
            .request_id
            .ok_or_else(|| anyhow::anyhow!("no requestId in createOrder response"))?;

        let order_key = resp
            .order
            .ok_or_else(|| anyhow::anyhow!("no order key in createOrder response"))?;

        // Sign and execute
        let signed_tx = self.sign_transaction(&tx_base64)?;
        self.execute_signed_tx(signed_tx, request_id).await?;

        Ok(order_key)
    }

    /// Get all open trigger orders as (order_key, input_mint) pairs. Public for cleanup CLI.
    pub async fn open_orders_raw(&self) -> anyhow::Result<Vec<(String, String)>> {
        let url = format!(
            "{}/trigger/v1/getTriggerOrders?user={}&orderStatus=active",
            self.jupiter_base_url(),
            self.wallet_pubkey,
        );

        let resp_text = self
            .send_with_retry(|| self.add_api_key(self.http.get(&url)))
            .await?
            .text()
            .await?;

        let resp: serde_json::Value = serde_json::from_str(&resp_text).map_err(|e| {
            anyhow::anyhow!("failed to parse getTriggerOrders: {e} body={resp_text}")
        })?;

        let orders = resp
            .get("orders")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        Ok(orders
            .iter()
            .filter_map(|o| {
                let key = o
                    .get("orderKey")
                    .or_else(|| o.get("publicKey"))?
                    .as_str()?
                    .to_string();
                let mint = o
                    .get("inputMint")
                    .or_else(|| o.get("account").and_then(|a| a.get("inputMint")))?
                    .as_str()?
                    .to_string();
                Some((key, mint))
            })
            .collect())
    }

    /// Verify that a trigger order was actually placed on-chain.
    /// Polls `open_orders()` up to 3 times with 3s delay between attempts.
    pub async fn verify_order_placement(&self, order_id: &str, mint: &str) -> anyhow::Result<bool> {
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            match self.open_orders_raw().await {
                Ok(orders) => {
                    if orders.iter().any(|(key, _)| key == order_id) {
                        debug!(order_id, mint, attempt, "trigger order verified on-chain");
                        return Ok(true);
                    }
                }
                Err(e) => {
                    warn!(order_id, mint, attempt, error = %e, "failed to query open orders for verification");
                }
            }
        }
        warn!(
            order_id,
            mint, "trigger order NOT found after 3 verification attempts"
        );
        Ok(false)
    }

    /// Cancel a single order by key. Public for cleanup CLI.
    pub async fn cancel_order_raw(&self, order_id: &str) -> anyhow::Result<()> {
        let body = CancelOrderRequest {
            maker: self.wallet_pubkey.clone(),
            compute_unit_price: "auto".to_string(),
            order: order_id.to_string(),
        };

        let url = format!("{}/trigger/v1/cancelOrder", self.jupiter_base_url());

        let resp_text = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?
            .text()
            .await?;

        let resp: CancelOrderResponse = serde_json::from_str(&resp_text).map_err(|e| {
            anyhow::anyhow!("failed to parse cancelOrder response: {e} body={resp_text}")
        })?;

        let tx_base64 = resp.transaction.ok_or_else(|| {
            anyhow::anyhow!(
                "no transaction in cancelOrder response: error={:?} message={:?}",
                resp.error,
                resp.message,
            )
        })?;

        let request_id = resp
            .request_id
            .ok_or_else(|| anyhow::anyhow!("no requestId in cancelOrder response"))?;

        let signed_tx = self.sign_transaction(&tx_base64)?;
        // Note: execute may report "Failed" even when tx succeeds on-chain
        let _ = self.execute_signed_tx(signed_tx, request_id).await;

        Ok(())
    }

    /// Cancel multiple trigger orders in a single batch request.
    /// Jupiter groups them into transactions of up to 5 orders each.
    async fn cancel_orders_batch_impl(&self, order_ids: &[String]) -> anyhow::Result<()> {
        if order_ids.is_empty() {
            return Ok(());
        }

        let url = format!("{}/trigger/v1/cancelOrders", self.jupiter_base_url());
        let body = CancelOrdersBatchRequest {
            maker: self.wallet_pubkey.clone(),
            compute_unit_price: "auto".to_string(),
            orders: order_ids.to_vec(),
        };

        let resp_text = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?
            .text()
            .await?;

        let resp: CancelOrdersBatchResponse = serde_json::from_str(&resp_text).map_err(|e| {
            anyhow::anyhow!("failed to parse cancelOrders response: {e} body={resp_text}")
        })?;

        let request_id = resp
            .request_id
            .unwrap_or_else(|| "batch-cancel".to_string());

        for (i, tx_b64) in resp.transactions.iter().enumerate() {
            let signed_tx = self.sign_transaction(tx_b64)?;
            if let Err(e) = self.execute_signed_tx(signed_tx, request_id.clone()).await {
                warn!(tx_index = i, error = %e, "batch cancel tx execution failed");
            }
        }

        info!(
            count = order_ids.len(),
            txs = resp.transactions.len(),
            "batch cancelled trigger orders"
        );
        Ok(())
    }
}

#[async_trait::async_trait]
impl TriggerManager for EdgeTriggerManager {
    async fn place_take_profit(
        &self,
        mint: &str,
        amount: u64,
        target_price: Decimal,
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder> {
        let human_tokens = Decimal::from(amount) / Decimal::from(10u64.pow(token_decimals as u32));
        let taking_amount = (human_tokens * target_price * Decimal::from(1_000_000u64))
            .to_u64()
            .unwrap_or(0);

        if taking_amount == 0 {
            return Err(anyhow::anyhow!(
                "computed zero taking_amount for take-profit on mint {mint}, skipping"
            ));
        }

        debug!(mint, amount, %target_price, taking_amount, "placing take-profit trigger order");

        let mut order_key = self
            .create_and_execute_order(mint, USDC_MINT, amount, taking_amount)
            .await?;

        // Verify order landed on-chain; retry once if not
        if !self.verify_order_placement(&order_key, mint).await? {
            warn!(
                mint,
                order_key, "take-profit not verified, retrying placement"
            );
            order_key = self
                .create_and_execute_order(mint, USDC_MINT, amount, taking_amount)
                .await?;
            if !self.verify_order_placement(&order_key, mint).await? {
                return Err(anyhow::anyhow!(
                    "take-profit order not verified after retry on mint {mint}"
                ));
            }
        }

        Ok(TriggerOrder {
            order_id: order_key,
            mint: mint.to_string(),
            side: OrderSide::Sell,
            amount,
            target_price,
            status: TriggerOrderStatus::Open,
            tier: None, // Caller must set the correct tier after placement
            created_at: chrono::Utc::now().timestamp(),
        })
    }

    async fn place_stop_loss(
        &self,
        mint: &str,
        amount: u64,
        floor_price: Decimal,
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder> {
        let human_tokens = Decimal::from(amount) / Decimal::from(10u64.pow(token_decimals as u32));
        let taking_amount = (human_tokens * floor_price * Decimal::from(1_000_000u64))
            .to_u64()
            .unwrap_or(0);

        if taking_amount == 0 {
            return Err(anyhow::anyhow!(
                "computed zero taking_amount for stop-loss on mint {mint}, skipping"
            ));
        }

        debug!(mint, amount, %floor_price, taking_amount, "placing stop-loss trigger order");

        let mut order_key = self
            .create_and_execute_order(mint, USDC_MINT, amount, taking_amount)
            .await?;

        // Verify order landed on-chain; retry once if not
        if !self.verify_order_placement(&order_key, mint).await? {
            warn!(
                mint,
                order_key, "stop-loss not verified, retrying placement"
            );
            order_key = self
                .create_and_execute_order(mint, USDC_MINT, amount, taking_amount)
                .await?;
            if !self.verify_order_placement(&order_key, mint).await? {
                return Err(anyhow::anyhow!(
                    "stop-loss order not verified after retry on mint {mint}"
                ));
            }
        }

        Ok(TriggerOrder {
            order_id: order_key,
            mint: mint.to_string(),
            side: OrderSide::Sell,
            amount,
            target_price: floor_price,
            status: TriggerOrderStatus::Open,
            tier: Some(ExitTier::TrailingStop),
            created_at: chrono::Utc::now().timestamp(),
        })
    }

    async fn cancel_order(&self, order_id: &str) -> anyhow::Result<()> {
        let body = CancelOrderRequest {
            maker: self.wallet_pubkey.clone(),
            compute_unit_price: "auto".to_string(),
            order: order_id.to_string(),
        };

        let url = format!("{}/trigger/v1/cancelOrder", self.jupiter_base_url());

        debug!(order_id, "cancelling trigger order");

        let resp_text = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?
            .text()
            .await?;

        let resp: CancelOrderResponse = serde_json::from_str(&resp_text).map_err(|e| {
            anyhow::anyhow!("failed to parse cancelOrder response: {e} body={resp_text}")
        })?;

        let tx_base64 = resp.transaction.ok_or_else(|| {
            anyhow::anyhow!(
                "no transaction in cancelOrder response: error={:?} message={:?}",
                resp.error,
                resp.message,
            )
        })?;

        let request_id = resp
            .request_id
            .ok_or_else(|| anyhow::anyhow!("no requestId in cancelOrder response"))?;

        let signed_tx = self.sign_transaction(&tx_base64)?;
        self.execute_signed_tx(signed_tx, request_id).await?;

        Ok(())
    }

    async fn cancel_orders_batch(&self, order_ids: &[String]) -> anyhow::Result<()> {
        self.cancel_orders_batch_impl(order_ids).await
    }

    async fn open_orders(&self) -> anyhow::Result<Vec<TriggerOrder>> {
        let url = format!(
            "{}/trigger/v1/getTriggerOrders?wallet={}&orderStatus=active",
            self.jupiter_base_url(),
            self.wallet_pubkey,
        );

        let resp_text = self
            .send_with_retry(|| self.add_api_key(self.http.get(&url)))
            .await?
            .text()
            .await?;

        let resp: GetOrdersResponse = serde_json::from_str(&resp_text).map_err(|e| {
            anyhow::anyhow!("failed to parse getTriggerOrders response: {e} body={resp_text}")
        })?;

        let orders = resp
            .orders
            .into_iter()
            .map(|o| {
                let amount = o.making_amount.parse::<u64>().unwrap_or(0);
                let taking = o.taking_amount.parse::<u64>().unwrap_or(0);
                // Convert lamport ratio to human price:
                // price = (USDC lamports / 10^6) / (token lamports / 10^decimals)
                //       = (taking / amount) * 10^decimals / 10^6
                // Detect token decimals via pump.fun address heuristic.
                let token_decimals: u32 = detect_token_decimals(&o.input_mint) as u32;
                let target_price = if amount > 0 {
                    let raw_ratio = Decimal::from(taking) / Decimal::from(amount);
                    // Scale: multiply by 10^(decimals - 6). For 6-decimal tokens this is 1x.
                    raw_ratio * Decimal::from(10u64.pow(token_decimals.saturating_sub(6)))
                } else {
                    Decimal::ZERO
                };
                let status = match o.status.as_str() {
                    "open" | "active" => TriggerOrderStatus::Open,
                    "filled" => TriggerOrderStatus::Filled,
                    "cancelled" => TriggerOrderStatus::Cancelled,
                    _ => TriggerOrderStatus::Open,
                };
                TriggerOrder {
                    order_id: o.order_key,
                    mint: o.input_mint,
                    side: OrderSide::Sell,
                    amount,
                    target_price,
                    status,
                    tier: None,
                    created_at: 0,
                }
            })
            .collect();

        Ok(orders)
    }

    async fn place_graduated_exits(
        &self,
        position: &Position,
    ) -> anyhow::Result<Vec<TriggerOrder>> {
        // Pump.fun tokens get tighter TP tiers — they move faster and dump harder.
        // All tiers include a fee buffer to ensure net profit after PumpSwap fees.
        let (tp1_pct, tp2_pct, tp3_pct) = if crate::types::is_token2022(&position.mint) {
            (
                self.config.pump_take_profit_tier1_pct,
                self.config.pump_take_profit_tier2_pct,
                self.config.pump_take_profit_tier3_pct,
            )
        } else {
            (
                self.config.take_profit_tier1_pct,
                self.config.take_profit_tier2_pct,
                self.config.take_profit_tier3_pct,
            )
        };
        // Apply fee buffer: effective threshold = nominal * (1 + buffer/100)
        // Ensures net gain exceeds nominal after round-trip fees (~3% for PumpSwap).
        let fee_buf = Decimal::ONE + self.config.tp_fee_buffer_pct / dec!(100);
        let tp1_effective = tp1_pct * fee_buf;
        let tp2_effective = tp2_pct * fee_buf;
        let tp3_effective = tp3_pct * fee_buf;

        let tier1_price = position.entry_price * (dec!(1) + tp1_effective / dec!(100));
        let tier2_price = position.entry_price * (dec!(1) + tp2_effective / dec!(100));
        let tier3_price = position.entry_price * (dec!(1) + tp3_effective / dec!(100));

        let decimals = position.token_decimals;
        let raw_total = position.remaining_tokens * Decimal::from(10u64.pow(decimals as u32));
        let tier1_amount = (raw_total * dec!(33) / dec!(100)).to_u64().unwrap_or(0);
        // TP2: 50% of remainder after TP1 (documented: "TP2=+100% 50% of rem")
        let after_tp1 = raw_total - Decimal::from(tier1_amount);
        let tier2_amount = (after_tp1 / dec!(2)).to_u64().unwrap_or(0);
        // TP3: everything left
        let tier3_amount = (raw_total - Decimal::from(tier1_amount) - Decimal::from(tier2_amount))
            .to_u64()
            .unwrap_or(0);

        if tier1_amount == 0 || tier2_amount == 0 || tier3_amount == 0 {
            return Err(anyhow::anyhow!(
                "computed zero tier amount for graduated exits on mint {}, skipping",
                position.mint,
            ));
        }

        let is_pump = crate::types::is_token2022(&position.mint);
        debug!(
            mint = %position.mint,
            %tier1_price, %tier2_price, %tier3_price,
            tier1_amount, tier2_amount, tier3_amount,
            is_pump,
            "placing graduated exit orders"
        );

        // Place sequentially to avoid nonce/slot conflicts
        let mut order1 = self
            .place_take_profit(&position.mint, tier1_amount, tier1_price, decimals)
            .await?;
        let mut order2 = self
            .place_take_profit(&position.mint, tier2_amount, tier2_price, decimals)
            .await?;
        let mut order3 = self
            .place_take_profit(&position.mint, tier3_amount, tier3_price, decimals)
            .await?;

        order1.tier = Some(ExitTier::TakeProfit1);
        order2.tier = Some(ExitTier::TakeProfit2);
        order3.tier = Some(ExitTier::TakeProfit3);

        Ok(vec![order1, order2, order3])
    }

    async fn update_trailing_stop(
        &self,
        old_order_id: &str,
        mint: &str,
        amount: u64,
        new_floor: Decimal,
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder> {
        debug!(old_order_id, mint, amount, %new_floor, "updating trailing stop");

        self.cancel_order(old_order_id).await?;
        self.place_stop_loss(mint, amount, new_floor, token_decimals)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_order_response_deserialize_success() {
        let json = r#"{
            "order": "ORDER_KEY_123",
            "transaction": "dHhfYmFzZTY0",
            "requestId": "req-abc",
            "success": true
        }"#;
        let resp: CreateOrderResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.order.as_deref(), Some("ORDER_KEY_123"));
        assert_eq!(resp.transaction.as_deref(), Some("dHhfYmFzZTY0"));
        assert_eq!(resp.request_id.as_deref(), Some("req-abc"));
        assert_eq!(resp.success, Some(true));
        assert!(resp.error.is_none());
        assert!(resp.code.is_none());
    }

    #[test]
    fn create_order_response_deserialize_error() {
        let json = r#"{
            "success": false,
            "code": 3012,
            "message": "Insufficient funds",
            "error": "not enough tokens"
        }"#;
        let resp: CreateOrderResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.success, Some(false));
        assert_eq!(resp.code, Some(3012));
        assert_eq!(resp.message.as_deref(), Some("Insufficient funds"));
        assert!(resp.order.is_none());
        assert!(resp.transaction.is_none());
    }

    #[test]
    fn execute_response_deserialize_success() {
        let json = r#"{
            "status": "Success",
            "signature": "5xSig..."
        }"#;
        let resp: ExecuteResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.status.as_deref(), Some("Success"));
        assert_eq!(resp.signature.as_deref(), Some("5xSig..."));
        assert!(resp.error.is_none());
    }

    #[test]
    fn execute_response_deserialize_failure() {
        let json = r#"{
            "status": "Failed",
            "error": "Transaction simulation failed"
        }"#;
        let resp: ExecuteResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.status.as_deref(), Some("Failed"));
        assert_eq!(resp.error.as_deref(), Some("Transaction simulation failed"));
        assert!(resp.signature.is_none());
    }

    #[test]
    fn cancel_order_response_deserialize() {
        let json = r#"{
            "transaction": "dHhfY2FuY2Vs",
            "requestId": "cancel-req-1"
        }"#;
        let resp: CancelOrderResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.transaction.as_deref(), Some("dHhfY2FuY2Vs"));
        assert_eq!(resp.request_id.as_deref(), Some("cancel-req-1"));
        assert!(resp.error.is_none());
        assert!(resp.message.is_none());
    }

    #[test]
    fn get_orders_response_deserialize() {
        let json = r#"{
            "orders": [{
                "orderKey": "ORD-1",
                "inputMint": "MINT_A",
                "outputMint": "USDC_MINT",
                "makingAmount": "1000000000",
                "takingAmount": "5000000",
                "status": "open"
            }],
            "totalPages": 1,
            "page": 1
        }"#;
        let resp: GetOrdersResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.orders.len(), 1);
        assert_eq!(resp.orders[0].order_key, "ORD-1");
        assert_eq!(resp.orders[0].input_mint, "MINT_A");
        assert_eq!(resp.orders[0].making_amount, "1000000000");
        assert_eq!(resp.orders[0].taking_amount, "5000000");
        assert_eq!(resp.orders[0].status, "open");
    }

    #[test]
    fn get_orders_response_empty() {
        let json = r#"{"orders": []}"#;
        let resp: GetOrdersResponse = serde_json::from_str(json).unwrap();
        assert!(resp.orders.is_empty());
        assert!(resp.total_pages.is_none());
    }

    #[test]
    fn graduated_exit_tier_amounts() {
        // Reproduce the tier amount calculation from place_graduated_exits
        let remaining_tokens = dec!(1000.0);
        let token_decimals: u8 = 9;
        let raw_total = remaining_tokens * Decimal::from(10u64.pow(token_decimals as u32));

        let tier1_amount = (raw_total * dec!(33) / dec!(100)).to_u64().unwrap_or(0);
        // TP2: 50% of remainder after TP1
        let after_tp1 = raw_total - Decimal::from(tier1_amount);
        let tier2_amount = (after_tp1 / dec!(2)).to_u64().unwrap_or(0);
        let tier3_amount = (raw_total - Decimal::from(tier1_amount) - Decimal::from(tier2_amount))
            .to_u64()
            .unwrap_or(0);

        // Total should equal raw_total
        assert_eq!(
            tier1_amount + tier2_amount + tier3_amount,
            raw_total.to_u64().unwrap()
        );
        // Tier1 = 33% of total
        assert_eq!(tier1_amount, 330_000_000_000);
        // Tier2 = 50% of remainder (67% / 2 = 33.5%)
        assert_eq!(tier2_amount, 335_000_000_000);
        // Tier3 = remainder (33.5%)
        assert_eq!(tier3_amount, 335_000_000_000);
    }

    #[test]
    fn graduated_exit_tier_prices() {
        let entry_price = dec!(0.001);
        let tp1_pct = dec!(50);
        let tp2_pct = dec!(100);
        let tp3_pct = dec!(200);

        let tier1_price = entry_price * (dec!(1) + tp1_pct / dec!(100));
        let tier2_price = entry_price * (dec!(1) + tp2_pct / dec!(100));
        let tier3_price = entry_price * (dec!(1) + tp3_pct / dec!(100));

        assert_eq!(tier1_price, dec!(0.0015)); // +50%
        assert_eq!(tier2_price, dec!(0.002)); // +100%
        assert_eq!(tier3_price, dec!(0.003)); // +200%
    }

    #[test]
    fn take_profit_taking_amount_calculation() {
        // Reproduce the taking_amount calc from place_take_profit
        let amount: u64 = 1_000_000_000; // 1 token with 9 decimals
        let token_decimals: u8 = 9;
        let target_price = dec!(1.50);

        let human_tokens = Decimal::from(amount) / Decimal::from(10u64.pow(token_decimals as u32));
        assert_eq!(human_tokens, dec!(1));

        let taking_amount = (human_tokens * target_price * Decimal::from(1_000_000u64))
            .to_u64()
            .unwrap_or(0);
        // 1 token * $1.50 * 1_000_000 (USDC decimals) = 1_500_000
        assert_eq!(taking_amount, 1_500_000);
    }

    #[test]
    fn take_profit_zero_amount_rejected() {
        // Tiny positions can compute zero taking_amount
        let amount: u64 = 1; // 1 raw unit = 0.000000001 tokens
        let token_decimals: u8 = 9;
        let target_price = dec!(0.0001);

        let human_tokens = Decimal::from(amount) / Decimal::from(10u64.pow(token_decimals as u32));
        let taking_amount = (human_tokens * target_price * Decimal::from(1_000_000u64))
            .to_u64()
            .unwrap_or(0);

        assert_eq!(
            taking_amount, 0,
            "tiny positions should produce zero taking_amount"
        );
    }

    #[test]
    fn order_params_serializes_slippage_bps() {
        let params = OrderParams {
            making_amount: "1000".to_string(),
            taking_amount: "500".to_string(),
            expired_at: None,
            slippage_bps: Some("200".to_string()),
        };
        let json = serde_json::to_string(&params).unwrap();
        assert!(
            json.contains("\"slippageBps\":\"200\""),
            "expected slippageBps as string in JSON, got: {json}"
        );
        assert!(
            !json.contains("expiredAt"),
            "expiredAt should be omitted when None"
        );
    }

    #[test]
    fn order_params_omits_slippage_bps_when_none() {
        let params = OrderParams {
            making_amount: "1000".to_string(),
            taking_amount: "500".to_string(),
            expired_at: None,
            slippage_bps: None,
        };
        let json = serde_json::to_string(&params).unwrap();
        assert!(
            !json.contains("slippageBps"),
            "slippageBps should be omitted when None, got: {json}"
        );
    }

    #[test]
    fn order_params_serializes_expired_at() {
        let future_ts = 1741000000u64;
        let params = OrderParams {
            making_amount: "1000".to_string(),
            taking_amount: "500".to_string(),
            expired_at: Some(future_ts.to_string()),
            slippage_bps: None,
        };
        let json = serde_json::to_string(&params).unwrap();
        assert!(
            json.contains(&format!("\"expiredAt\":\"{future_ts}\"")),
            "expected expiredAt as string in JSON, got: {json}"
        );
    }
}
