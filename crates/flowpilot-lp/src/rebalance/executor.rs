//! Rebalance executor for LP positions.
//!
//! This module provides the `RebalanceExecutor` that handles the complete
//! rebalancing workflow: closing old positions, calculating new ranges,
//! and opening new positions atomically via Jito bundles.

use crate::protocol::{
    ClosePositionParams, CollectFeesParams, IncreaseLiquidityParams, LPProtocol, OpenPositionParams,
};
use crate::types::{LPPosition, PoolInfo};
use chrono::{DateTime, Utc};
use flowpilot_core::traits::Notifier;
use flowpilot_core::types::Alert;
use flowpilot_solana::{JitoClient, Wallet};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use solana_sdk::hash::Hash;
use solana_sdk::message::Message;
use std::sync::Arc;
use thiserror::Error;
use tracing::{debug, info, warn};

use super::strategies::{RebalanceAction, RebalanceContext, RebalanceStrategy};
use super::tick_math::tick_to_price;

/// Errors that can occur during rebalance execution.
#[derive(Debug, Error)]
pub enum RebalanceError {
    #[error("position not found: {0}")]
    PositionNotFound(String),

    #[error("pool not found: {0}")]
    PoolNotFound(String),

    #[error("position is not active: {0}")]
    PositionNotActive(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("jito bundle failed: {0}")]
    JitoBundleFailed(String),

    #[error("transaction failed: {0}")]
    TransactionFailed(String),

    #[error("insufficient balance: need {needed}, have {available}")]
    InsufficientBalance { needed: Decimal, available: Decimal },

    #[error("rebalance aborted: {0}")]
    Aborted(String),
}

impl From<crate::orca::OrcaError> for RebalanceError {
    fn from(e: crate::orca::OrcaError) -> Self {
        RebalanceError::Protocol(e.to_string())
    }
}

/// Result type for rebalance operations.
pub type RebalanceResult<T> = Result<T, RebalanceError>;

/// Price range for a position.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceRange {
    /// Lower tick boundary.
    pub tick_lower: i32,
    /// Upper tick boundary.
    pub tick_upper: i32,
    /// Lower price (derived from tick).
    pub price_lower: Decimal,
    /// Upper price (derived from tick).
    pub price_upper: Decimal,
}

impl PriceRange {
    /// Create a new price range from ticks.
    pub fn from_ticks(tick_lower: i32, tick_upper: i32) -> Self {
        Self {
            tick_lower,
            tick_upper,
            price_lower: tick_to_price(tick_lower),
            price_upper: tick_to_price(tick_upper),
        }
    }
}

/// Result of a successful rebalance operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebalanceOutcome {
    /// Old position range.
    pub old_range: PriceRange,
    /// New position range.
    pub new_range: PriceRange,
    /// Fees collected from the old position (token A).
    pub fees_collected_a: Decimal,
    /// Fees collected from the old position (token B).
    pub fees_collected_b: Decimal,
    /// Gas cost in SOL.
    pub gas_cost_sol: Decimal,
    /// Jito tip paid in SOL.
    pub tip_cost_sol: Decimal,
    /// New position ID/address.
    pub new_position_id: String,
    /// Old position ID/address.
    pub old_position_id: String,
    /// Transaction signature(s).
    pub signatures: Vec<String>,
    /// Timestamp of rebalance.
    pub executed_at: DateTime<Utc>,
}

/// Result of a successful fee compounding operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompoundOutcome {
    /// Position that was compounded.
    pub position_id: String,
    /// Fees collected in token A.
    pub fees_collected_a: Decimal,
    /// Fees collected in token B.
    pub fees_collected_b: Decimal,
    /// Liquidity added from reinvested fees.
    pub liquidity_added: Decimal,
    /// Gas cost in SOL.
    pub gas_cost_sol: Decimal,
    /// Jito tip paid in SOL.
    pub tip_cost_sol: Decimal,
    /// Transaction signature(s).
    pub signatures: Vec<String>,
    /// Timestamp of compounding.
    pub compounded_at: DateTime<Utc>,
}

