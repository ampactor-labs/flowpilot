//! Jupiter Trigger API client for on-chain limit orders.

use std::sync::Arc;
use std::time::Duration;

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use solana_sdk::signer::keypair::Keypair;
use tracing::{debug, warn};

use crate::config::EdgeConfig;
use crate::types::{
    ExitTier, OrderSide, Position, TriggerManager, TriggerOrder, TriggerOrderStatus, USDC_MINT,
};

const MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(1);

// ── Request / Response structs ──

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateOrderRequest {
    input_mint: String,
    output_mint: String,
    maker: String,
    payer: String,
    making_amount: String,
    taking_amount: String,
    expired_at: Option<String>,
}

#[derive(Deserialize)]
struct CreateOrderResponse {
    order: Option<OrderInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderInfo {
    order_key: String,
}

#[derive(Serialize)]
struct CancelOrderRequest {
    maker: String,
    orders: Vec<String>,
}

#[derive(Deserialize)]
struct GetOrdersResponse {
    orders: Vec<ApiTriggerOrder>,
}

#[derive(Deserialize)]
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
    #[allow(dead_code)]
    wallet: Arc<Keypair>,
    wallet_pubkey: String,
}

impl EdgeTriggerManager {
    /// Create a new trigger manager.
    pub fn new(config: EdgeConfig, wallet: Arc<Keypair>) -> Self {
        use solana_sdk::signer::Signer;
        let wallet_pubkey = wallet.pubkey().to_string();
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("failed to build reqwest client"),
            wallet,
            wallet_pubkey,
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
                            "trigger api request failed, retrying"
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
impl TriggerManager for EdgeTriggerManager {
    async fn place_take_profit(
        &self,
        mint: &str,
        amount: u64,
        target_price: Decimal,
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder> {
        // amount = raw token lamports, target_price = USD per human token
        let human_tokens = Decimal::from(amount) / Decimal::from(10u64.pow(token_decimals as u32));
        let taking_amount = (human_tokens * target_price * Decimal::from(1_000_000u64))
            .to_u64()
            .unwrap_or(0);

        if taking_amount == 0 {
            return Err(anyhow::anyhow!(
                "computed zero taking_amount for take-profit on mint {mint}, skipping"
            ));
        }

        let body = CreateOrderRequest {
            input_mint: mint.to_string(),
            output_mint: USDC_MINT.to_string(),
            maker: self.wallet_pubkey.clone(),
            payer: self.wallet_pubkey.clone(),
            making_amount: amount.to_string(),
            taking_amount: taking_amount.to_string(),
            expired_at: None,
        };

        let url = format!("{}/trigger/v1/createOrder", self.jupiter_base_url());

        debug!(mint, amount, %target_price, "placing take-profit trigger order");

        let resp = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?;
        let resp: CreateOrderResponse = resp.json().await?;
        let order_info = resp
            .order
            .ok_or_else(|| anyhow::anyhow!("no order returned from Jupiter Trigger API"))?;

        Ok(TriggerOrder {
            order_id: order_info.order_key,
            mint: mint.to_string(),
            side: OrderSide::Sell,
            amount,
            target_price,
            status: TriggerOrderStatus::Open,
            tier: Some(ExitTier::TakeProfit1),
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
        // amount = raw token lamports, floor_price = USD per human token
        let human_tokens = Decimal::from(amount) / Decimal::from(10u64.pow(token_decimals as u32));
        let taking_amount = (human_tokens * floor_price * Decimal::from(1_000_000u64))
            .to_u64()
            .unwrap_or(0);

        if taking_amount == 0 {
            return Err(anyhow::anyhow!(
                "computed zero taking_amount for stop-loss on mint {mint}, skipping"
            ));
        }

        let body = CreateOrderRequest {
            input_mint: mint.to_string(),
            output_mint: USDC_MINT.to_string(),
            maker: self.wallet_pubkey.clone(),
            payer: self.wallet_pubkey.clone(),
            making_amount: amount.to_string(),
            taking_amount: taking_amount.to_string(),
            expired_at: None,
        };

        let url = format!("{}/trigger/v1/createOrder", self.jupiter_base_url());

        debug!(mint, amount, %floor_price, "placing stop-loss trigger order");

        let resp = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?;
        let resp: CreateOrderResponse = resp.json().await?;
        let order_info = resp
            .order
            .ok_or_else(|| anyhow::anyhow!("no order returned from Jupiter Trigger API"))?;

        Ok(TriggerOrder {
            order_id: order_info.order_key,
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
            orders: vec![order_id.to_string()],
        };

        let url = format!("{}/trigger/v1/cancelOrder", self.jupiter_base_url());

        debug!(order_id, "cancelling trigger order");

        let resp = self
            .send_with_retry(|| self.add_api_key(self.http.post(&url).json(&body)))
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow::anyhow!(
                "cancel order failed: HTTP {}",
                resp.status()
            ));
        }

        Ok(())
    }

    async fn open_orders(&self) -> anyhow::Result<Vec<TriggerOrder>> {
        let url = format!(
            "{}/trigger/v1/getTriggerOrders?wallet={}&status=open",
            self.jupiter_base_url(),
            self.wallet_pubkey,
        );
        let resp = self
            .send_with_retry(|| self.add_api_key(self.http.get(&url)))
            .await?;
        let resp: GetOrdersResponse = resp.json().await?;

        let orders = resp
            .orders
            .into_iter()
            .map(|o| {
                let amount = o.making_amount.parse::<u64>().unwrap_or(0);
                let taking = o.taking_amount.parse::<u64>().unwrap_or(0);
                let target_price = if amount > 0 {
                    Decimal::from(taking) / Decimal::from(amount)
                } else {
                    Decimal::ZERO
                };
                let status = match o.status.as_str() {
                    "open" => TriggerOrderStatus::Open,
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
        let tp1_pct = self.config.take_profit_tier1_pct;
        let tp2_pct = self.config.take_profit_tier2_pct;
        let tp3_pct = self.config.take_profit_tier3_pct;

        let tier1_price = position.entry_price * (dec!(1) + tp1_pct / dec!(100));
        let tier2_price = position.entry_price * (dec!(1) + tp2_pct / dec!(100));
        let tier3_price = position.entry_price * (dec!(1) + tp3_pct / dec!(100));

        // Convert human token_amount to raw lamports for the API
        let decimals = position.token_decimals;
        let raw_total = position.token_amount * Decimal::from(10u64.pow(decimals as u32));
        let tier1_amount = (raw_total * dec!(33) / dec!(100)).to_u64().unwrap_or(0);
        let tier2_amount = (raw_total * dec!(33) / dec!(100)).to_u64().unwrap_or(0);
        let tier3_amount = (raw_total - Decimal::from(tier1_amount) - Decimal::from(tier2_amount))
            .to_u64()
            .unwrap_or(0);

        if tier1_amount == 0 || tier2_amount == 0 || tier3_amount == 0 {
            return Err(anyhow::anyhow!(
                "computed zero tier amount for graduated exits on mint {}, skipping",
                position.mint,
            ));
        }

        debug!(
            mint = %position.mint,
            %tier1_price, %tier2_price, %tier3_price,
            tier1_amount, tier2_amount, tier3_amount,
            "placing graduated exit orders"
        );

        let (r1, r2, r3) = tokio::join!(
            self.place_take_profit(&position.mint, tier1_amount, tier1_price, decimals),
            self.place_take_profit(&position.mint, tier2_amount, tier2_price, decimals),
            self.place_take_profit(&position.mint, tier3_amount, tier3_price, decimals),
        );

        let mut order1 = r1?;
        let mut order2 = r2?;
        let mut order3 = r3?;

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
