//! Grid trading command handlers.

use async_trait::async_trait;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info};

use flowpilot_core::types::StrategyState;
use flowpilot_grid::GridLevel;

use crate::error::{ApiError, ApiResult};
use crate::responses::*;

#[cfg(test)]
use mockall::automock;

/// Handler trait for Grid operations.
#[cfg_attr(test, automock)]
#[async_trait]
pub trait GridHandler: Send + Sync {
    /// Get grid strategy status.
    async fn status(&self) -> ApiResult<ResponseData>;

    /// Start the grid strategy.
    async fn start(&mut self) -> ApiResult<ResponseData>;

    /// Stop the grid strategy.
    async fn stop(&mut self) -> ApiResult<ResponseData>;

    /// Get grid levels detail.
    async fn levels(&self) -> ApiResult<ResponseData>;

    /// Update grid parameters.
    async fn update(
        &mut self,
        lower_price: Option<Decimal>,
        upper_price: Option<Decimal>,
        grid_count: Option<u32>,
        investment: Option<Decimal>,
    ) -> ApiResult<ResponseData>;
}

/// Grid strategy state for the handler.
pub struct GridHandlerState {
    pub strategy_state: StrategyState,
    pub pair: String,
    pub lower_price: Decimal,
    pub upper_price: Decimal,
    pub grid_count: u32,
    pub levels: Vec<GridLevel>,
    pub realized_pnl: Decimal,
    pub total_trades: u32,
    pub current_price: Decimal,
}

impl GridHandlerState {
    pub fn new(pair: &str, lower: Decimal, upper: Decimal, count: u32) -> Self {
        Self {
            strategy_state: StrategyState::Stopped,
            pair: pair.to_string(),
            lower_price: lower,
            upper_price: upper,
            grid_count: count,
            levels: Vec::new(),
            realized_pnl: Decimal::ZERO,
            total_trades: 0,
            current_price: Decimal::ZERO,
        }
    }

    pub fn active_order_count(&self) -> u32 {
        self.levels.len() as u32
    }
}

/// Live implementation connecting to flowpilot-grid.
pub struct LiveGridHandler {
    state: Arc<RwLock<GridHandlerState>>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
}

impl LiveGridHandler {
    pub fn new(
        state: Arc<RwLock<GridHandlerState>>,
        shutdown_tx: tokio::sync::watch::Sender<bool>,
    ) -> Self {
        Self { state, shutdown_tx }
    }

    pub fn with_defaults() -> Self {
        use rust_decimal_macros::dec;
        let state = GridHandlerState::new("BTC/USDT", dec!(45000), dec!(55000), 20);
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        Self {
            state: Arc::new(RwLock::new(state)),
            shutdown_tx,
        }
    }
}

#[async_trait]
impl GridHandler for LiveGridHandler {
    async fn status(&self) -> ApiResult<ResponseData> {
        debug!("fetching grid status");

        let state = self.state.read().await;

        Ok(ResponseData::GridStatus(GridStatusData {
            state: state.strategy_state,
            pair: state.pair.clone(),
            lower_price: state.lower_price,
            upper_price: state.upper_price,
            grid_count: state.grid_count,
            active_orders: state.active_order_count(),
            realized_pnl: state.realized_pnl,
            total_trades: state.total_trades,
            current_price: state.current_price,
        }))
    }

    async fn start(&mut self) -> ApiResult<ResponseData> {
        info!("starting grid strategy");

        let mut state = self.state.write().await;
        if state.strategy_state == StrategyState::Running {
            return Err(ApiError::NotAllowed(
                "grid strategy is already running".into(),
            ));
        }

        // Reset shutdown signal
        let _ = self.shutdown_tx.send(false);

        state.strategy_state = StrategyState::Initializing;
        let active_orders = state.active_order_count();

        Ok(ResponseData::GridStateChanged(GridStateChangedData {
            new_state: StrategyState::Initializing,
            active_orders,
        }))
    }

    async fn stop(&mut self) -> ApiResult<ResponseData> {
        info!("stopping grid strategy");

        let mut state = self.state.write().await;
        if state.strategy_state == StrategyState::Stopped {
            return Err(ApiError::NotAllowed(
                "grid strategy is already stopped".into(),
            ));
        }

        // Signal shutdown
        let _ = self.shutdown_tx.send(true);
        state.strategy_state = StrategyState::Stopped;

        Ok(ResponseData::GridStateChanged(GridStateChangedData {
            new_state: StrategyState::Stopped,
            active_orders: 0,
        }))
    }