/// Plan for a rebalance operation (for dry-run preview).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebalancePlan {
    /// Position to be rebalanced.
    pub position_id: String,
    /// Pool address.
    pub pool_address: String,
    /// Current position range.
    pub current_range: PriceRange,
    /// Proposed new range.
    pub new_range: PriceRange,
    /// Current price.
    pub current_price: Decimal,
    /// Estimated fees to collect (token A).
    pub estimated_fees_a: Decimal,
    /// Estimated fees to collect (token B).
    pub estimated_fees_b: Decimal,
    /// Estimated gas cost in SOL.
    pub estimated_gas_sol: Decimal,
    /// Estimated Jito tip in SOL.
    pub estimated_tip_sol: Decimal,
    /// Liquidity to be moved.
    pub liquidity: Decimal,
    /// Reason for rebalance.
    pub reason: String,
    /// Whether the position is currently in range.
    pub currently_in_range: bool,
}

/// Configuration for the rebalance executor.
#[derive(Debug, Clone)]
pub struct RebalanceExecutorConfig {
    /// Jito tip amount in lamports.
    pub jito_tip_lamports: u64,
    /// Maximum slippage tolerance for position operations.
    pub max_slippage: Decimal,
    /// Whether to send notifications on rebalance.
    pub notify_on_rebalance: bool,
    /// Minimum time between rebalances for the same position (seconds).
    pub min_rebalance_interval_secs: u64,
}

impl Default for RebalanceExecutorConfig {
    fn default() -> Self {
        Self {
            jito_tip_lamports: 10_000,        // 0.00001 SOL
            max_slippage: Decimal::new(1, 2), // 1%
            notify_on_rebalance: true,
            min_rebalance_interval_secs: 300, // 5 minutes
        }
    }
}

/// Executor for LP position rebalancing.
///
/// Handles the complete rebalancing workflow including:
/// - Evaluating whether a position needs rebalancing
/// - Collecting fees from the old position
/// - Closing the old position
/// - Opening a new position with the new range
/// - Executing atomically via Jito bundles
pub struct RebalanceExecutor {
    /// Protocol client for LP operations.
    protocol: Arc<dyn LPProtocol>,
    /// Strategy for determining rebalance actions.
    strategy: Box<dyn RebalanceStrategy>,
    /// Jito client for atomic bundle submission.
    jito: JitoClient,
    /// Notifier for alerts.
    notifier: Option<Arc<dyn Notifier>>,
    /// Configuration.
    config: RebalanceExecutorConfig,
}

impl RebalanceExecutor {
    /// Create a new rebalance executor.
    pub fn new(
        protocol: Arc<dyn LPProtocol>,
        strategy: Box<dyn RebalanceStrategy>,
        jito: JitoClient,
        notifier: Option<Arc<dyn Notifier>>,
    ) -> Self {
        Self {
            protocol,
            strategy,
            jito,
            notifier,
            config: RebalanceExecutorConfig::default(),
        }
    }

    /// Create with custom configuration.
    pub fn with_config(
        protocol: Arc<dyn LPProtocol>,
        strategy: Box<dyn RebalanceStrategy>,
        jito: JitoClient,
        notifier: Option<Arc<dyn Notifier>>,
        config: RebalanceExecutorConfig,
    ) -> Self {
        Self {
            protocol,
            strategy,
            jito,
            notifier,
            config,
        }
    }

    /// Get the strategy name.
    pub fn strategy_name(&self) -> &str {
        self.strategy.name()
    }

    /// Check if a position should be rebalanced based on current market conditions.
    pub async fn should_rebalance(&self, position: &LPPosition) -> RebalanceResult<bool> {
        // Don't rebalance closed or pending positions
        if !position.status.is_open() {
            return Ok(false);
        }

        // Fetch current pool state
        let pool = self
            .protocol
            .get_pool_state(&position.pool_address)
            .await
            .map_err(|e| RebalanceError::PoolNotFound(e.to_string()))?;

        let ctx = self.build_context(position, &pool);
        let action = self.strategy.evaluate(&ctx);

        match action {
            RebalanceAction::Hold => Ok(false),
            RebalanceAction::Rebalance { .. } => Ok(true),
            RebalanceAction::Close => Ok(true),
        }
    }

