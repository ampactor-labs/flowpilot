//! CommandBus pattern for unified command execution.
//!
//! The [`CommandBus`] trait provides a single entry point for executing commands
//! from any interface (CLI, Telegram, Web). The [`FlowpilotCommandBus`] implementation
//! routes commands to the appropriate handlers.

use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, error, info, instrument};

use crate::commands::Command;
use crate::error::{ApiError, ApiResult};
use crate::handlers::{ArbHandler, GridHandler, LpHandler, RiskHandler, StatusHandler};
use crate::responses::{CommandResponse, ResponseData};

/// Trait for executing commands.
///
/// This allows different implementations (live, mock, etc.) and makes testing easier.
#[async_trait]
pub trait CommandBus: Send + Sync {
    /// Execute a command and return the response.
    async fn execute(&self, command: Command) -> CommandResponse;
}

/// Context passed to handlers containing shared resources.
pub struct HandlerContext<L, G, A, R, S>
where
    L: LpHandler,
    G: GridHandler,
    A: ArbHandler,
    R: RiskHandler,
    S: StatusHandler,
{
    pub lp: Arc<RwLock<L>>,
    pub grid: Arc<RwLock<G>>,
    pub arb: Arc<RwLock<A>>,
    pub risk: Arc<RwLock<R>>,
    pub status: Arc<RwLock<S>>,
}

impl<L, G, A, R, S> Clone for HandlerContext<L, G, A, R, S>
where
    L: LpHandler,
    G: GridHandler,
    A: ArbHandler,
    R: RiskHandler,
    S: StatusHandler,
{
    fn clone(&self) -> Self {
        Self {
            lp: Arc::clone(&self.lp),
            grid: Arc::clone(&self.grid),
            arb: Arc::clone(&self.arb),
            risk: Arc::clone(&self.risk),
            status: Arc::clone(&self.status),
        }
    }
}

/// The main command bus implementation for flowpilot.
///
/// Routes commands to the appropriate handlers and converts results to responses.
pub struct FlowpilotCommandBus<L, G, A, R, S>
where
    L: LpHandler,
    G: GridHandler,
    A: ArbHandler,
    R: RiskHandler,
    S: StatusHandler,
{
    ctx: HandlerContext<L, G, A, R, S>,
}

impl<L, G, A, R, S> FlowpilotCommandBus<L, G, A, R, S>
where
    L: LpHandler,
    G: GridHandler,
    A: ArbHandler,
    R: RiskHandler,
    S: StatusHandler,
{
    /// Create a new command bus with the given handlers.
    pub fn new(lp: L, grid: G, arb: A, risk: R, status: S) -> Self {
        Self {
            ctx: HandlerContext {
                lp: Arc::new(RwLock::new(lp)),
                grid: Arc::new(RwLock::new(grid)),
                arb: Arc::new(RwLock::new(arb)),
                risk: Arc::new(RwLock::new(risk)),
                status: Arc::new(RwLock::new(status)),
            },
        }
    }

    /// Get the handler context for direct access.
    pub fn context(&self) -> HandlerContext<L, G, A, R, S> {
        self.ctx.clone()
    }
}

#[async_trait]
impl<L, G, A, R, S> CommandBus for FlowpilotCommandBus<L, G, A, R, S>
where
    L: LpHandler + 'static,
    G: GridHandler + 'static,
    A: ArbHandler + 'static,
    R: RiskHandler + 'static,
    S: StatusHandler + 'static,
{
    #[instrument(skip(self), fields(category = %command.category(), mutating = %command.is_mutating()))]
    async fn execute(&self, command: Command) -> CommandResponse {
        debug!("executing command");

        let result = self.dispatch(command).await;

        match result {
            Ok(data) => {
                info!("command executed successfully");
                CommandResponse::success("OK", data)
            }
            Err(e) => {
                error!(error = %e, "command execution failed");
                CommandResponse::error("Command failed", e.to_string())
            }
        }
    }
}

