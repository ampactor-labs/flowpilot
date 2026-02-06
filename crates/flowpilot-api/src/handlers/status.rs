//! System status command handlers.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;
use tracing::debug;

use flowpilot_core::types::{Portfolio, StrategyState};

use crate::error::ApiResult;
use crate::responses::*;

#[cfg(test)]
use mockall::automock;

/// Handler trait for status operations.
#[cfg_attr(test, automock)]
#[async_trait]
pub trait StatusHandler: Send + Sync {
    /// Get overall system status.
    async fn get_status(&self) -> ApiResult<ResponseData>;

    /// Get portfolio summary.
    async fn get_portfolio_summary(&self) -> ApiResult<ResponseData>;
}

/// Live implementation for system status.
pub struct LiveStatusHandler {
    start_time: Instant,
    portfolio: Arc<RwLock<Portfolio>>,
    strategies: Vec<StrategyInfo>,
    circuit_breaker_active: Arc<RwLock<bool>>,
    last_trade_at: Arc<RwLock<Option<DateTime<Utc>>>>,
}

/// Static info about a strategy for status reporting.
pub struct StrategyInfo {
    pub name: String,
    pub state: Arc<RwLock<StrategyState>>,
    pub realized_pnl: Arc<RwLock<Decimal>>,
    pub trade_count: Arc<RwLock<u32>>,
}

impl LiveStatusHandler {
    pub fn new(
        portfolio: Arc<RwLock<Portfolio>>,
        strategies: Vec<StrategyInfo>,
        circuit_breaker_active: Arc<RwLock<bool>>,
        last_trade_at: Arc<RwLock<Option<DateTime<Utc>>>>,
    ) -> Self {
        Self {
            start_time: Instant::now(),
            portfolio,
            strategies,
            circuit_breaker_active,
            last_trade_at,
        }
    }

    /// Create with just portfolio for minimal setup.
    pub fn minimal(portfolio: Arc<RwLock<Portfolio>>) -> Self {
        Self {
            start_time: Instant::now(),
            portfolio,
            strategies: Vec::new(),
            circuit_breaker_active: Arc::new(RwLock::new(false)),
            last_trade_at: Arc::new(RwLock::new(None)),
        }
    }
}

#[async_trait]
impl StatusHandler for LiveStatusHandler {
    async fn get_status(&self) -> ApiResult<ResponseData> {
        debug!("fetching system status");

        let uptime = self.start_time.elapsed().as_secs();
        let circuit_breaker_active = *self.circuit_breaker_active.read().await;
        let last_trade_at = *self.last_trade_at.read().await;

        let mut strategy_statuses = Vec::with_capacity(self.strategies.len());
        for info in &self.strategies {
            let state = *info.state.read().await;
            let pnl = *info.realized_pnl.read().await;
            let trades = *info.trade_count.read().await;

            strategy_statuses.push(StrategyStatusData {
                name: info.name.clone(),
                state,
                realized_pnl: pnl,
                trade_count: trades,
            });
        }

        Ok(ResponseData::SystemStatus(SystemStatusData {
            uptime_secs: uptime,
            strategies: strategy_statuses,
            circuit_breaker_active,
            last_trade_at,
        }))
    }

    async fn get_portfolio_summary(&self) -> ApiResult<ResponseData> {
        debug!("fetching portfolio summary");

        let portfolio = self.portfolio.read().await;

        let balances: Vec<BalanceData> = portfolio
            .balances
            .iter()
            .map(|(asset, amount)| {
                // For a real implementation, we'd track locked amounts separately
                BalanceData {
                    asset: asset.clone(),
                    free: *amount,
                    locked: Decimal::ZERO,
                }
            })
            .collect();

        Ok(ResponseData::PortfolioSummary(PortfolioSummaryData {
            total_value_usdt: portfolio.total_value_usdt,
            realized_pnl: portfolio.realized_pnl,
            unrealized_pnl: portfolio.unrealized_pnl,
            current_drawdown_pct: portfolio.current_drawdown_pct,
            max_drawdown_pct: portfolio.max_drawdown_pct,
            balances,
            open_orders_count: portfolio.open_orders.len() as u32,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[tokio::test]
    async fn test_live_status_handler_minimal() {
        let portfolio = Arc::new(RwLock::new(Portfolio::new()));
        let handler = LiveStatusHandler::minimal(portfolio);

        let result = handler.get_status().await;
        assert!(result.is_ok());

        if let Ok(ResponseData::SystemStatus(status)) = result {
            assert!(!status.circuit_breaker_active);
            assert!(status.strategies.is_empty());
        } else {
            panic!("unexpected response type");
        }
    }

    #[tokio::test]
    async fn test_live_status_handler_portfolio() {
        let mut portfolio = Portfolio::new();
        portfolio.total_value_usdt = dec!(10000);
        portfolio.realized_pnl = dec!(500);
        portfolio.balances.insert("USDT".into(), dec!(5000));
        portfolio.balances.insert("BTC".into(), dec!(0.1));

        let portfolio = Arc::new(RwLock::new(portfolio));
        let handler = LiveStatusHandler::minimal(portfolio);

        let result = handler.get_portfolio_summary().await;
        assert!(result.is_ok());

        if let Ok(ResponseData::PortfolioSummary(summary)) = result {
            assert_eq!(summary.total_value_usdt, dec!(10000));
            assert_eq!(summary.realized_pnl, dec!(500));
            assert_eq!(summary.balances.len(), 2);
        } else {
            panic!("unexpected response type");
        }
    }

    #[tokio::test]
    async fn test_mock_status_handler() {
        let mut mock = MockStatusHandler::new();
        mock.expect_get_status().returning(|| {
            Ok(ResponseData::SystemStatus(SystemStatusData {
                uptime_secs: 3600,
                strategies: vec![],
                circuit_breaker_active: false,
                last_trade_at: None,
            }))
        });

        let result = mock.get_status().await;
        assert!(result.is_ok());
    }
}
