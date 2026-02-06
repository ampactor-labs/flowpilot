//! Arbitrage command handlers.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info};

use flowpilot_arb::ArbOpportunity;
use flowpilot_core::types::StrategyState;

use crate::error::{ApiError, ApiResult};
use crate::responses::*;

#[cfg(test)]
use mockall::automock;

/// Handler trait for Arb operations.
#[cfg_attr(test, automock)]
#[async_trait]
pub trait ArbHandler: Send + Sync {
    /// Get arbitrage strategy status.
    async fn status(&self) -> ApiResult<ResponseData>;

    /// Start the arbitrage strategy.
    async fn start(&mut self) -> ApiResult<ResponseData>;

    /// Stop the arbitrage strategy.
    async fn stop(&mut self) -> ApiResult<ResponseData>;

    /// Get current opportunities.
    async fn opportunities(&self) -> ApiResult<ResponseData>;

    /// Get execution history.
    async fn history(&self, limit: u32) -> ApiResult<ResponseData>;
}

/// Arb trade record for history.
#[derive(Debug, Clone)]
pub struct ArbTradeRecord {
    pub id: String,
    pub token_in: String,
    pub token_out: String,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub profit: Decimal,
    pub profit_bps: Decimal,
    pub tx_signature: String,
    pub executed_at: DateTime<Utc>,
}

/// Arb strategy state for the handler.
pub struct ArbHandlerState {
    pub strategy_state: StrategyState,
    pub opportunities_scanned: u64,
    pub trades_executed: u64,
    pub realized_pnl: Decimal,
    pub last_opportunity_at: Option<DateTime<Utc>>,
    pub last_trade_at: Option<DateTime<Utc>>,
    pub scanning_pairs: Vec<String>,
    pub current_opportunities: Vec<ArbOpportunity>,
    pub trade_history: Vec<ArbTradeRecord>,
}

impl ArbHandlerState {
    pub fn new() -> Self {
        Self {
            strategy_state: StrategyState::Stopped,
            opportunities_scanned: 0,
            trades_executed: 0,
            realized_pnl: Decimal::ZERO,
            last_opportunity_at: None,
            last_trade_at: None,
            scanning_pairs: vec!["SOL/USDC".to_string()],
            current_opportunities: Vec::new(),
            trade_history: Vec::new(),
        }
    }
}

impl Default for ArbHandlerState {
    fn default() -> Self {
        Self::new()
    }
}

/// Live implementation connecting to flowpilot-arb.
pub struct LiveArbHandler {
    state: Arc<RwLock<ArbHandlerState>>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
}

impl LiveArbHandler {
    pub fn new(
        state: Arc<RwLock<ArbHandlerState>>,
        shutdown_tx: tokio::sync::watch::Sender<bool>,
    ) -> Self {
        Self { state, shutdown_tx }
    }

    pub fn with_defaults() -> Self {
        let state = ArbHandlerState::new();
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        Self {
            state: Arc::new(RwLock::new(state)),
            shutdown_tx,
        }
    }
}

#[async_trait]
impl ArbHandler for LiveArbHandler {
    async fn status(&self) -> ApiResult<ResponseData> {
        debug!("fetching arb status");

        let state = self.state.read().await;

        Ok(ResponseData::ArbStatus(ArbStatusData {
            state: state.strategy_state,
            opportunities_scanned: state.opportunities_scanned,
            trades_executed: state.trades_executed,
            realized_pnl: state.realized_pnl,
            last_opportunity_at: state.last_opportunity_at,
            last_trade_at: state.last_trade_at,
            scanning_pairs: state.scanning_pairs.clone(),
        }))
    }

    async fn start(&mut self) -> ApiResult<ResponseData> {
        info!("starting arb strategy");

        let mut state = self.state.write().await;
        if state.strategy_state == StrategyState::Running {
            return Err(ApiError::NotAllowed(
                "arb strategy is already running".into(),
            ));
        }

        // Reset shutdown signal
        let _ = self.shutdown_tx.send(false);
        state.strategy_state = StrategyState::Initializing;

        Ok(ResponseData::ArbStateChanged(ArbStateChangedData {
            new_state: StrategyState::Initializing,
        }))
    }

