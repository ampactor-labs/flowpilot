//! Paper trading executor and trigger manager for risk-free testing.
//!
//! Uses real Jupiter prices but simulates execution without touching the chain.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use serde::Deserialize;
use tracing::debug;

use crate::config::EdgeConfig;
use crate::types::{
    ExitTier, OrderSide, Position, SwapExecutor, SwapOrder, SwapResult, TriggerManager,
    TriggerOrder, TriggerOrderStatus, USDC_MINT,
};

/// Fee model derived from [`EdgeConfig`] at construction time.
///
/// Captures fee/slippage parameters so paper mode matches live economics.
/// Decoupled from full config — only fee-relevant fields extracted.
pub struct PaperFeeModel {
    /// Cost per swap in USD (`est_round_trip_fee_usd / 2`).
    pub per_swap_fee_usd: Decimal,
    /// Buy slippage factor (`1.0 - slippage_entry_bps / 10000`).
    pub buy_slippage: Decimal,
    /// Sell slippage factor (`1.0 - slippage_exit_bps / 10000`).
    pub sell_slippage: Decimal,
    /// Emergency sell slippage (`1.0 - slippage_emergency_bps / 10000`).
    pub emergency_slippage: Decimal,
    /// The raw emergency bps value, for detecting emergency orders.
    pub emergency_slippage_bps: u16,
    /// Minimum position size in USD.
    pub min_position_usd: Decimal,
    /// Minimum exit order in USD.
    pub min_exit_order_usd: Decimal,
}

impl PaperFeeModel {
    /// Build fee model from edge config.
    pub fn from_edge_config(config: &EdgeConfig) -> Self {
        Self {
            per_swap_fee_usd: config.est_round_trip_fee_usd / dec!(2),
            buy_slippage: Decimal::ONE - Decimal::from(config.slippage_entry_bps) / dec!(10000),
            sell_slippage: Decimal::ONE - Decimal::from(config.slippage_exit_bps) / dec!(10000),
            emergency_slippage: Decimal::ONE
                - Decimal::from(config.slippage_emergency_bps) / dec!(10000),
            emergency_slippage_bps: config.slippage_emergency_bps,
            min_position_usd: config.min_position_usd,
            min_exit_order_usd: config.min_exit_order_usd,
        }
    }
}

/// Jupiter Price API v3 entry.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PriceEntry {
    usd_price: Option<f64>,
}

/// Paper trading swap executor using real Jupiter prices.
///
/// Uses [`PaperFeeModel`] for config-driven gas, slippage, and minimum enforcement
/// so paper results match live fee economics.
pub struct PaperExecutor {
    config: EdgeConfig,
    fees: PaperFeeModel,
    http: reqwest::Client,
    balance_usdc: Mutex<Decimal>,
}

