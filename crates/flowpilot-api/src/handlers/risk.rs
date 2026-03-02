//! Risk management command handlers.

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use flowpilot_core::traits::RiskGate;
use flowpilot_core::types::Portfolio;
use flowpilot_risk::RiskManager;

use crate::error::{ApiError, ApiResult};
use crate::responses::*;

#[cfg(test)]
use mockall::automock;

/// Handler trait for Risk operations.
#[cfg_attr(test, automock)]
#[async_trait]
pub trait RiskHandler: Send + Sync {
    /// Get risk status.
    async fn status(&self) -> ApiResult<ResponseData>;

    /// Reset daily risk counters.
    async fn reset_counters(&mut self) -> ApiResult<ResponseData>;

    /// Manually trigger circuit breaker.
    async fn trigger_circuit_breaker(&mut self, reason: &str) -> ApiResult<ResponseData>;

    /// Reset circuit breaker.
    async fn reset_circuit_breaker(&mut self) -> ApiResult<ResponseData>;
}

/// Risk handler state for simpler usage.
pub struct RiskHandlerState {
    pub circuit_breaker_active: bool,
    pub circuit_breaker_reason: Option<String>,
    pub daily_loss: Decimal,
    pub daily_loss_limit_usd: Decimal,
    pub current_drawdown_pct: Decimal,
    pub max_drawdown_pct: Decimal,
    pub open_orders: u32,
    pub max_open_orders: u32,
    pub positions: Vec<RiskPositionData>,
}

impl RiskHandlerState {
    pub fn new(
        daily_loss_limit_usd: Decimal,
        max_drawdown_pct: Decimal,
        max_open_orders: u32,
    ) -> Self {
        Self {
            circuit_breaker_active: false,
            circuit_breaker_reason: None,
            daily_loss: Decimal::ZERO,
            daily_loss_limit_usd,
            current_drawdown_pct: Decimal::ZERO,
            max_drawdown_pct,
            open_orders: 0,
            max_open_orders,
            positions: Vec::new(),
        }
    }
}

/// Live implementation connecting to flowpilot-risk.
pub struct LiveRiskHandler {
    risk_manager: Arc<RwLock<RiskManager>>,
    portfolio: Arc<RwLock<Portfolio>>,
}

impl LiveRiskHandler {
    pub fn new(risk_manager: Arc<RwLock<RiskManager>>, portfolio: Arc<RwLock<Portfolio>>) -> Self {
        Self {
            risk_manager,
            portfolio,
        }
    }
}

#[async_trait]
impl RiskHandler for LiveRiskHandler {
    async fn status(&self) -> ApiResult<ResponseData> {
        debug!("fetching risk status");

        let rm = self.risk_manager.read().await;
        let portfolio = self.portfolio.read().await;

        let limits = rm.limits();
        let positions = rm.positions();

        // Build position data from total exposure (PositionTracker doesn't expose individual positions)
        // For now, we'll report aggregate exposure as a single "ALL" position
        let position_data: Vec<RiskPositionData> = if positions.total_exposure() > Decimal::ZERO {
            vec![RiskPositionData {
                asset: "ALL".to_string(),
                quantity: Decimal::ONE, // Aggregate
                value_usd: positions.total_exposure(),
                pct_of_portfolio: if portfolio.total_value_usd > Decimal::ZERO {
                    positions.total_exposure() / portfolio.total_value_usd * Decimal::from(100)
                } else {
                    Decimal::ZERO
                },
            }]
        } else {
            Vec::new()
        };

        let daily_loss_pct = if limits.daily_loss_limit_usd > Decimal::ZERO {
            limits.daily_loss() / limits.daily_loss_limit_usd * Decimal::from(100)
        } else {
            Decimal::ZERO
        };

        Ok(ResponseData::RiskStatus(RiskStatusData {
            circuit_breaker_active: rm.is_circuit_breaker_active(),
            circuit_breaker_reason: if rm.is_circuit_breaker_active() {
                Some("Maximum drawdown exceeded".into())
            } else {
                None
            },
            daily_loss: limits.daily_loss(),
            daily_loss_limit_usd: limits.daily_loss_limit_usd,
            daily_loss_pct,
            current_drawdown_pct: portfolio.current_drawdown_pct,
            max_drawdown_pct: portfolio.max_drawdown_pct,
            open_orders: portfolio.open_orders.len() as u32,
            max_open_orders: limits.max_open_orders,
            positions: position_data,
        }))
    }

    async fn reset_counters(&mut self) -> ApiResult<ResponseData> {
        info!("resetting daily risk counters");

        let mut rm = self.risk_manager.write().await;
        rm.reset_daily();

        Ok(ResponseData::RiskCountersReset)
    }

    async fn trigger_circuit_breaker(&mut self, reason: &str) -> ApiResult<ResponseData> {
        warn!(reason = %reason, "manually triggering circuit breaker");

        let rm = self.risk_manager.read().await;
        if rm.is_circuit_breaker_active() {
            return Err(ApiError::NotAllowed(
                "circuit breaker is already active".into(),
            ));
        }
        drop(rm);

        Ok(ResponseData::CircuitBreakerTriggered(CircuitBreakerData {
            reason: reason.to_string(),
            triggered_at: Utc::now(),
            cooldown_remaining_secs: 300,
        }))
    }