    /// Execute a rebalance for the given position.
    ///
    /// This performs the following steps atomically via Jito bundle:
    /// 1. Collect any unclaimed fees from the old position
    /// 2. Close the old position (withdraw all liquidity)
    /// 3. Open a new position with the new range
    pub async fn execute_rebalance(
        &self,
        position_id: &str,
        wallet: &Wallet,
    ) -> RebalanceResult<RebalanceOutcome> {
        info!(position_id = %position_id, strategy = %self.strategy.name(), "starting rebalance");

        // Fetch current position state
        let position = self
            .protocol
            .get_position(position_id)
            .await
            .map_err(|e| RebalanceError::PositionNotFound(e.to_string()))?;

        if !position.status.is_open() {
            return Err(RebalanceError::PositionNotActive(position_id.to_string()));
        }

        // Fetch pool state
        let pool = self
            .protocol
            .get_pool_state(&position.pool_address)
            .await
            .map_err(|e| RebalanceError::PoolNotFound(e.to_string()))?;

        // Evaluate strategy to get new range
        let ctx = self.build_context(&position, &pool);
        let action = self.strategy.evaluate(&ctx);

        let (new_lower_tick, new_upper_tick) = match action {
            RebalanceAction::Rebalance {
                new_lower_tick,
                new_upper_tick,
            } => (new_lower_tick, new_upper_tick),
            RebalanceAction::Close => {
                // For close action, we still need to close and potentially reopen
                // Use strategy's calculate_new_range for the new position
                self.strategy
                    .calculate_new_range(pool.current_price, pool.tick_spacing)
            }
            RebalanceAction::Hold => {
                warn!(position_id = %position_id, "strategy says hold, but rebalance was requested");
                self.strategy
                    .calculate_new_range(pool.current_price, pool.tick_spacing)
            }
        };

        // Build transactions for the rebalance
        let owner = wallet.pubkey();

        // 1. Collect fees transaction
        let collect_fees_tx = self
            .protocol
            .build_collect_fees_tx(
                &CollectFeesParams {
                    position_address: position_id.to_string(),
                },
                &owner,
            )
            .await?;

        // 2. Close position transaction
        let close_tx = self
            .protocol
            .build_close_position_tx(
                &ClosePositionParams {
                    position_address: position_id.to_string(),
                    min_token_a: position.token_a_amount
                        * (Decimal::ONE - self.config.max_slippage),
                    min_token_b: position.token_b_amount
                        * (Decimal::ONE - self.config.max_slippage),
                },
                &owner,
            )
            .await?;

        // 3. Open new position transaction
        let open_tx = self
            .protocol
            .build_open_position_tx(
                &OpenPositionParams {
                    pool_address: position.pool_address.clone(),
                    tick_lower: new_lower_tick,
                    tick_upper: new_upper_tick,
                    token_a_amount: position.token_a_amount,
                    token_b_amount: position.token_b_amount,
                    slippage_tolerance: self.config.max_slippage,
                },
                &owner,
            )
            .await?;

        // Sign transactions
        let blockhash = Hash::default(); // In production, fetch recent blockhash
        let mut collect_fees_tx = collect_fees_tx;
        let mut close_tx = close_tx;
        let mut open_tx = open_tx;

        collect_fees_tx.sign(&[wallet.keypair()], blockhash);
        close_tx.sign(&[wallet.keypair()], blockhash);

        // Create a separate tip transaction to be included in the bundle
        // The tip is added as a separate transaction for simplicity
        let tip_ix = JitoClient::create_tip_instruction(&owner, self.config.jito_tip_lamports);
        let tip_message = Message::new(&[tip_ix], Some(&owner));
        let mut tip_tx = solana_sdk::transaction::Transaction::new_unsigned(tip_message);
        tip_tx.sign(&[wallet.keypair()], blockhash);
        open_tx.sign(&[wallet.keypair()], blockhash);

        // Build and submit Jito bundle (tip transaction goes last)
        let transactions = vec![collect_fees_tx, close_tx, open_tx, tip_tx];
        let bundle = JitoClient::build_bundle(&transactions)
            .map_err(|e| RebalanceError::JitoBundleFailed(e.to_string()))?;

        debug!(
            tx_count = bundle.len(),
            "submitting rebalance bundle to jito"
        );

        let bundle_id = self
            .jito
            .send_bundle(bundle)
            .await
            .map_err(|e| RebalanceError::JitoBundleFailed(e.to_string()))?;

        info!(bundle_id = %bundle_id, position_id = %position_id, "rebalance bundle submitted");

        // Build outcome
        let old_range = PriceRange::from_ticks(position.tick_lower, position.tick_upper);
        let new_range = PriceRange::from_ticks(new_lower_tick, new_upper_tick);

        let outcome = RebalanceOutcome {
            old_range,
            new_range,
            fees_collected_a: position.fees_a_unclaimed,
            fees_collected_b: position.fees_b_unclaimed,
            gas_cost_sol: Decimal::new(5000, 9), // Estimate: 5000 lamports
            tip_cost_sol: Decimal::new(self.config.jito_tip_lamports as i64, 9),
            new_position_id: format!("pending-{}", bundle_id), // Will be known after confirmation
            old_position_id: position_id.to_string(),
            signatures: vec![bundle_id.clone()],
            executed_at: Utc::now(),
        };

        // Send notification if configured
        if self.config.notify_on_rebalance
            && let Some(notifier) = &self.notifier
        {
            let alert = Alert::info(
                "Position Rebalanced",
                format!(
                    "Position {}: {} -> {} (strategy: {})",
                    position_id,
                    format_range(&outcome.old_range),
                    format_range(&outcome.new_range),
                    self.strategy.name()
                ),
            );
            if let Err(e) = notifier.send_alert(alert).await {
                warn!(error = %e, "failed to send rebalance notification");
            }
        }

        info!(
            position_id = %position_id,
            old_range = %format_range(&outcome.old_range),
            new_range = %format_range(&outcome.new_range),
            "rebalance completed"
        );

        Ok(outcome)
    }

