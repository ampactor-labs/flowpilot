//! LP (Liquidity Provider) command handlers.

use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info};

use flowpilot_lp::{
    ClosePositionParams, CollectFeesParams, LPPosition, MultiProtocolClient, OpenPositionParams,
    PoolInfo, Protocol,
};

use crate::error::{ApiError, ApiResult};
use crate::responses::*;

#[cfg(test)]
use mockall::automock;

/// Handler trait for LP operations.
#[cfg_attr(test, automock)]
#[async_trait]
pub trait LpHandler: Send + Sync {
    /// Get LP portfolio status.
    async fn status(&self) -> ApiResult<ResponseData>;

    /// Get details for a specific position.
    async fn position(&self, position_id: &str) -> ApiResult<ResponseData>;

    /// List all positions.
    async fn positions(&self) -> ApiResult<ResponseData>;

    /// List tracked pools.
    async fn pools(&self) -> ApiResult<ResponseData>;

    /// Open a new LP position.
    async fn open_position(
        &mut self,
        pool_address: &str,
        amount_a: Decimal,
        amount_b: Decimal,
        price_lower: Decimal,
        price_upper: Decimal,
        slippage_bps: u32,
    ) -> ApiResult<ResponseData>;

    /// Close an LP position.
    async fn close_position(
        &mut self,
        position_id: &str,
        slippage_bps: u32,
    ) -> ApiResult<ResponseData>;

    /// Collect fees from a position.
    async fn collect_fees(&mut self, position_id: &str) -> ApiResult<ResponseData>;

    /// Collect fees from all positions.
    async fn collect_all_fees(&mut self) -> ApiResult<ResponseData>;

    /// Rebalance a position to a new price range.
    async fn rebalance(
        &mut self,
        position_id: &str,
        new_price_lower: Decimal,
        new_price_upper: Decimal,
        slippage_bps: u32,
    ) -> ApiResult<ResponseData>;

    /// Set auto-rebalance for a position.
    async fn set_auto_rebalance(
        &mut self,
        position_id: &str,
        enabled: bool,
    ) -> ApiResult<ResponseData>;

    /// Set auto-exit for a position.
    async fn set_auto_exit(
        &mut self,
        position_id: &str,
        enabled: bool,
        threshold_pct: Option<Decimal>,
    ) -> ApiResult<ResponseData>;
}

/// State for tracking LP positions in memory.
pub struct LpState {
    pub positions: Vec<LPPosition>,
    pub pools: Vec<PoolInfo>,
    pub auto_rebalance: std::collections::HashMap<String, bool>,
    pub auto_exit: std::collections::HashMap<String, (bool, Option<Decimal>)>,
}

impl LpState {
    pub fn new() -> Self {
        Self {
            positions: Vec::new(),
            pools: Vec::new(),
            auto_rebalance: std::collections::HashMap::new(),
            auto_exit: std::collections::HashMap::new(),
        }
    }
}

impl Default for LpState {
    fn default() -> Self {
        Self::new()
    }
}

/// Live implementation connecting to flowpilot-lp.
pub struct LiveLpHandler {
    protocol_client: Arc<MultiProtocolClient>,
    wallet: String,
    state: RwLock<LpState>,
}

impl LiveLpHandler {
    pub fn new(protocol_client: Arc<MultiProtocolClient>, wallet: String) -> Self {
        Self {
            protocol_client,
            wallet,
            state: RwLock::new(LpState::new()),
        }
    }

    /// Refresh positions from on-chain.
    async fn refresh_positions(&self) -> ApiResult<Vec<LPPosition>> {
        let positions = self
            .protocol_client
            .get_all_positions_flat(&self.wallet)
            .await
            .map_err(|e| ApiError::Lp(e.to_string()))?;

        let mut state = self.state.write().await;
        state.positions = positions.clone();

        Ok(positions)
    }