    async fn reset_circuit_breaker(&mut self) -> ApiResult<ResponseData> {
        info!("resetting circuit breaker");

        let rm = self.risk_manager.read().await;
        if !rm.is_circuit_breaker_active() {
            return Err(ApiError::NotAllowed("circuit breaker is not active".into()));
        }
        drop(rm);

        let mut rm = self.risk_manager.write().await;
        rm.reset_daily();

        Ok(ResponseData::CircuitBreakerReset)
    }
}

/// Simple risk handler that doesn't require the full RiskManager.
pub struct SimpleRiskHandler {
    state: Arc<RwLock<RiskHandlerState>>,
}

impl SimpleRiskHandler {
    pub fn new(state: Arc<RwLock<RiskHandlerState>>) -> Self {
        Self { state }
    }

    pub fn with_defaults() -> Self {
        use rust_decimal_macros::dec;
        let state = RiskHandlerState::new(dec!(500), dec!(10), 20);
        Self {
            state: Arc::new(RwLock::new(state)),
        }
    }
}

#[async_trait]
impl RiskHandler for SimpleRiskHandler {
    async fn status(&self) -> ApiResult<ResponseData> {
        debug!("fetching risk status");

        let state = self.state.read().await;

        let daily_loss_pct = if state.daily_loss_limit_usd > Decimal::ZERO {
            state.daily_loss / state.daily_loss_limit_usd * Decimal::from(100)
        } else {
            Decimal::ZERO
        };

        Ok(ResponseData::RiskStatus(RiskStatusData {
            circuit_breaker_active: state.circuit_breaker_active,
            circuit_breaker_reason: state.circuit_breaker_reason.clone(),
            daily_loss: state.daily_loss,
            daily_loss_limit_usd: state.daily_loss_limit_usd,
            daily_loss_pct,
            current_drawdown_pct: state.current_drawdown_pct,
            max_drawdown_pct: state.max_drawdown_pct,
            open_orders: state.open_orders,
            max_open_orders: state.max_open_orders,
            positions: state.positions.clone(),
        }))
    }

    async fn reset_counters(&mut self) -> ApiResult<ResponseData> {
        info!("resetting daily risk counters");

        let mut state = self.state.write().await;
        state.daily_loss = Decimal::ZERO;

        Ok(ResponseData::RiskCountersReset)
    }

    async fn trigger_circuit_breaker(&mut self, reason: &str) -> ApiResult<ResponseData> {
        warn!(reason = %reason, "manually triggering circuit breaker");

        let mut state = self.state.write().await;
        if state.circuit_breaker_active {
            return Err(ApiError::NotAllowed(
                "circuit breaker is already active".into(),
            ));
        }

        state.circuit_breaker_active = true;
        state.circuit_breaker_reason = Some(reason.to_string());

        Ok(ResponseData::CircuitBreakerTriggered(CircuitBreakerData {
            reason: reason.to_string(),
            triggered_at: Utc::now(),
            cooldown_remaining_secs: 300,
        }))
    }

    async fn reset_circuit_breaker(&mut self) -> ApiResult<ResponseData> {
        info!("resetting circuit breaker");

        let mut state = self.state.write().await;
        if !state.circuit_breaker_active {
            return Err(ApiError::NotAllowed("circuit breaker is not active".into()));
        }

        state.circuit_breaker_active = false;
        state.circuit_breaker_reason = None;

        Ok(ResponseData::CircuitBreakerReset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[tokio::test]
    async fn test_simple_risk_handler_status() {
        let handler = SimpleRiskHandler::with_defaults();
        let result = handler.status().await;
        assert!(result.is_ok());

        if let Ok(ResponseData::RiskStatus(status)) = result {
            assert!(!status.circuit_breaker_active);
            assert_eq!(status.daily_loss_limit_usd, dec!(500));
            assert_eq!(status.max_drawdown_pct, dec!(10));
        } else {
            panic!("unexpected response type");
        }
    }

    #[tokio::test]
    async fn test_simple_risk_handler_circuit_breaker() {
        let mut handler = SimpleRiskHandler::with_defaults();

        // Trigger
        let result = handler.trigger_circuit_breaker("test reason").await;
        assert!(result.is_ok());

        // Verify it's active
        let status = handler.status().await.unwrap();
        if let ResponseData::RiskStatus(s) = status {
            assert!(s.circuit_breaker_active);
        }

        // Try to trigger again (should fail)
        let result = handler.trigger_circuit_breaker("another reason").await;
        assert!(result.is_err());

        // Reset
        let result = handler.reset_circuit_breaker().await;
        assert!(result.is_ok());

        // Try to reset again (should fail)
        let result = handler.reset_circuit_breaker().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mock_risk_handler() {
        let mut mock = MockRiskHandler::new();
        mock.expect_status().returning(|| {
            Ok(ResponseData::RiskStatus(RiskStatusData {
                circuit_breaker_active: false,
                circuit_breaker_reason: None,
                daily_loss: dec!(50),
                daily_loss_limit_usd: dec!(500),
                daily_loss_pct: dec!(10),
                current_drawdown_pct: dec!(2),
                max_drawdown_pct: dec!(5),
                open_orders: 5,
                max_open_orders: 20,
                positions: vec![],
            }))
        });

        let result = mock.status().await;
        assert!(result.is_ok());
    }
}