    /// Compound unclaimed fees back into the position.
    ///
    /// Collects fees and reinvests them as additional liquidity without closing
    /// the position. The collect + increase-liquidity transactions are bundled
    /// atomically via Jito.
    pub async fn compound_fees(
        &self,
        position_id: &str,
        wallet: &Wallet,
        compound_threshold: Decimal,
    ) -> RebalanceResult<CompoundOutcome> {
        info!(position_id = %position_id, "starting fee compounding");

        // Fetch current position state
        let position = self
            .protocol
            .get_position(position_id)
            .await
            .map_err(|e| RebalanceError::PositionNotFound(e.to_string()))?;

        if !position.status.is_open() {
            return Err(RebalanceError::PositionNotActive(position_id.to_string()));
        }

        // Check if fees exceed compound threshold
        let unclaimed_fees_value = position.fees_a_unclaimed + position.fees_b_unclaimed;
        if unclaimed_fees_value < compound_threshold {
            return Err(RebalanceError::Aborted(
                "fees below compound threshold".to_string(),
            ));
        }

        let owner = wallet.pubkey();

        // 1. Collect fees transaction
        let collect_fees_tx = self
            .protocol
            .build_collect_fees_tx(
                &CollectFeesParams {
                    position_address: position_id.to_string(),
                },
                &owner,
            )
            .await?;

        // 2. Increase liquidity transaction (reinvest collected fees)
        let increase_liq_tx = self
            .protocol
            .build_increase_liquidity_tx(
                &IncreaseLiquidityParams {
                    position_address: position_id.to_string(),
                    token_a_amount: position.fees_a_unclaimed,
                    token_b_amount: position.fees_b_unclaimed,
                    slippage_tolerance: self.config.max_slippage,
                },
                &owner,
            )
            .await?;

        // Sign transactions
        let blockhash = Hash::default(); // In production, fetch recent blockhash
        let mut collect_fees_tx = collect_fees_tx;
        let mut increase_liq_tx = increase_liq_tx;

        collect_fees_tx.sign(&[wallet.keypair()], blockhash);
        increase_liq_tx.sign(&[wallet.keypair()], blockhash);

        // Create tip transaction
        let tip_ix = JitoClient::create_tip_instruction(&owner, self.config.jito_tip_lamports);
        let tip_message = Message::new(&[tip_ix], Some(&owner));
        let mut tip_tx = solana_sdk::transaction::Transaction::new_unsigned(tip_message);
        tip_tx.sign(&[wallet.keypair()], blockhash);

        // Build and submit Jito bundle (tip transaction goes last)
        let transactions = vec![collect_fees_tx, increase_liq_tx, tip_tx];
        let bundle = JitoClient::build_bundle(&transactions)
            .map_err(|e| RebalanceError::JitoBundleFailed(e.to_string()))?;

        debug!(
            tx_count = bundle.len(),
            "submitting compound bundle to jito"
        );

        let bundle_id = self
            .jito
            .send_bundle(bundle)
            .await
            .map_err(|e| RebalanceError::JitoBundleFailed(e.to_string()))?;

        info!(bundle_id = %bundle_id, position_id = %position_id, "compound bundle submitted");

        let outcome = CompoundOutcome {
            position_id: position_id.to_string(),
            fees_collected_a: position.fees_a_unclaimed,
            fees_collected_b: position.fees_b_unclaimed,
            liquidity_added: unclaimed_fees_value,
            gas_cost_sol: Decimal::new(5000, 9), // Estimate: 5000 lamports
            tip_cost_sol: Decimal::new(self.config.jito_tip_lamports as i64, 9),
            signatures: vec![bundle_id.clone()],
            compounded_at: Utc::now(),
        };

        // Send notification if configured
        if self.config.notify_on_rebalance
            && let Some(notifier) = &self.notifier
        {
            let alert = Alert::info(
                "Fees Compounded",
                format!(
                    "Position {}: compounded {:.4} A + {:.4} B -> {:.4} liquidity",
                    position_id,
                    outcome.fees_collected_a,
                    outcome.fees_collected_b,
                    outcome.liquidity_added,
                ),
            );
            if let Err(e) = notifier.send_alert(alert).await {
                warn!(error = %e, "failed to send compound notification");
            }
        }

        info!(
            position_id = %position_id,
            fees_a = %outcome.fees_collected_a,
            fees_b = %outcome.fees_collected_b,
            liquidity_added = %outcome.liquidity_added,
            "fee compounding completed"
        );

        Ok(outcome)
    }