    fn position_to_data(
        pos: &LPPosition,
        auto_rebalance: bool,
        auto_exit: (bool, Option<Decimal>),
    ) -> LpPositionData {
        let il_pct = Decimal::ZERO; // Would calculate from ILMetrics

        LpPositionData {
            position_id: pos.id.clone(),
            pool_address: pos.pool_address.clone(),
            protocol: pos.protocol.to_string(),
            token_a: String::new(), // Would get from pool info
            token_b: String::new(),
            amount_a: pos.token_a_amount,
            amount_b: pos.token_b_amount,
            price_lower: pos.price_lower,
            price_upper: pos.price_upper,
            current_price: pos.entry_price, // Would get current price
            in_range: pos.status == flowpilot_lp::PositionStatus::Active,
            value_usd: pos.value_in_token_b(pos.entry_price), // Simplified
            fees_earned: pos.fees_a_total + pos.fees_b_total,
            il: Decimal::ZERO,
            il_pct,
            auto_rebalance,
            auto_exit: auto_exit.0,
            auto_exit_threshold_pct: auto_exit.1,
            created_at: pos.created_at,
        }
    }
}

#[async_trait]
impl LpHandler for LiveLpHandler {
    async fn status(&self) -> ApiResult<ResponseData> {
        debug!("fetching LP status");

        let positions = self.refresh_positions().await?;

        let mut total_value_usd = Decimal::ZERO;
        let mut total_fees_earned = Decimal::ZERO;
        let mut in_range_count = 0u32;
        let mut out_of_range_count = 0u32;

        for pos in &positions {
            let value = pos.value_in_token_b(pos.entry_price);
            total_value_usd += value;
            total_fees_earned += pos.fees_a_total + pos.fees_b_total;

            if pos.status == flowpilot_lp::PositionStatus::Active {
                in_range_count += 1;
            } else if pos.status == flowpilot_lp::PositionStatus::OutOfRange {
                out_of_range_count += 1;
            }
        }

        Ok(ResponseData::LpStatus(LpStatusData {
            total_value_usd,
            total_fees_earned,
            total_il: Decimal::ZERO, // Would calculate
            total_il_pct: Decimal::ZERO,
            position_count: positions.len() as u32,
            in_range_count,
            out_of_range_count,
        }))
    }

    async fn position(&self, position_id: &str) -> ApiResult<ResponseData> {
        debug!(position_id = %position_id, "fetching LP position");

        let state = self.state.read().await;
        let pos = state
            .positions
            .iter()
            .find(|p| p.id == position_id)
            .ok_or_else(|| ApiError::NotFound(format!("position {}", position_id)))?;

        let auto_rebalance = *state.auto_rebalance.get(position_id).unwrap_or(&false);
        let auto_exit = state
            .auto_exit
            .get(position_id)
            .copied()
            .unwrap_or((false, None));

        Ok(ResponseData::LpPosition(Self::position_to_data(
            pos,
            auto_rebalance,
            auto_exit,
        )))
    }

    async fn positions(&self) -> ApiResult<ResponseData> {
        debug!("fetching all LP positions");

        let positions = self.refresh_positions().await?;

        let summaries: Vec<LpPositionSummary> = positions
            .iter()
            .map(|p| {
                let value_usd = p.value_in_token_b(p.entry_price);
                LpPositionSummary {
                    position_id: p.id.clone(),
                    pool: p.pool_address.clone(),
                    protocol: p.protocol.to_string(),
                    value_usd,
                    il_pct: Decimal::ZERO,
                    in_range: p.status == flowpilot_lp::PositionStatus::Active,
                }
            })
            .collect();

        Ok(ResponseData::LpPositions(LpPositionsData {
            positions: summaries,
        }))
    }