    async fn stop(&mut self) -> ApiResult<ResponseData> {
        info!("stopping arb strategy");

        let mut state = self.state.write().await;
        if state.strategy_state == StrategyState::Stopped {
            return Err(ApiError::NotAllowed(
                "arb strategy is already stopped".into(),
            ));
        }

        // Signal shutdown
        let _ = self.shutdown_tx.send(true);
        state.strategy_state = StrategyState::Stopped;

        Ok(ResponseData::ArbStateChanged(ArbStateChangedData {
            new_state: StrategyState::Stopped,
        }))
    }

    async fn opportunities(&self) -> ApiResult<ResponseData> {
        debug!("fetching arb opportunities");

        let state = self.state.read().await;

        let opp_data: Vec<ArbOpportunityData> = state
            .current_opportunities
            .iter()
            .map(|opp| ArbOpportunityData {
                id: opp.id.clone(),
                token_in: opp.input_mint.clone(),
                token_out: opp.output_mint.clone(),
                path: vec![opp.input_mint.clone(), opp.output_mint.clone()],
                input_amount: opp.amount_in,
                expected_output: opp.expected_out,
                profit_bps: opp.spread_bps,
                dexs: vec![opp.buy_dex.to_string(), opp.sell_dex.to_string()],
                detected_at: opp.timestamp,
            })
            .collect();

        Ok(ResponseData::ArbOpportunities(ArbOpportunitiesData {
            opportunities: opp_data,
        }))
    }

    async fn history(&self, limit: u32) -> ApiResult<ResponseData> {
        debug!(limit = %limit, "fetching arb history");

        let state = self.state.read().await;

        let trade_data: Vec<ArbTradeData> = state
            .trade_history
            .iter()
            .take(limit as usize)
            .map(|trade| ArbTradeData {
                id: trade.id.clone(),
                token_in: trade.token_in.clone(),
                token_out: trade.token_out.clone(),
                input_amount: trade.input_amount,
                output_amount: trade.output_amount,
                profit: trade.profit,
                profit_bps: trade.profit_bps,
                tx_signature: trade.tx_signature.clone(),
                executed_at: trade.executed_at,
            })
            .collect();

        Ok(ResponseData::ArbHistory(ArbHistoryData {
            trades: trade_data,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[tokio::test]
    async fn test_live_arb_handler_status() {
        let handler = LiveArbHandler::with_defaults();
        let result = handler.status().await;
        assert!(result.is_ok());

        if let Ok(ResponseData::ArbStatus(status)) = result {
            assert_eq!(status.state, StrategyState::Stopped);
            assert_eq!(status.opportunities_scanned, 0);
            assert!(status.scanning_pairs.contains(&"SOL/USDC".to_string()));
        } else {
            panic!("unexpected response type");
        }
    }

    #[tokio::test]
    async fn test_live_arb_handler_start_stop() {
        let mut handler = LiveArbHandler::with_defaults();

        // Start
        let result = handler.start().await;
        assert!(result.is_ok());

        // Stop
        let result = handler.stop().await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_live_arb_handler_history() {
        let handler = LiveArbHandler::with_defaults();
        let result = handler.history(10).await;
        assert!(result.is_ok());

        if let Ok(ResponseData::ArbHistory(history)) = result {
            assert!(history.trades.is_empty());
        } else {
            panic!("unexpected response type");
        }
    }

    #[tokio::test]
    async fn test_mock_arb_handler() {
        let mut mock = MockArbHandler::new();
        mock.expect_status().returning(|| {
            Ok(ResponseData::ArbStatus(ArbStatusData {
                state: StrategyState::Running,
                opportunities_scanned: 1000,
                trades_executed: 5,
                realized_pnl: dec!(50),
                last_opportunity_at: Some(Utc::now()),
                last_trade_at: Some(Utc::now()),
                scanning_pairs: vec!["SOL/USDC".into()],
            }))
        });

        let result = mock.status().await;
        assert!(result.is_ok());
    }
}