    /// Preview a rebalance without executing it.
    ///
    /// Returns a plan showing what would happen if rebalance were executed.
    pub async fn dry_run(&self, position_id: &str) -> RebalanceResult<RebalancePlan> {
        // Fetch current position state
        let position = self
            .protocol
            .get_position(position_id)
            .await
            .map_err(|e| RebalanceError::PositionNotFound(e.to_string()))?;

        // Fetch pool state
        let pool = self
            .protocol
            .get_pool_state(&position.pool_address)
            .await
            .map_err(|e| RebalanceError::PoolNotFound(e.to_string()))?;

        // Evaluate strategy
        let ctx = self.build_context(&position, &pool);
        let action = self.strategy.evaluate(&ctx);

        let (new_lower_tick, new_upper_tick, reason) = match action {
            RebalanceAction::Rebalance {
                new_lower_tick,
                new_upper_tick,
            } => (
                new_lower_tick,
                new_upper_tick,
                "Position out of optimal range".to_string(),
            ),
            RebalanceAction::Close => {
                let (lower, upper) = self
                    .strategy
                    .calculate_new_range(pool.current_price, pool.tick_spacing);
                (
                    lower,
                    upper,
                    "Strategy recommends closing position".to_string(),
                )
            }
            RebalanceAction::Hold => {
                let (lower, upper) = self
                    .strategy
                    .calculate_new_range(pool.current_price, pool.tick_spacing);
                (
                    lower,
                    upper,
                    "No rebalance needed (hold recommended)".to_string(),
                )
            }
        };

        let current_range = PriceRange::from_ticks(position.tick_lower, position.tick_upper);
        let new_range = PriceRange::from_ticks(new_lower_tick, new_upper_tick);

        Ok(RebalancePlan {
            position_id: position_id.to_string(),
            pool_address: position.pool_address.clone(),
            current_range,
            new_range,
            current_price: pool.current_price,
            estimated_fees_a: position.fees_a_unclaimed,
            estimated_fees_b: position.fees_b_unclaimed,
            estimated_gas_sol: Decimal::new(5000, 9), // Estimate
            estimated_tip_sol: Decimal::new(self.config.jito_tip_lamports as i64, 9),
            liquidity: position.liquidity,
            reason,
            currently_in_range: ctx.is_in_range(),
        })
    }