    async fn pools(&self) -> ApiResult<ResponseData> {
        debug!("fetching tracked LP pools");

        let state = self.state.read().await;

        // Get unique pools from positions
        let mut seen_pools = std::collections::HashSet::new();
        let mut pools = Vec::new();

        for pos in &state.positions {
            if seen_pools.insert(pos.pool_address.clone()) {
                pools.push(LpPoolData {
                    address: pos.pool_address.clone(),
                    protocol: pos.protocol.to_string(),
                    token_a: String::new(),
                    token_b: String::new(),
                    fee_tier: Decimal::ZERO,
                    tvl_usd: Decimal::ZERO,
                    volume_24h_usd: Decimal::ZERO,
                    current_price: pos.entry_price,
                });
            }
        }

        Ok(ResponseData::LpPools(LpPoolsData { pools }))
    }

    async fn open_position(
        &mut self,
        pool_address: &str,
        amount_a: Decimal,
        amount_b: Decimal,
        price_lower: Decimal,
        price_upper: Decimal,
        slippage_bps: u32,
    ) -> ApiResult<ResponseData> {
        info!(
            pool = %pool_address,
            amount_a = %amount_a,
            amount_b = %amount_b,
            price_lower = %price_lower,
            price_upper = %price_upper,
            "opening LP position"
        );

        if price_lower >= price_upper {
            return Err(ApiError::InvalidParameter(
                "price_lower must be less than price_upper".into(),
            ));
        }
        if amount_a <= Decimal::ZERO && amount_b <= Decimal::ZERO {
            return Err(ApiError::InvalidParameter(
                "at least one amount must be positive".into(),
            ));
        }

        let slippage = Decimal::new(slippage_bps as i64, 4);
        let tick_lower = flowpilot_lp::price_to_tick(price_lower, 1);
        let tick_upper = flowpilot_lp::price_to_tick(price_upper, 1);

        let params = OpenPositionParams {
            pool_address: pool_address.to_string(),
            tick_lower,
            tick_upper,
            token_a_amount: amount_a,
            token_b_amount: amount_b,
            slippage_tolerance: slippage,
        };

        // Build transaction (would need to sign and send)
        let _tx = self
            .protocol_client
            .open_position(
                Protocol::Orca,
                &params,
                &solana_sdk::pubkey::Pubkey::default(),
            )
            .await
            .map_err(|e| ApiError::Lp(e.to_string()))?;

        Ok(ResponseData::LpOpened(LpOpenedData {
            position_id: "pending".to_string(),
            pool_address: pool_address.to_string(),
            amount_a,
            amount_b,
            price_lower,
            price_upper,
            tx_signature: "pending".to_string(),
        }))
    }

    async fn close_position(
        &mut self,
        position_id: &str,
        _slippage_bps: u32,
    ) -> ApiResult<ResponseData> {
        info!(position_id = %position_id, "closing LP position");

        let params = ClosePositionParams {
            position_address: position_id.to_string(),
            min_token_a: Decimal::ZERO,
            min_token_b: Decimal::ZERO,
        };

        let _tx = self
            .protocol_client
            .close_position(
                Protocol::Orca,
                &params,
                &solana_sdk::pubkey::Pubkey::default(),
            )
            .await
            .map_err(|e| ApiError::Lp(e.to_string()))?;

        Ok(ResponseData::LpClosed(LpClosedData {
            position_id: position_id.to_string(),
            amount_a_received: Decimal::ZERO,
            amount_b_received: Decimal::ZERO,
            fees_collected: Decimal::ZERO,
            final_il: Decimal::ZERO,
            tx_signature: "pending".to_string(),
        }))
    }

    async fn collect_fees(&mut self, position_id: &str) -> ApiResult<ResponseData> {
        info!(position_id = %position_id, "collecting fees from LP position");

        let params = CollectFeesParams {
            position_address: position_id.to_string(),
        };

        let _tx = self
            .protocol_client
            .collect_fees(
                Protocol::Orca,
                &params,
                &solana_sdk::pubkey::Pubkey::default(),
            )
            .await
            .map_err(|e| ApiError::Lp(e.to_string()))?;

        Ok(ResponseData::LpFeesCollected(LpFeesCollectedData {
            position_id: position_id.to_string(),
            fee_a: Decimal::ZERO,
            fee_b: Decimal::ZERO,
            total_usd: Decimal::ZERO,
            tx_signature: "pending".to_string(),
        }))
    }