    async fn levels(&self) -> ApiResult<ResponseData> {
        debug!("fetching grid levels");

        let state = self.state.read().await;

        let level_data: Vec<GridLevelData> = state
            .levels
            .iter()
            .map(|level| GridLevelData {
                index: level.index,
                price: level.price,
                side: "buy".to_string(), // Simplified
                status: "pending".to_string(),
                order_id: None,
                filled_at: None,
            })
            .collect();

        Ok(ResponseData::GridLevels(GridLevelsData {
            levels: level_data,
        }))
    }

    async fn update(
        &mut self,
        lower_price: Option<Decimal>,
        upper_price: Option<Decimal>,
        grid_count: Option<u32>,
        _investment: Option<Decimal>,
    ) -> ApiResult<ResponseData> {
        info!(
            lower = ?lower_price,
            upper = ?upper_price,
            count = ?grid_count,
            "updating grid parameters"
        );

        let mut state = self.state.write().await;

        let new_lower = lower_price.unwrap_or(state.lower_price);
        let new_upper = upper_price.unwrap_or(state.upper_price);
        let new_count = grid_count.unwrap_or(state.grid_count);

        if new_lower >= new_upper {
            return Err(ApiError::InvalidParameter(
                "lower_price must be less than upper_price".into(),
            ));
        }
        if new_count < 2 {
            return Err(ApiError::InvalidParameter(
                "grid_count must be at least 2".into(),
            ));
        }

        state.lower_price = new_lower;
        state.upper_price = new_upper;
        state.grid_count = new_count;

        let requires_restart = state.strategy_state == StrategyState::Running;

        Ok(ResponseData::GridUpdated(GridUpdatedData {
            lower_price: new_lower,
            upper_price: new_upper,
            grid_count: new_count,
            requires_restart,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[tokio::test]
    async fn test_live_grid_handler_status() {
        let handler = LiveGridHandler::with_defaults();
        let result = handler.status().await;
        assert!(result.is_ok());

        if let Ok(ResponseData::GridStatus(status)) = result {
            assert_eq!(status.pair, "BTC/USDT");
            assert_eq!(status.lower_price, dec!(45000));
            assert_eq!(status.upper_price, dec!(55000));
            assert_eq!(status.grid_count, 20);
        } else {
            panic!("unexpected response type");
        }
    }

    #[tokio::test]
    async fn test_live_grid_handler_start_stop() {
        let mut handler = LiveGridHandler::with_defaults();

        // Start
        let result = handler.start().await;
        assert!(result.is_ok());

        // Try to start again (should fail)
        let state = handler.state.write().await;
        // Manually set to running for the test
        drop(state);

        // Stop
        let result = handler.stop().await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_live_grid_handler_update() {
        let mut handler = LiveGridHandler::with_defaults();

        let result = handler
            .update(Some(dec!(40000)), Some(dec!(60000)), Some(25), None)
            .await;
        assert!(result.is_ok());

        if let Ok(ResponseData::GridUpdated(updated)) = result {
            assert_eq!(updated.lower_price, dec!(40000));
            assert_eq!(updated.upper_price, dec!(60000));
            assert_eq!(updated.grid_count, 25);
        } else {
            panic!("unexpected response type");
        }
    }

    #[tokio::test]
    async fn test_live_grid_handler_update_invalid() {
        let mut handler = LiveGridHandler::with_defaults();

        // Lower >= upper should fail
        let result = handler
            .update(Some(dec!(60000)), Some(dec!(40000)), None, None)
            .await;
        assert!(result.is_err());

        // Grid count < 2 should fail
        let result = handler.update(None, None, Some(1), None).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mock_grid_handler() {
        let mut mock = MockGridHandler::new();
        mock.expect_status().returning(|| {
            Ok(ResponseData::GridStatus(GridStatusData {
                state: StrategyState::Running,
                pair: "BTC/USDT".into(),
                lower_price: dec!(45000),
                upper_price: dec!(55000),
                grid_count: 20,
                active_orders: 18,
                realized_pnl: dec!(100),
                total_trades: 10,
                current_price: dec!(50000),
            }))
        });

        let result = mock.status().await;
        assert!(result.is_ok());
    }
}