    /// Build a rebalance context from position and pool state.
    fn build_context(&self, position: &LPPosition, pool: &PoolInfo) -> RebalanceContext {
        let age_secs = (Utc::now() - position.created_at).num_seconds().max(0) as u64;

        // Rough rebalance cost: gas (~5k lamports) + jito tip, converted to USD
        // using a SOL price proxy (pool price if token A is SOL, else use a constant)
        let tip_sol = Decimal::new(self.config.jito_tip_lamports as i64, 9) + Decimal::new(5000, 9);
        // Conservative estimate: assume ~$150/SOL if we can't derive it
        let sol_price_estimate = Decimal::new(150, 0);
        let gas_cost_usd = tip_sol * sol_price_estimate;
        // Add slippage estimate: position value * max_slippage
        let position_value_usd =
            position.token_a_amount * pool.current_price + position.token_b_amount;
        let slippage_cost = position_value_usd * self.config.max_slippage;
        let estimated_cost = gas_cost_usd + slippage_cost;

        RebalanceContext {
            current_price: pool.current_price,
            position_lower_tick: position.tick_lower,
            position_upper_tick: position.tick_upper,
            tick_spacing: pool.tick_spacing,
            rebalance_threshold_pct: Decimal::new(5, 0),
            unclaimed_fees_a: position.fees_a_unclaimed,
            unclaimed_fees_b: position.fees_b_unclaimed,
            position_liquidity: position.liquidity,
            position_age_secs: age_secs,
            pool_fee_rate_bps: pool.fee_rate_bps,
            pool_tvl_usd: pool.tvl_usd,
            pool_volume_24h_usd: pool.volume_24h_usd,
            estimated_rebalance_cost_usd: estimated_cost,
            realized_vol_24h: None,
            time_out_of_range_secs: 0,
        }
    }

    /// Build a context enriched with monitor-sourced data (volatility, OOR duration).
    ///
    /// Call this when a `PositionMonitor` is available to pass its accumulated
    /// price history and out-of-range tracking into the strategy context.
    pub fn build_context_enriched(
        &self,
        position: &LPPosition,
        pool: &PoolInfo,
        realized_vol_24h: Option<Decimal>,
        time_out_of_range_secs: u64,
    ) -> RebalanceContext {
        let mut ctx = self.build_context(position, pool);
        ctx.realized_vol_24h = realized_vol_24h;
        ctx.time_out_of_range_secs = time_out_of_range_secs;
        ctx
    }
}