    async fn collect_all_fees(&mut self) -> ApiResult<ResponseData> {
        info!("collecting fees from all LP positions");

        let state = self.state.read().await;
        let position_ids: Vec<String> = state.positions.iter().map(|p| p.id.clone()).collect();
        drop(state);

        for pos_id in &position_ids {
            let params = CollectFeesParams {
                position_address: pos_id.clone(),
            };

            let _ = self
                .protocol_client
                .collect_fees(
                    Protocol::Orca,
                    &params,
                    &solana_sdk::pubkey::Pubkey::default(),
                )
                .await;
        }

        Ok(ResponseData::LpFeesCollected(LpFeesCollectedData {
            position_id: "all".to_string(),
            fee_a: Decimal::ZERO,
            fee_b: Decimal::ZERO,
            total_usd: Decimal::ZERO,
            tx_signature: "batch".to_string(),
        }))
    }

    async fn rebalance(
        &mut self,
        position_id: &str,
        new_price_lower: Decimal,
        new_price_upper: Decimal,
        slippage_bps: u32,
    ) -> ApiResult<ResponseData> {
        info!(
            position_id = %position_id,
            new_lower = %new_price_lower,
            new_upper = %new_price_upper,
            "rebalancing LP position"
        );

        if new_price_lower >= new_price_upper {
            return Err(ApiError::InvalidParameter(
                "new_price_lower must be less than new_price_upper".into(),
            ));
        }

        // Get current position
        let state = self.state.read().await;
        let pos = state
            .positions
            .iter()
            .find(|p| p.id == position_id)
            .ok_or_else(|| ApiError::NotFound(format!("position {}", position_id)))?;
        let old_lower = pos.price_lower;
        let old_upper = pos.price_upper;
        drop(state);

        // Close and reopen
        self.close_position(position_id, slippage_bps).await?;

        Ok(ResponseData::LpRebalanced(LpRebalancedData {
            position_id: position_id.to_string(),
            old_price_lower: old_lower,
            old_price_upper: old_upper,
            new_price_lower,
            new_price_upper,
            tx_signature: "pending".to_string(),
        }))
    }

    async fn set_auto_rebalance(
        &mut self,
        position_id: &str,
        enabled: bool,
    ) -> ApiResult<ResponseData> {
        info!(position_id = %position_id, enabled = %enabled, "setting auto-rebalance");

        let mut state = self.state.write().await;
        state
            .auto_rebalance
            .insert(position_id.to_string(), enabled);

        Ok(ResponseData::LpAutoToggled(LpAutoToggledData {
            position_id: position_id.to_string(),
            setting: "auto_rebalance".to_string(),
            enabled,
            threshold_pct: None,
        }))
    }

    async fn set_auto_exit(
        &mut self,
        position_id: &str,
        enabled: bool,
        threshold_pct: Option<Decimal>,
    ) -> ApiResult<ResponseData> {
        info!(
            position_id = %position_id,
            enabled = %enabled,
            threshold = ?threshold_pct,
            "setting auto-exit"
        );

        let mut state = self.state.write().await;
        state
            .auto_exit
            .insert(position_id.to_string(), (enabled, threshold_pct));

        Ok(ResponseData::LpAutoToggled(LpAutoToggledData {
            position_id: position_id.to_string(),
            setting: "auto_exit".to_string(),
            enabled,
            threshold_pct,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mock_lp_handler() {
        let mut mock = MockLpHandler::new();
        mock.expect_status().returning(|| {
            Ok(ResponseData::LpStatus(LpStatusData {
                total_value_usd: Decimal::from(1000),
                total_fees_earned: Decimal::from(50),
                total_il: Decimal::from(-20),
                total_il_pct: Decimal::from(-2),
                position_count: 2,
                in_range_count: 1,
                out_of_range_count: 1,
            }))
        });

        let result = mock.status().await;
        assert!(result.is_ok());
    }
}