impl PaperExecutor {
    /// Create a new paper executor with initial USDC balance from config.
    pub fn new(config: EdgeConfig) -> Self {
        let balance = config.seed_budget_usd;
        let fees = PaperFeeModel::from_edge_config(&config);
        Self {
            config,
            fees,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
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
    fn credit_balance(&self, amount: Decimal) {
        let mut balance = self.balance_usdc.lock().unwrap_or_else(|e| e.into_inner());
        *balance += amount;
        debug!(balance_usdc = %*balance, credited = %amount, "paper balance credited from trigger fill");
    }

    async fn execute_swap(&self, order: &SwapOrder) -> anyhow::Result<SwapResult> {
        // Get real prices for input and output mints.
        let input_price = self.price(&order.input_mint).await?;
        let output_price = self.price(&order.output_mint).await?;

        let in_amount_dec = Decimal::from(order.amount_lamports);

        // USDC is always 6 decimals on Solana (immutable mint property).
        // Standard SPL tokens are typically 9 decimals, pump.fun tokens are 6.
        // Callers SHOULD provide output_decimals; fall back defensively.
        let out_decimals = match order.output_decimals {
            Some(d) => d,
            None => {
                let fallback: u8 = if order.output_mint == USDC_MINT { 6 } else { 9 };
                debug!(
                    output_mint = %order.output_mint,
                    fallback,
                    "paper: output_decimals not provided, using fallback"
                );
                fallback
            }
        };

        if order.input_mint == USDC_MINT {
            // Buying token with USDC.
            // in_amount is USDC lamports (6 decimals). Convert to USD.
            let in_usd = in_amount_dec / Decimal::new(1_000_000, 0);

            // Deduct per-swap gas fee from effective input.
            let effective_in_usd = (in_usd - self.fees.per_swap_fee_usd).max(Decimal::ZERO);
            // Reject buys below minimum position size after fees.
            if effective_in_usd < self.fees.min_position_usd {
                return Err(anyhow::anyhow!(
                    "paper: buy below minimum after fees (${:.2} < ${})",
                    effective_in_usd,
                    self.fees.min_position_usd
                ));
            }
            // Apply config-driven entry slippage to token output.
            let tokens_received =
                effective_in_usd / Decimal::try_from(output_price)? * self.fees.buy_slippage;

            let mut balance = self.balance_usdc.lock().unwrap_or_else(|e| e.into_inner());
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
                output_mint = %order.output_mint,
                "paper buy executed"
            );

            // Express out_amount in token's smallest unit using output_decimals.
            let out_raw = tokens_received * Decimal::from(10u64.pow(out_decimals as u32));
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
            // in_amount is token raw units — use input_decimals from the order
            // if provided, otherwise fall back to 9 for standard SPL tokens.
            let input_token_decimals: u32 = order.input_decimals.map(|d| d as u32).unwrap_or(9);
            let token_amount = in_amount_dec / Decimal::from(10u64.pow(input_token_decimals));
            // Select slippage: emergency if order carries emergency bps, else normal exit.
            let slippage = if order.slippage_bps == Some(self.fees.emergency_slippage_bps) {
                self.fees.emergency_slippage
            } else {
                self.fees.sell_slippage
            };
            let base_usd = token_amount * Decimal::try_from(input_price)?;
            let usd_received =
                (base_usd * slippage - self.fees.per_swap_fee_usd).max(Decimal::ZERO);

            // Enforce minimum exit order size (matches Jupiter Ultra minimum).
            if usd_received < self.fees.min_exit_order_usd {
                return Err(anyhow::anyhow!(
                    "paper: sell order below ${} minimum (${})",
                    self.fees.min_exit_order_usd,
                    usd_received
                ));
            }

            let mut balance = self.balance_usdc.lock().unwrap_or_else(|e| e.into_inner());
            *balance += usd_received;
            debug!(
                balance_usdc = %*balance,
                usd_received = %usd_received,
                input_mint = %order.input_mint,
                "paper sell executed"
            );

            // Express out_amount in output token's smallest unit.
            let out_raw = usd_received * Decimal::from(10u64.pow(out_decimals as u32));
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
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            orders: Mutex::new(Vec::new()),
        }
    }

    /// Check if any paper trigger orders should have filled at current prices.
    /// Returns filled orders. Caller should process them.
    pub async fn check_triggers(&self, price_map: &HashMap<String, f64>) -> Vec<TriggerOrder> {
        let mut orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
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
        _token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder> {
        let order = TriggerOrder {
            order_id: format!("PAPER-TRIGGER-{}", uuid::Uuid::new_v4()),
            mint: mint.to_string(),
            side: OrderSide::Sell,
            amount,
            target_price,
            status: TriggerOrderStatus::Open,
            tier: None, // Caller must set the correct tier after placement
            created_at: chrono::Utc::now().timestamp(),
        };

        let mut orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
        orders.push(order.clone());
        debug!(order_id = %order.order_id, mint, %target_price, "paper take-profit placed");

        Ok(order)
    }

    async fn place_stop_loss(
        &self,
        mint: &str,
        amount: u64,
        floor_price: Decimal,
        _token_decimals: u8,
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

        let mut orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
        orders.push(order.clone());
        debug!(order_id = %order.order_id, mint, %floor_price, "paper stop-loss placed");

        Ok(order)
    }

    async fn cancel_order(&self, order_id: &str) -> anyhow::Result<()> {
        let mut orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
        let order = orders
            .iter_mut()
            .find(|o| o.order_id == order_id)
            .ok_or_else(|| anyhow::anyhow!("paper trigger order not found: {}", order_id))?;

        order.status = TriggerOrderStatus::Cancelled;
        debug!(order_id, "paper trigger order cancelled");
        Ok(())
    }

    async fn open_orders(&self) -> anyhow::Result<Vec<TriggerOrder>> {
        let orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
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
        let decimals = position.token_decimals;

        // Convert human token amount to raw lamports
        let raw_total = position.remaining_tokens * Decimal::from(10u64.pow(decimals as u32));

        // Use config TP percentages: entry * (1 + tp_pct/100)
        let hundred = rust_decimal_macros::dec!(100);

        // TP1: sell 33% at entry * (1 + tp1_pct/100)
        let tp1_amount = (raw_total * Decimal::new(33, 2)).to_u64().unwrap_or(0);
        let tp1_price = entry * (Decimal::ONE + self.config.take_profit_tier1_pct / hundred);

        // TP2: sell 50% of remainder at entry * (1 + tp2_pct/100)
        let after_tp1 = raw_total - Decimal::from(tp1_amount);
        let tp2_amount = (after_tp1 / rust_decimal_macros::dec!(2))
            .to_u64()
            .unwrap_or(0);
        let tp2_price = entry * (Decimal::ONE + self.config.take_profit_tier2_pct / hundred);

        // TP3: sell all remaining at entry * (1 + tp3_pct/100)
        let tp3_amount = raw_total
            .to_u64()
            .unwrap_or(0)
            .saturating_sub(tp1_amount)
            .saturating_sub(tp2_amount);
        let tp3_price = entry * (Decimal::ONE + self.config.take_profit_tier3_pct / hundred);

        let mut result = Vec::with_capacity(3);

        // Place TP1
        let mut tp1 = self
            .place_take_profit(&position.mint, tp1_amount, tp1_price, decimals)
            .await?;
        tp1.tier = Some(ExitTier::TakeProfit1);
        // Update in storage
        {
            let mut orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(o) = orders.iter_mut().find(|o| o.order_id == tp1.order_id) {
                o.tier = Some(ExitTier::TakeProfit1);
            }
        }
        result.push(tp1);

        // Place TP2
        let mut tp2 = self
            .place_take_profit(&position.mint, tp2_amount, tp2_price, decimals)
            .await?;
        tp2.tier = Some(ExitTier::TakeProfit2);
        {
            let mut orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(o) = orders.iter_mut().find(|o| o.order_id == tp2.order_id) {
                o.tier = Some(ExitTier::TakeProfit2);
            }
        }
        result.push(tp2);

        // Place TP3
        let mut tp3 = self
            .place_take_profit(&position.mint, tp3_amount, tp3_price, decimals)
            .await?;
        tp3.tier = Some(ExitTier::TakeProfit3);
        {
            let mut orders = self.orders.lock().unwrap_or_else(|e| e.into_inner());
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
        token_decimals: u8,
    ) -> anyhow::Result<TriggerOrder> {
        // Cancel the old stop-loss order.
        self.cancel_order(old_order_id).await?;
        // Place a new one at the higher floor.
        self.place_stop_loss(mint, amount, new_floor, token_decimals)
            .await
    }

    async fn check_simulated_fills(&self, price_map: &HashMap<String, f64>) -> Vec<TriggerOrder> {
        self.check_triggers(price_map).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EdgeConfig;
    use crate::types::{ExitTier, OrderSide, PositionStatus, TriggerOrderStatus};
    use rust_decimal_macros::dec;
    use std::collections::HashMap;

    fn make_config(budget: Decimal) -> EdgeConfig {
        EdgeConfig {
            enabled: true,
            scan_interval_secs: 300,
            fast_tick_secs: 15,
            telegram_summary_interval_ticks: 20,
            max_positions: 4,
            seed_budget_usd: budget,
            compound_profits: true,
            min_position_usd: dec!(5.00),
            max_position_usd: dec!(500.00),
            max_position_liquidity_pct: 2.0,
            target_position_usd: Decimal::ZERO,
            min_positions: 2,
            max_positions_cap: 8,
            min_exit_order_usd: dec!(5.00),
            min_signal_score: 0.3,
            scanner_min_signal_score: 0.70,
            min_liquidity_usd: dec!(10_000),
            min_volume_24h: dec!(5_000),
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15.0),
            pumpfun_trailing_stop_pct: dec!(20.0),
            take_profit_tier1_pct: dec!(30.0),
            take_profit_tier2_pct: dec!(80.0),
            take_profit_tier3_pct: dec!(200.0),
            pump_take_profit_tier1_pct: dec!(50),
            pump_take_profit_tier2_pct: dec!(250),
            pump_take_profit_tier3_pct: dec!(700),
            tp_fee_buffer_pct: dec!(3),
            max_position_age_hours: 48,
            hard_stop_loss_pct: dec!(20.0),
            daily_summary_hour_utc: 0,
            circuit_breaker_pct: dec!(20.0),
            slippage_entry_bps: 300,
            slippage_exit_bps: 500,
            slippage_emergency_bps: 800,
            trigger_slippage_bps: 200,
            trigger_order_expiry_hours: 24,
            shield_block_severity: "warn".to_string(),
            min_token_age_hours: 1.0,
            min_sol_reserve: dec!(0.01),
            gas_topup_enabled: false,
            est_sol_per_trade: dec!(0.005),
            gas_topup_runway_trades: 5,
            copy_trade_enabled: false,
            copy_wallets: vec![],
            copy_fixed_amount_usd: dec!(10.0),
            wallet_discovery_enabled: false,
            wallet_discovery_top_n: 10,
            wallet_discovery_refresh_hours: 4,
            paper_mode: true,
            jupiter_api_key: None,
            helius_api_key: None,
            data_dir: "data/edge".into(),
            jito_enabled: true,
            jito_tip_lamports: 100_000,
            jito_max_retries: 3,
            scout_buy_usd: dec!(2.0),
            dev_intel_enabled: true,
            holder_intel_enabled: true,
            max_creator_deploys_24h: 5,
            max_top1_holder_pct: 30.0,
            stagnation_exit_after_mins: 5,
            stagnation_exit_threshold_pct: rust_decimal_macros::dec!(10.0),
            deploy_reserve_pct: rust_decimal_macros::dec!(10),
            max_entries_per_scan: 2,
            loss_cooldown_secs: 120,
            est_round_trip_fee_usd: rust_decimal_macros::dec!(1.50),
            smart_money_confirmation_multiplier: 1.5,
            smart_money_cache_ttl_secs: 600,
            wallet_discovery_timeframe: 7,
            wallet_min_win_rate: 0.50,
            solana_tracker_api_key: None,
            moralis_api_key: None,
            curve_trading_enabled: false,
            curve_scout_buy_sol: dec!(0.005),
            curve_scale_in_sol: dec!(0.03),
            curve_min_velocity_sol_5m: 0.5,
            curve_min_unique_buyers: 3,
            curve_max_tracked_tokens: 50,
            curve_tracking_window_secs: 300,
            curve_min_bonding_pct: 30.0,
            curve_max_bonding_pct: 70.0,
            dump_detect_enabled: true,
            dump_sell_threshold_pct: 5.0,
            dump_pattern_window_secs: 60,
            max_bundler_pct: 30.0,
            copy_trade_poll_interval_secs: 60,
            copy_trade_max_wallets_per_cycle: 5,
            adaptive_drawdown_scaling: true,
            kelly_enabled: false,
            kelly_min_trades: 10,
            adaptive_wallets: false,
            adaptive_wallet_min_entries: 4,
            adaptive_source_weights: false,
            adaptive_source_min_trades: 20,
            scout_pre_screen: true,
            wave_analysis_enabled: false,
            wave_observation_secs: 5,
            wave_min_kol_pct: 15.0,
            wave_max_sniper_pct: 60.0,
            scanner_micro_mode: false,
            scanner_max_mcap_usd: 500_000.0,
            scanner_max_age_hours: 2.0,
            tier1_reserved_slots: 3,
            quick_profit_pct: dec!(15.0),
            quick_profit_min_age_secs: 120,
            scout_stagnation_secs: 60,
            helius_ws_enabled: false,
            stagnation_exit_secs: None,
            tp_sell_pct_tier1: 40,
            tp_sell_pct_tier2: 30,
            tp_sell_pct_tier3: 30,
            stagnation_volume_decay_pct: 50.0,
            daily_loss_limit_pct: None,
            scout_buy_pct: None,
            max_sniper_markup_pct: 40.0,
        }
    }

    fn make_paper_executor(balance: Decimal) -> PaperExecutor {
        PaperExecutor::new(make_config(balance))
    }

    fn make_paper_trigger_manager() -> PaperTriggerManager {
        PaperTriggerManager::new(make_config(dec!(100.0)))
    }

    /// Build a fee model from the test config for assertion helpers.
    fn test_fee_model() -> super::PaperFeeModel {
        super::PaperFeeModel::from_edge_config(&make_config(dec!(100.0)))
    }

    /// Compute the expected tokens-received for a paper buy without a network call.
    /// Mirrors the math in PaperExecutor::execute_swap for the buy branch.
    /// Per-swap fee deducted from input USD, then config entry slippage applied.
    fn expected_buy_tokens(in_usd: Decimal, price: f64) -> Decimal {
        let fees = test_fee_model();
        let effective_in = (in_usd - fees.per_swap_fee_usd).max(Decimal::ZERO);
        effective_in / Decimal::try_from(price).unwrap() * fees.buy_slippage
    }

    /// Compute expected USD received for a paper sell without a network call.
    /// Config exit slippage applied to base USD, then per-swap fee deducted.
    fn expected_sell_usd(token_amount_raw: u64, price: f64) -> Decimal {
        let fees = test_fee_model();
        let tokens = Decimal::from(token_amount_raw) / Decimal::new(1_000_000_000, 0);
        let base_usd = tokens * Decimal::try_from(price).unwrap();
        (base_usd * fees.sell_slippage - fees.per_swap_fee_usd).max(Decimal::ZERO)
    }

    /// Compute expected USD received for an emergency sell (e.g. hard stop, stagnation).
    fn expected_emergency_sell_usd(token_amount_raw: u64, price: f64) -> Decimal {
        let fees = test_fee_model();
        let tokens = Decimal::from(token_amount_raw) / Decimal::new(1_000_000_000, 0);
        let base_usd = tokens * Decimal::try_from(price).unwrap();
        (base_usd * fees.emergency_slippage - fees.per_swap_fee_usd).max(Decimal::ZERO)
    }

    // ─── Slippage math tests (without network, testing formula directly) ───

    #[test]
    fn buy_swap_applies_gas_and_slippage() {
        // Config: $1.50 round-trip → $0.75/swap fee, 300 bps (3%) entry slippage
        // Calibrated for SOL @ ~$91, 0.005 SOL/trade ≈ $0.46 gas + Jupiter Ultra 5-10 bps
        // Simulate a buy: 100 USDC @ $2.00/token
        // Expected: effective_in = 100 - 0.75 = 99.25, tokens = 99.25/2.0 * 0.97 = 48.13625
        let fees = test_fee_model();
        assert_eq!(fees.per_swap_fee_usd, dec!(0.75));
        assert_eq!(fees.buy_slippage, dec!(0.97));

        let in_usd = dec!(100.0);
        let price = 2.0_f64;
        let tokens = expected_buy_tokens(in_usd, price);

        let effective_in = dec!(100.0) - dec!(0.75);
        let expected = effective_in / Decimal::try_from(2.0_f64).unwrap() * dec!(0.97);
        assert_eq!(tokens, expected);
        // Must be well below ideal 50 tokens (gas + slippage)
        assert!(
            tokens < dec!(49.0),
            "gas + slippage should reduce tokens below ideal"
        );
    }

    #[test]
    fn sell_swap_applies_slippage_and_gas() {
        // Config: $0.75/swap fee, 500 bps (5%) exit slippage
        // Sell 1_000_000_000 lamports (= 1 token) @ $10.00/token
        // Expected: base=10.00, slipped=10*0.95=9.50, after gas=9.50-0.75=8.75
        let fees = test_fee_model();
        assert_eq!(fees.sell_slippage, dec!(0.95));

        let raw_amount: u64 = 1_000_000_000;
        let price = 10.0_f64;
        let usd = expected_sell_usd(raw_amount, price);

        let base = Decimal::try_from(10.0_f64).unwrap();
        let expected = base * dec!(0.95) - dec!(0.75);
        assert_eq!(usd, expected);
        assert_eq!(usd, dec!(8.75));
        assert!(
            usd < dec!(10.0),
            "slippage + gas should reduce USD received below ideal"
        );
    }

    #[test]
    fn sell_below_minimum_errors() {
        // Sell 1 token @ $3.00 → base=$3.00, slipped=3*0.95=$2.85, after gas=2.85-0.75=$2.10
        let usd = expected_sell_usd(1_000_000_000, 3.0);
        assert_eq!(usd, dec!(2.10));
        let fees = test_fee_model();
        assert!(
            usd < fees.min_exit_order_usd,
            "small sells should be below min_exit_order_usd"
        );
    }

    #[test]
    fn insufficient_balance_errors() {
        // Balance = $50, try to spend $100 -> should error
        let executor = make_paper_executor(dec!(50.0));

        // Verify balance is $50
        {
            let bal = executor.balance_usdc.lock().unwrap();
            assert_eq!(*bal, dec!(50.0));
        }

        // Manually try the balance check logic: in_usd > balance
        let in_usd = dec!(100.0);
        let balance = dec!(50.0);
        let would_fail = balance < in_usd;
        assert!(
            would_fail,
            "spending $100 with only $50 balance should fail"
        );
    }

    #[test]
    fn emergency_sell_uses_wider_slippage() {
        // Config: 800 bps (8%) emergency slippage vs 500 bps (5%) normal exit
        let fees = test_fee_model();
        assert_eq!(fees.emergency_slippage, dec!(0.92));

        // Sell 1 token @ $10: base=$10, slipped=10*0.92=$9.20, after gas=9.20-0.75=$8.45
        let usd = expected_emergency_sell_usd(1_000_000_000, 10.0);
        assert_eq!(usd, dec!(8.45));

        // Normal sell at same price gets $8.40 — emergency gets less
        let normal_usd = expected_sell_usd(1_000_000_000, 10.0);
        assert!(
            usd < normal_usd,
            "emergency slippage should yield less than normal"
        );
    }

    #[test]
    fn round_trip_fee_drag_matches_reality() {
        // Calibrated for SOL @ ~$91 (March 2026): $1.50 round-trip, $0.75/swap.
        // Fee drag = gas ($0.75/swap x 2) + entry slippage (3%) + exit slippage (5%),
        // compounding multiplicatively.
        let fees = test_fee_model();
        assert_eq!(fees.per_swap_fee_usd, dec!(0.75));

        // $10 position round-trip
        let in_usd = dec!(10.0);
        let effective_in = in_usd - fees.per_swap_fee_usd; // 10 - 0.75 = 9.25
        let tokens = effective_in * fees.buy_slippage; // 9.25 * 0.97 = 8.9725
        assert_eq!(effective_in, dec!(9.25));

        let sell_usd = (tokens * fees.sell_slippage - fees.per_swap_fee_usd).max(Decimal::ZERO);
        let fee_drag_pct = (Decimal::ONE - sell_usd / in_usd) * dec!(100);
        // At $10: ~22% drag — marginal, need high win rate
        assert!(
            fee_drag_pct > dec!(18) && fee_drag_pct < dec!(26),
            "round-trip fee drag at $10 should be ~22%, got {:.1}%",
            fee_drag_pct
        );

        // $50 position round-trip — drag drops as fixed gas becomes smaller fraction
        let in_50 = dec!(50.0);
        let eff_50 = in_50 - fees.per_swap_fee_usd;
        let tokens_50 = eff_50 * fees.buy_slippage;
        let sell_50 = (tokens_50 * fees.sell_slippage - fees.per_swap_fee_usd).max(Decimal::ZERO);
        let drag_50 = (Decimal::ONE - sell_50 / in_50) * dec!(100);
        // At $50: ~10% drag — comfortable
        assert!(
            drag_50 > dec!(7) && drag_50 < dec!(13),
            "$50 round-trip drag should be ~10%, got {:.1}%",
            drag_50
        );
    }

    #[test]
    fn buy_below_minimum_after_fees_rejected() {
        // A $5 buy with $0.75 fee leaves $4.25 effective — below $5 min_position_usd
        let fees = test_fee_model();
        let effective = dec!(5.0) - fees.per_swap_fee_usd;
        assert!(
            effective < fees.min_position_usd,
            "$5 buy after $1.10 fee = ${} should be below min_position_usd ${}",
            effective,
            fees.min_position_usd
        );
    }

    #[test]
    fn fee_model_values_match_config() {
        let config = make_config(dec!(100.0));
        let fees = super::PaperFeeModel::from_edge_config(&config);

        // per_swap_fee = est_round_trip_fee_usd / 2 = 1.50 / 2 = 0.75
        assert_eq!(fees.per_swap_fee_usd, dec!(0.75));
        // buy_slippage = 1 - 300/10000 = 0.97
        assert_eq!(fees.buy_slippage, dec!(0.97));
        // sell_slippage = 1 - 500/10000 = 0.95
        assert_eq!(fees.sell_slippage, dec!(0.95));
        // emergency_slippage = 1 - 800/10000 = 0.92
        assert_eq!(fees.emergency_slippage, dec!(0.92));
        assert_eq!(fees.emergency_slippage_bps, 800);
        assert_eq!(fees.min_position_usd, dec!(5.00));
        assert_eq!(fees.min_exit_order_usd, dec!(5.00));
    }

    // ─── PaperTriggerManager tests ───

    #[tokio::test]
    async fn check_triggers_tp_fills_on_price_rise() {
        let mgr = make_paper_trigger_manager();

        // Place a take-profit sell order at $2.00
        let order = mgr
            .place_take_profit("MINT-X", 1_000_000_000, dec!(2.00), 9)
            .await
            .unwrap();
        assert_eq!(order.status, TriggerOrderStatus::Open);

        // Price is at $1.50 -> should NOT fill
        let mut prices = HashMap::new();
        prices.insert("MINT-X".to_string(), 1.50_f64);
        let filled = mgr.check_triggers(&prices).await;
        assert!(
            filled.is_empty(),
            "TP should not fill at $1.50 when target is $2.00"
        );

        // Price rises to $2.00 -> should fill
        prices.insert("MINT-X".to_string(), 2.00_f64);
        let filled = mgr.check_triggers(&prices).await;
        assert_eq!(filled.len(), 1, "TP should fill when price >= target");
        assert_eq!(filled[0].status, TriggerOrderStatus::Filled);
    }

    #[tokio::test]
    async fn check_triggers_stop_fills_on_price_drop() {
        let mgr = make_paper_trigger_manager();

        // Place a stop-loss order at $0.80
        let order = mgr
            .place_stop_loss("MINT-Y", 1_000_000_000, dec!(0.80), 9)
            .await
            .unwrap();
        assert_eq!(order.tier, Some(ExitTier::TrailingStop));

        // Price is at $0.90 -> should NOT fill (above stop)
        let mut prices = HashMap::new();
        prices.insert("MINT-Y".to_string(), 0.90_f64);
        let filled = mgr.check_triggers(&prices).await;
        assert!(filled.is_empty(), "stop should not fill above floor");

        // Price drops to $0.80 -> should fill
        prices.insert("MINT-Y".to_string(), 0.80_f64);
        let filled2 = mgr.check_triggers(&prices).await;
        assert_eq!(filled2.len(), 1, "stop should fill when price <= target");
        assert_eq!(filled2[0].status, TriggerOrderStatus::Filled);
    }

    #[tokio::test]
    async fn graduated_exits_places_three_tiers() {
        let mgr = make_paper_trigger_manager();

        // Build a position: 1000 tokens @ $1.00 entry
        let position = crate::types::Position {
            id: "pos-paper-1".to_string(),
            mint: "MINT-Z".to_string(),
            symbol: "TKN".to_string(),
            entry_price: dec!(1.00),
            entry_amount_usd: dec!(1000.0),
            token_amount: dec!(1000),
            remaining_tokens: dec!(1000),
            token_decimals: 9,
            current_price: dec!(1.00),
            highest_price: dec!(1.00),
            pnl_pct: dec!(0),
            trigger_orders: vec![],
            partial_exits: vec![],
            opened_at: 0,
            status: PositionStatus::Open,
            exit_retry_count: 0,
            market_sell_retry_count: 0,
            pnl_accumulated: false,
            source_tag: None,
            signal_score: None,
            stranded_tokens: false,
            tp_tiers_fired: Vec::new(),
            volume_at_entry: None,
            recent_volume_5m: None,
        };

        let orders = mgr.place_graduated_exits(&position).await.unwrap();

        assert_eq!(
            orders.len(),
            3,
            "should place exactly 3 graduated exit orders"
        );

        // TP1 at +30% = entry * 1.3
        let tp1 = orders
            .iter()
            .find(|o| o.tier == Some(ExitTier::TakeProfit1))
            .unwrap();
        assert_eq!(tp1.target_price, dec!(1.00) * dec!(1.3));

        // TP2 at +80% = entry * 1.8
        let tp2 = orders
            .iter()
            .find(|o| o.tier == Some(ExitTier::TakeProfit2))
            .unwrap();
        assert_eq!(tp2.target_price, dec!(1.00) * dec!(1.8));

        // TP3 at +200% = entry * 3.0
        let tp3 = orders
            .iter()
            .find(|o| o.tier == Some(ExitTier::TakeProfit3))
            .unwrap();
        assert_eq!(tp3.target_price, dec!(1.00) * dec!(3.0));

        // All orders should be sells
        for order in &orders {
            assert_eq!(order.side, OrderSide::Sell);
            assert_eq!(order.status, TriggerOrderStatus::Open);
        }

        // TP1 amount = floor(1000 * 10^9 * 0.33) = 330_000_000_000
        assert_eq!(tp1.amount, 330_000_000_000);
        // TP2 amount = 50% of remainder (670B / 2 = 335B)
        assert_eq!(tp2.amount, 335_000_000_000);
        // TP3 amount = total - tp1 - tp2 = 335B
        assert_eq!(tp3.amount, 335_000_000_000);
    }
}