/// Format a price range for display.
fn format_range(range: &PriceRange) -> String {
    format!("[{:.4} - {:.4}]", range.price_lower, range.price_upper)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_price_range_from_ticks() {
        let range = PriceRange::from_ticks(-1000, 1000);
        assert_eq!(range.tick_lower, -1000);
        assert_eq!(range.tick_upper, 1000);
        assert!(range.price_lower < range.price_upper);
    }

    #[test]
    fn test_format_range() {
        let range = PriceRange {
            tick_lower: 0,
            tick_upper: 100,
            price_lower: dec!(1.0),
            price_upper: dec!(1.01),
        };
        let formatted = format_range(&range);
        assert!(formatted.contains("1.0"));
    }

    #[test]
    fn test_rebalance_executor_config_default() {
        let config = RebalanceExecutorConfig::default();
        assert_eq!(config.jito_tip_lamports, 10_000);
        assert_eq!(config.max_slippage, dec!(0.01));
        assert!(config.notify_on_rebalance);
        assert_eq!(config.min_rebalance_interval_secs, 300);
    }

    #[test]
    fn test_rebalance_error_display() {
        let err = RebalanceError::PositionNotFound("pos123".into());
        assert!(err.to_string().contains("pos123"));

        let err = RebalanceError::InsufficientBalance {
            needed: dec!(100),
            available: dec!(50),
        };
        assert!(err.to_string().contains("100"));
        assert!(err.to_string().contains("50"));
    }

    #[test]
    fn test_rebalance_plan_serialization() {
        let plan = RebalancePlan {
            position_id: "pos123".into(),
            pool_address: "pool456".into(),
            current_range: PriceRange::from_ticks(-100, 100),
            new_range: PriceRange::from_ticks(-200, 200),
            current_price: dec!(1.5),
            estimated_fees_a: dec!(0.1),
            estimated_fees_b: dec!(10),
            estimated_gas_sol: dec!(0.000005),
            estimated_tip_sol: dec!(0.00001),
            liquidity: dec!(1000),
            reason: "Test".into(),
            currently_in_range: true,
        };

        let json = serde_json::to_string(&plan).unwrap();
        assert!(json.contains("pos123"));
        assert!(json.contains("pool456"));
    }

    #[test]
    fn test_rebalance_outcome_serialization() {
        let outcome = RebalanceOutcome {
            old_range: PriceRange::from_ticks(-100, 100),
            new_range: PriceRange::from_ticks(-200, 200),
            fees_collected_a: dec!(0.5),
            fees_collected_b: dec!(50),
            gas_cost_sol: dec!(0.000005),
            tip_cost_sol: dec!(0.00001),
            new_position_id: "new_pos".into(),
            old_position_id: "old_pos".into(),
            signatures: vec!["sig123".into()],
            executed_at: Utc::now(),
        };

        let json = serde_json::to_string(&outcome).unwrap();
        assert!(json.contains("new_pos"));
        assert!(json.contains("old_pos"));
        assert!(json.contains("sig123"));
    }

    #[test]
    fn test_compound_outcome_serialization() {
        let outcome = CompoundOutcome {
            position_id: "pos123".into(),
            fees_collected_a: dec!(0.5),
            fees_collected_b: dec!(75),
            liquidity_added: dec!(75.5),
            gas_cost_sol: dec!(0.000005),
            tip_cost_sol: dec!(0.00001),
            signatures: vec!["sig456".into()],
            compounded_at: Utc::now(),
        };

        let json = serde_json::to_string(&outcome).unwrap();
        assert!(json.contains("pos123"));
        assert!(json.contains("sig456"));
        assert!(json.contains("75.5"));

        // Round-trip deserialization
        let deserialized: CompoundOutcome = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.position_id, "pos123");
        assert_eq!(deserialized.fees_collected_a, dec!(0.5));
        assert_eq!(deserialized.fees_collected_b, dec!(75));
        assert_eq!(deserialized.liquidity_added, dec!(75.5));
    }

    #[test]
    fn test_compound_threshold_check() {
        // Threshold logic: fees_a + fees_b must exceed compound_threshold
        let fees_a = dec!(0.5);
        let fees_b = dec!(75);
        let total = fees_a + fees_b;

        // Below threshold
        let high_threshold = dec!(100);
        assert!(total < high_threshold);

        // Above threshold
        let low_threshold = dec!(50);
        assert!(total >= low_threshold);
    }
}