impl<L, G, A, R, S> FlowpilotCommandBus<L, G, A, R, S>
where
    L: LpHandler,
    G: GridHandler,
    A: ArbHandler,
    R: RiskHandler,
    S: StatusHandler,
{
    async fn dispatch(&self, command: Command) -> ApiResult<ResponseData> {
        match command {
            // Status commands
            Command::GetStatus => {
                let handler = self.ctx.status.read().await;
                handler.get_status().await
            }
            Command::GetPortfolioSummary => {
                let handler = self.ctx.status.read().await;
                handler.get_portfolio_summary().await
            }

            // LP commands
            Command::LpStatus => {
                let handler = self.ctx.lp.read().await;
                handler.status().await
            }
            Command::LpPosition { position_id } => {
                let handler = self.ctx.lp.read().await;
                handler.position(&position_id).await
            }
            Command::LpPositions => {
                let handler = self.ctx.lp.read().await;
                handler.positions().await
            }
            Command::LpPools => {
                let handler = self.ctx.lp.read().await;
                handler.pools().await
            }
            Command::LpOpen {
                pool_address,
                amount_a,
                amount_b,
                price_lower,
                price_upper,
                slippage_bps,
            } => {
                let mut handler = self.ctx.lp.write().await;
                handler
                    .open_position(
                        &pool_address,
                        amount_a,
                        amount_b,
                        price_lower,
                        price_upper,
                        slippage_bps,
                    )
                    .await
            }
            Command::LpClose {
                position_id,
                slippage_bps,
            } => {
                let mut handler = self.ctx.lp.write().await;
                handler.close_position(&position_id, slippage_bps).await
            }
            Command::LpCollectFees { position_id } => {
                let mut handler = self.ctx.lp.write().await;
                handler.collect_fees(&position_id).await
            }
            Command::LpCollectAllFees => {
                let mut handler = self.ctx.lp.write().await;
                handler.collect_all_fees().await
            }
            Command::LpRebalance {
                position_id,
                new_price_lower,
                new_price_upper,
                slippage_bps,
            } => {
                let mut handler = self.ctx.lp.write().await;
                handler
                    .rebalance(&position_id, new_price_lower, new_price_upper, slippage_bps)
                    .await
            }
            Command::LpAutoRebalance {
                position_id,
                enabled,
            } => {
                let mut handler = self.ctx.lp.write().await;
                handler.set_auto_rebalance(&position_id, enabled).await
            }
            Command::LpAutoExit {
                position_id,
                enabled,
                threshold_pct,
            } => {
                let mut handler = self.ctx.lp.write().await;
                handler
                    .set_auto_exit(&position_id, enabled, threshold_pct)
                    .await
            }

            // Grid commands
            Command::GridStatus => {
                let handler = self.ctx.grid.read().await;
                handler.status().await
            }
            Command::GridStart => {
                let mut handler = self.ctx.grid.write().await;
                handler.start().await
            }
            Command::GridStop => {
                let mut handler = self.ctx.grid.write().await;
                handler.stop().await
            }
            Command::GridLevels => {
                let handler = self.ctx.grid.read().await;
                handler.levels().await
            }
            Command::GridUpdate {
                lower_price,
                upper_price,
                grid_count,
                investment,
            } => {
                let mut handler = self.ctx.grid.write().await;
                handler
                    .update(lower_price, upper_price, grid_count, investment)
                    .await
            }

            // Arb commands
            Command::ArbStatus => {
                let handler = self.ctx.arb.read().await;
                handler.status().await
            }
            Command::ArbStart => {
                let mut handler = self.ctx.arb.write().await;
                handler.start().await
            }
            Command::ArbStop => {
                let mut handler = self.ctx.arb.write().await;
                handler.stop().await
            }
            Command::ArbGetOpportunities => {
                let handler = self.ctx.arb.read().await;
                handler.opportunities().await
            }
            Command::ArbHistory { limit } => {
                let handler = self.ctx.arb.read().await;
                handler.history(limit).await
            }

            // Strategy commands
            Command::StartStrategy { strategy } => self.start_strategy(&strategy).await,
            Command::StopStrategy { strategy } => self.stop_strategy(&strategy).await,

            // Risk commands
            Command::GetRiskStatus => {
                let handler = self.ctx.risk.read().await;
                handler.status().await
            }
            Command::ResetRiskCounters => {
                let mut handler = self.ctx.risk.write().await;
                handler.reset_counters().await
            }
            Command::TriggerCircuitBreaker { reason } => {
                let mut handler = self.ctx.risk.write().await;
                handler.trigger_circuit_breaker(&reason).await
            }
            Command::ResetCircuitBreaker => {
                let mut handler = self.ctx.risk.write().await;
                handler.reset_circuit_breaker().await
            }
        }
    }

    async fn start_strategy(&self, strategy: &str) -> ApiResult<ResponseData> {
        match strategy.to_lowercase().as_str() {
            "grid" => {
                let mut handler = self.ctx.grid.write().await;
                handler.start().await
            }
            "arb" => {
                let mut handler = self.ctx.arb.write().await;
                handler.start().await
            }
            "lp" => {
                // LP doesn't have start/stop in the same way
                Err(ApiError::NotAllowed(
                    "LP strategy is always active - use position commands".into(),
                ))
            }
            "all" => {
                // Start grid and arb
                let mut grid = self.ctx.grid.write().await;
                grid.start().await?;
                drop(grid);

                let mut arb = self.ctx.arb.write().await;
                arb.start().await
            }
            _ => Err(ApiError::InvalidParameter(format!(
                "unknown strategy: {}. Use 'grid', 'arb', 'lp', or 'all'",
                strategy
            ))),
        }
    }

    async fn stop_strategy(&self, strategy: &str) -> ApiResult<ResponseData> {
        match strategy.to_lowercase().as_str() {
            "grid" => {
                let mut handler = self.ctx.grid.write().await;
                handler.stop().await
            }
            "arb" => {
                let mut handler = self.ctx.arb.write().await;
                handler.stop().await
            }
            "lp" => Err(ApiError::NotAllowed(
                "LP strategy is always active - use position commands to close positions".into(),
            )),
            "all" => {
                // Stop grid and arb
                let mut grid = self.ctx.grid.write().await;
                grid.stop().await?;
                drop(grid);

                let mut arb = self.ctx.arb.write().await;
                arb.stop().await
            }
            _ => Err(ApiError::InvalidParameter(format!(
                "unknown strategy: {}. Use 'grid', 'arb', 'lp', or 'all'",
                strategy
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::{
        MockArbHandler, MockGridHandler, MockLpHandler, MockRiskHandler, MockStatusHandler,
    };
    use crate::responses::*;
    use flowpilot_core::types::StrategyState;
    use rust_decimal_macros::dec;

    fn create_mock_bus() -> FlowpilotCommandBus<
        MockLpHandler,
        MockGridHandler,
        MockArbHandler,
        MockRiskHandler,
        MockStatusHandler,
    > {
        let mut lp = MockLpHandler::new();
        lp.expect_status().returning(|| {
            Ok(ResponseData::LpStatus(LpStatusData {
                total_value_usd: dec!(1000),
                total_fees_earned: dec!(50),
                total_il: dec!(-20),
                total_il_pct: dec!(-2.0),
                position_count: 2,
                in_range_count: 1,
                out_of_range_count: 1,
            }))
        });

        let mut grid = MockGridHandler::new();
        grid.expect_status().returning(|| {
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

        let arb = MockArbHandler::new();
        let risk = MockRiskHandler::new();
        let status = MockStatusHandler::new();

        FlowpilotCommandBus::new(lp, grid, arb, risk, status)
    }

    #[tokio::test]
    async fn test_execute_lp_status() {
        let bus = create_mock_bus();
        let response = bus.execute(Command::LpStatus).await;
        assert!(response.success);
        assert!(response.data.is_some());
    }

    #[tokio::test]
    async fn test_execute_grid_status() {
        let bus = create_mock_bus();
        let response = bus.execute(Command::GridStatus).await;
        assert!(response.success);
    }

    #[tokio::test]
    async fn test_command_category_tracking() {
        let cmd = Command::LpStatus;
        assert_eq!(cmd.category(), "lp");
        assert!(!cmd.is_mutating());

        let cmd = Command::GridStart;
        assert_eq!(cmd.category(), "grid");
        assert!(cmd.is_mutating());
    }
}
