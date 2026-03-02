//! Paper trading executor and trigger manager for risk-free testing.
//!
//! Uses real Jupiter prices but simulates execution without touching the chain.

use std::collections::HashMap;
use std::sync::Mutex;

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use tracing::debug;

use crate::config::EdgeConfig;
use crate::types::{
    ExitTier, OrderSide, Position, SwapExecutor, SwapOrder, SwapResult, TriggerManager,
    TriggerOrder, TriggerOrderStatus, USDC_MINT,
};

/// Jupiter Price API v3 entry.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceEntry {
    usd_price: Option<f64>,
}

/// Paper trading swap executor using real Jupiter prices.
pub struct PaperExecutor {
    config: EdgeConfig,
    http: reqwest::Client,
    balance_usdc: Mutex<Decimal>,
}

impl PaperExecutor {
    /// Create a new paper executor with initial USDC balance from config.
    pub fn new(config: EdgeConfig) -> Self {
        let balance = config.total_budget_usd;
        Self {
            config,
            http: reqwest::Client::new(),
            balance_usdc: Mutex::new(balance),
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
}

#[async_trait::async_trait]
impl SwapExecutor for PaperExecutor {
    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult> {
        // Get real prices for input and output mints.
        let input_price = self.get_price(&order.input_mint).await?;
        let output_price = self.get_price(&order.output_mint).await?;

        let in_amount_dec = Decimal::from(order.amount_lamports);

        // Simulate fill with 0.3% slippage.
        let slippage_factor = Decimal::new(997, 3); // 0.997

        if order.input_mint == USDC_MINT {
            // Buying token with USDC.
            // in_amount is USDC lamports (6 decimals). Convert to USD.
            let in_usd = in_amount_dec / Decimal::new(1_000_000, 0);
            let tokens_received = in_usd / Decimal::try_from(output_price)? * slippage_factor;

            let mut balance = self.balance_usdc.lock().unwrap();
            if *balance < in_usd {
                return Err(anyhow::anyhow!(
                    "paper: insufficient USDC balance ({} < {})",
                    *balance,
                    in_usd
                ));
            }
            *balance -= in_usd;
            debug!(
                balance_usdc = %*balance,
                tokens_received = %tokens_received,
                "paper buy executed"
            );

            // Express out_amount in token's smallest unit (assume 9 decimals for SPL tokens).
            let out_raw = tokens_received * Decimal::new(1_000_000_000, 0);
            Ok(SwapResult {
                signature: format!("PAPER-{}", uuid::Uuid::new_v4()),
                input_mint: order.input_mint.clone(),
                output_mint: order.output_mint.clone(),
                in_amount: order.amount_lamports.to_string(),
                out_amount: out_raw.round().to_string(),
                price_impact: Some(0.3),
            })
        } else {
            // Selling token to USDC.
            // in_amount is token lamports (assume 9 decimals).
            let token_amount = in_amount_dec / Decimal::new(1_000_000_000, 0);
            let usd_received = token_amount * Decimal::try_from(input_price)? * slippage_factor;

            let mut balance = self.balance_usdc.lock().unwrap();
            *balance += usd_received;
            debug!(
                balance_usdc = %*balance,
                usd_received = %usd_received,
                "paper sell executed"
            );

            // Express out_amount in USDC lamports (6 decimals).
            let out_raw = usd_received * Decimal::new(1_000_000, 0);
            Ok(SwapResult {
                signature: format!("PAPER-{}", uuid::Uuid::new_v4()),
                input_mint: order.input_mint.clone(),
                output_mint: order.output_mint.clone(),
                in_amount: order.amount_lamports.to_string(),
                out_amount: out_raw.round().to_string(),
                price_impact: Some(0.3),
            })
        }
    }

    async fn get_price(&self, mint: &str) -> anyhow::Result<f64> {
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

/// Paper trading trigger manager (simulates on-chain limit orders).
pub struct PaperTriggerManager {
    #[allow(dead_code)]
    config: EdgeConfig,
    #[allow(dead_code)]
    http: reqwest::Client,
    orders: Mutex<Vec<TriggerOrder>>,
}

impl PaperTriggerManager {
    /// Create a new paper trigger manager.
    pub fn new(config: EdgeConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::new(),
            orders: Mutex::new(Vec::new()),
        }
    }

    /// Check if any paper trigger orders should have filled at current prices.
    /// Returns filled orders. Caller should process them.
    pub async fn check_triggers(&self, price_map: &HashMap<String, f64>) -> Vec<TriggerOrder> {
        let mut orders = self.orders.lock().unwrap();
        let mut filled = Vec::new();

        for order in orders.iter_mut() {
            if order.status != TriggerOrderStatus::Open {
                continue;
            }
            let Some(&current_price) = price_map.get(&order.mint) else {
                continue;
            };
            let target = order.target_price.to_f64().unwrap_or(0.0);

            let should_fill = match order.side {
                OrderSide::Sell => {
                    if order.tier == Some(ExitTier::TrailingStop) {
                        // Stop-loss: fill when price drops to or below target.
                        current_price <= target
                    } else {
                        // Take-profit: fill when price rises to or above target.
                        current_price >= target
                    }
                }
                OrderSide::Buy => current_price <= target,
            };

            if should_fill {
                order.status = TriggerOrderStatus::Filled;
                filled.push(order.clone());
            }
        }

        filled
    }
}

#[async_trait::async_trait]
impl TriggerManager for PaperTriggerManager {
    async fn place_take_profit(
        &self,
        mint: &str,
        amount: u64,
        target_price: Decimal,
    ) -> anyhow::Result<TriggerOrder> {
        let order = TriggerOrder {
            order_id: format!("PAPER-TRIGGER-{}", uuid::Uuid::new_v4()),
            mint: mint.to_string(),
            side: OrderSide::Sell,
            amount,
            target_price,
            status: TriggerOrderStatus::Open,
            tier: Some(ExitTier::TakeProfit1), // Caller should set tier via place_graduated_exits
            created_at: chrono::Utc::now().timestamp(),
        };

        let mut orders = self.orders.lock().unwrap();
        orders.push(order.clone());
        debug!(order_id = %order.order_id, mint, %target_price, "paper take-profit placed");

        Ok(order)
    }

    async fn place_stop_loss(
        &self,
        mint: &str,
        amount: u64,
        floor_price: Decimal,
    ) -> anyhow::Result<TriggerOrder> {
        let order = TriggerOrder {
            order_id: format!("PAPER-TRIGGER-{}", uuid::Uuid::new_v4()),
            mint: mint.to_string(),
            side: OrderSide::Sell,
            amount,
            target_price: floor_price,
            status: TriggerOrderStatus::Open,
            tier: Some(ExitTier::TrailingStop),
            created_at: chrono::Utc::now().timestamp(),
        };

        let mut orders = self.orders.lock().unwrap();
        orders.push(order.clone());
        debug!(order_id = %order.order_id, mint, %floor_price, "paper stop-loss placed");

        Ok(order)
    }

    async fn cancel_order(&self, order_id: &str) -> anyhow::Result<()> {
        let mut orders = self.orders.lock().unwrap();
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or_else(|| anyhow::anyhow!("paper trigger order not found: {}", order_id))?;

        order.status = TriggerOrderStatus::Cancelled;
        debug!(order_id, "paper trigger order cancelled");
        Ok(())
    }

    async fn get_open_orders(&self) -> anyhow::Result<Vec<TriggerOrder>> {
        let orders = self.orders.lock().unwrap();
        Ok(orders
            .iter()
            .filter(|o| o.status == TriggerOrderStatus::Open)
            .cloned()
            .collect())
    }

    async fn place_graduated_exits(
        &self,
        position: &Position,
    ) -> anyhow::Result<Vec<TriggerOrder>> {
        let entry = position.entry_price;
        let total_tokens = position.remaining_tokens;

        // TP1: sell 33% at entry * 1.5
        let tp1_amount = (total_tokens * Decimal::new(33, 2)).to_u64().unwrap_or(0);
        let tp1_price = entry * Decimal::new(15, 1); // 1.5x

        // TP2: sell 33% at entry * 2.0
        let tp2_amount = (total_tokens * Decimal::new(33, 2)).to_u64().unwrap_or(0);
        let tp2_price = entry * Decimal::new(2, 0); // 2.0x

        // TP3: sell remaining at entry * 3.0
        let tp3_amount = total_tokens
            .to_u64()
            .unwrap_or(0)
            .saturating_sub(tp1_amount)
            .saturating_sub(tp2_amount);
        let tp3_price = entry * Decimal::new(3, 0); // 3.0x

        let mut result = Vec::with_capacity(3);

        // Place TP1
        let mut tp1 = self
            .place_take_profit(&position.mint, tp1_amount, tp1_price)
            .await?;
        tp1.tier = Some(ExitTier::TakeProfit1);
        // Update in storage
        {
            let mut orders = self.orders.lock().unwrap();
            if let Some(o) = orders.iter_mut().find(|o| o.order_id == tp1.order_id) {
                o.tier = Some(ExitTier::TakeProfit1);
            }
        }
        result.push(tp1);

        // Place TP2
        let mut tp2 = self
            .place_take_profit(&position.mint, tp2_amount, tp2_price)
            .await?;
        tp2.tier = Some(ExitTier::TakeProfit2);
        {
            let mut orders = self.orders.lock().unwrap();
            if let Some(o) = orders.iter_mut().find(|o| o.order_id == tp2.order_id) {
                o.tier = Some(ExitTier::TakeProfit2);
            }
        }
        result.push(tp2);

        // Place TP3
        let mut tp3 = self
            .place_take_profit(&position.mint, tp3_amount, tp3_price)
            .await?;
        tp3.tier = Some(ExitTier::TakeProfit3);
        {
            let mut orders = self.orders.lock().unwrap();
            if let Some(o) = orders.iter_mut().find(|o| o.order_id == tp3.order_id) {
                o.tier = Some(ExitTier::TakeProfit3);
            }
        }
        result.push(tp3);

        debug!(
            mint = %position.mint,
            "placed 3 graduated paper exit orders"
        );

        Ok(result)
    }

    async fn update_trailing_stop(
        &self,
        old_order_id: &str,
        mint: &str,
        amount: u64,
        new_floor: Decimal,
    ) -> anyhow::Result<TriggerOrder> {
        // Cancel the old stop-loss order.
        self.cancel_order(old_order_id).await?;
        // Place a new one at the higher floor.
        self.place_stop_loss(mint, amount, new_floor).await
    }
}
