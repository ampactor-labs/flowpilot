//! HTTP request handlers.
//!
//! Each handler delegates to the [`CommandBus`] and converts responses to HTTP.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use flowpilot_api::Command;
use rust_decimal::Decimal;
use serde::Deserialize;
use tracing::debug;

use crate::AppState;
use crate::auth::AuthenticatedUser;

// ═══════════════════════════════════════════════════════════════════════════════
// Status Handlers
// ═══════════════════════════════════════════════════════════════════════════════

/// Returns the current system status including active strategies and health info.
///
/// # Endpoint
/// `GET /api/v1/status`
///
/// # Response
/// Returns [`SystemStatusData`] with running strategies, uptime, and connection status.
pub async fn get_status(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::GetStatus).await;
    Json(response)
}

/// Returns a summary of the portfolio including balances and P&L.
///
/// # Endpoint
/// `GET /api/v1/portfolio`
///
/// # Response
/// Returns [`PortfolioSummaryData`] with total value, positions, and daily P&L.
pub async fn get_portfolio(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::GetPortfolioSummary).await;
    Json(response)
}

// ═══════════════════════════════════════════════════════════════════════════════
// LP Handlers
// ═══════════════════════════════════════════════════════════════════════════════

/// Returns LP portfolio status including total value, fees earned, and IL.
///
/// # Endpoint
/// `GET /api/v1/lp/status`
///
/// # Response
/// Returns [`LpStatusData`] with aggregate metrics across all LP positions.
pub async fn lp_status(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::LpStatus).await;
    Json(response)
}

/// Returns all LP positions with their current status.
///
/// # Endpoint
/// `GET /api/v1/lp/positions`
///
/// # Response
/// Returns [`LpPositionsData`] containing a list of all position summaries.
pub async fn lp_positions(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::LpPositions).await;
    Json(response)
}

/// Returns detailed information for a specific LP position.
///
/// # Endpoint
/// `GET /api/v1/lp/positions/:id`
///
/// # Path Parameters
/// - `id`: The position address (Solana public key)
///
/// # Response
/// Returns [`LpPositionData`] with full position details including IL and fees.
pub async fn lp_position(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::LpPosition { position_id: id })
        .await;
    Json(response)
}

/// Returns all tracked LP pools.
///
/// # Endpoint
/// `GET /api/v1/lp/pools`
///
/// # Response
/// Returns [`LpPoolsData`] with pool addresses, pairs, and current prices.
pub async fn lp_pools(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::LpPools).await;
    Json(response)
}

/// Request body for opening an LP position.
///
/// All amounts use [`Decimal`] for financial precision.
#[derive(Debug, Deserialize)]
pub struct LpOpenRequest {
    /// The Whirlpool address to provide liquidity to.
    pub pool_address: String,
    /// Amount of token A to deposit.
    pub amount_a: Decimal,
    /// Amount of token B to deposit.
    pub amount_b: Decimal,
    /// Lower price boundary for the position.
    pub price_lower: Decimal,
    /// Upper price boundary for the position.
    pub price_upper: Decimal,
    /// Slippage tolerance in basis points (default: 50 = 0.5%).
    #[serde(default = "default_slippage")]
    pub slippage_bps: u32,
}

fn default_slippage() -> u32 {
    50
}

/// Opens a new LP position on an Orca Whirlpool.
///
/// # Endpoint
/// `POST /api/v1/lp/positions`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Request Body
/// [`LpOpenRequest`] with pool address, amounts, and price range.
///
/// # Response
/// Returns [`LpOpenedData`] with the new position address and details.
pub async fn lp_open(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Json(req): Json<LpOpenRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::LpOpen {
            pool_address: req.pool_address,
            amount_a: req.amount_a,
            amount_b: req.amount_b,
            price_lower: req.price_lower,
            price_upper: req.price_upper,
            slippage_bps: req.slippage_bps,
        })
        .await;
    Json(response)
}

/// Closes an LP position and withdraws all liquidity.
///
/// # Endpoint
/// `DELETE /api/v1/lp/positions/:id`
///
/// # Path Parameters
/// - `id`: The position address to close
///
/// # Query Parameters
/// - `slippage_bps`: Optional slippage tolerance (default: 50)
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`LpClosedData`] with withdrawn amounts and final P&L.
pub async fn lp_close(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Path(id): Path<String>,
    Query(params): Query<SlippageParams>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::LpClose {
            position_id: id,
            slippage_bps: params.slippage_bps.unwrap_or(50),
        })
        .await;
    Json(response)
}

/// Query parameters for slippage tolerance.
#[derive(Debug, Deserialize)]
pub struct SlippageParams {
    /// Slippage tolerance in basis points (1 bp = 0.01%).
    pub slippage_bps: Option<u32>,
}

/// Collects accumulated trading fees from an LP position.
///
/// # Endpoint
/// `POST /api/v1/lp/positions/:id/collect`
///
/// # Path Parameters
/// - `id`: The position address
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`LpFeesCollectedData`] with collected amounts.
pub async fn lp_collect_fees(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::LpCollectFees { position_id: id })
        .await;
    Json(response)
}

/// Collects accumulated fees from all LP positions.
///
/// # Endpoint
/// `POST /api/v1/lp/collect-all`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns aggregate [`LpFeesCollectedData`] for all positions.
pub async fn lp_collect_all_fees(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
) -> impl IntoResponse {
    let response = state.bus.execute(Command::LpCollectAllFees).await;
    Json(response)
}

/// Request body for rebalancing an LP position to a new price range.
#[derive(Debug, Deserialize)]
pub struct LpRebalanceRequest {
    /// New lower price boundary.
    pub new_price_lower: Decimal,
    /// New upper price boundary.
    pub new_price_upper: Decimal,
    /// Slippage tolerance in basis points (default: 50).
    #[serde(default = "default_slippage")]
    pub slippage_bps: u32,
}

/// Rebalances an LP position to a new price range.
///
/// This closes the existing position and opens a new one with the same
/// liquidity but different price boundaries.
///
/// # Endpoint
/// `POST /api/v1/lp/positions/:id/rebalance`
///
/// # Path Parameters
/// - `id`: The position address to rebalance
///
/// # Request Body
/// [`LpRebalanceRequest`] with new price boundaries.
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`LpRebalancedData`] with old and new position details.
pub async fn lp_rebalance(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Path(id): Path<String>,
    Json(req): Json<LpRebalanceRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::LpRebalance {
            position_id: id,
            new_price_lower: req.new_price_lower,
            new_price_upper: req.new_price_upper,
            slippage_bps: req.slippage_bps,
        })
        .await;
    Json(response)
}

/// Request body for toggling automatic position management.
#[derive(Debug, Deserialize)]
pub struct LpAutoRequest {
    /// Whether to enable or disable the feature.
    pub enabled: bool,
    /// Optional threshold percentage for triggering the action.
    pub threshold_pct: Option<Decimal>,
}

/// Toggles automatic rebalancing for an LP position.
///
/// When enabled, the position will automatically rebalance when price
/// moves outside the configured threshold from the range center.
///
/// # Endpoint
/// `POST /api/v1/lp/positions/:id/auto-rebalance`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`LpAutoToggledData`] confirming the new setting.
pub async fn lp_auto_rebalance(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Path(id): Path<String>,
    Json(req): Json<LpAutoRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::LpAutoRebalance {
            position_id: id,
            enabled: req.enabled,
        })
        .await;
    Json(response)
}

/// Toggles automatic exit for an LP position based on IL threshold.
///
/// When enabled, the position will automatically close if impermanent
/// loss exceeds the configured threshold percentage.
///
/// # Endpoint
/// `POST /api/v1/lp/positions/:id/auto-exit`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`LpAutoToggledData`] confirming the new setting.
pub async fn lp_auto_exit(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Path(id): Path<String>,
    Json(req): Json<LpAutoRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::LpAutoExit {
            position_id: id,
            enabled: req.enabled,
            threshold_pct: req.threshold_pct,
        })
        .await;
    Json(response)
}

// ═══════════════════════════════════════════════════════════════════════════════
// Grid Handlers
// ═══════════════════════════════════════════════════════════════════════════════

/// Returns the current grid strategy status and statistics.
///
/// # Endpoint
/// `GET /api/v1/grid/status`
///
/// # Response
/// Returns [`GridStatusData`] with running state, P&L, and fill counts.
pub async fn grid_status(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::GridStatus).await;
    Json(response)
}

/// Returns all grid levels with their current order status.
///
/// # Endpoint
/// `GET /api/v1/grid/levels`
///
/// # Response
/// Returns [`GridLevelsData`] with price levels and order fill status.
pub async fn grid_levels(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::GridLevels).await;
    Json(response)
}

/// Starts the grid trading strategy.
///
/// Places initial grid orders according to the configured parameters.
///
/// # Endpoint
/// `POST /api/v1/grid/start`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`GridStateChangedData`] confirming strategy started.
pub async fn grid_start(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
) -> impl IntoResponse {
    let response = state.bus.execute(Command::GridStart).await;
    Json(response)
}

/// Stops the grid trading strategy.
///
/// Cancels all open grid orders but does not close existing positions.
///
/// # Endpoint
/// `POST /api/v1/grid/stop`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`GridStateChangedData`] confirming strategy stopped.
pub async fn grid_stop(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
) -> impl IntoResponse {
    let response = state.bus.execute(Command::GridStop).await;
    Json(response)
}

/// Request body for updating grid strategy parameters.
///
/// All fields are optional; only provided fields will be updated.
#[derive(Debug, Deserialize)]
pub struct GridUpdateRequest {
    /// New lower price boundary.
    pub lower_price: Option<Decimal>,
    /// New upper price boundary.
    pub upper_price: Option<Decimal>,
    /// New number of grid levels.
    pub grid_count: Option<u32>,
    /// New total investment amount.
    pub investment: Option<Decimal>,
}

/// Updates grid strategy parameters.
///
/// The strategy will be reconfigured with the new parameters. If running,
/// existing orders will be cancelled and new orders placed.
///
/// # Endpoint
/// `PUT /api/v1/grid`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Request Body
/// [`GridUpdateRequest`] with optional parameter updates.
///
/// # Response
/// Returns [`GridUpdatedData`] with the new configuration.
pub async fn grid_update(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Json(req): Json<GridUpdateRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::GridUpdate {
            lower_price: req.lower_price,
            upper_price: req.upper_price,
            grid_count: req.grid_count,
            investment: req.investment,
        })
        .await;
    Json(response)
}

// ═══════════════════════════════════════════════════════════════════════════════
// Arb Handlers
// ═══════════════════════════════════════════════════════════════════════════════

/// Returns the current arbitrage strategy status.
///
/// # Endpoint
/// `GET /api/v1/arb/status`
///
/// # Response
/// Returns [`ArbStatusData`] with scanning state, stats, and recent activity.
pub async fn arb_status(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::ArbStatus).await;
    Json(response)
}

/// Returns currently detected arbitrage opportunities.
///
/// # Endpoint
/// `GET /api/v1/arb/opportunities`
///
/// # Response
/// Returns [`ArbOpportunitiesData`] with profitable cross-DEX spreads.
pub async fn arb_opportunities(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::ArbGetOpportunities).await;
    Json(response)
}

/// Query parameters for arbitrage history endpoint.
#[derive(Debug, Deserialize)]
pub struct ArbHistoryParams {
    /// Maximum number of records to return (default: 50).
    #[serde(default = "default_limit")]
    pub limit: u32,
}

fn default_limit() -> u32 {
    50
}

/// Returns arbitrage execution history.
///
/// # Endpoint
/// `GET /api/v1/arb/history`
///
/// # Query Parameters
/// - `limit`: Maximum records to return (default: 50)
///
/// # Response
/// Returns [`ArbHistoryData`] with recent arb trades and their outcomes.
pub async fn arb_history(
    State(state): State<AppState>,
    Query(params): Query<ArbHistoryParams>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::ArbHistory {
            limit: params.limit,
        })
        .await;
    Json(response)
}

/// Starts the arbitrage scanning strategy.
///
/// Begins monitoring configured DEXs for price discrepancies.
///
/// # Endpoint
/// `POST /api/v1/arb/start`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`ArbStateChangedData`] confirming scanning started.
pub async fn arb_start(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
) -> impl IntoResponse {
    let response = state.bus.execute(Command::ArbStart).await;
    Json(response)
}

/// Stops the arbitrage scanning strategy.
///
/// # Endpoint
/// `POST /api/v1/arb/stop`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`ArbStateChangedData`] confirming scanning stopped.
pub async fn arb_stop(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
) -> impl IntoResponse {
    let response = state.bus.execute(Command::ArbStop).await;
    Json(response)
}

// ═══════════════════════════════════════════════════════════════════════════════
// Strategy Handlers
// ═══════════════════════════════════════════════════════════════════════════════

/// Request body for starting or stopping a strategy by name.
#[derive(Debug, Deserialize)]
pub struct StrategyRequest {
    /// Strategy name: "grid", "arb", "lp", or "dca".
    pub strategy: String,
}

/// Starts a strategy by name.
///
/// # Endpoint
/// `POST /api/v1/strategies/start`
///
/// # Request Body
/// [`StrategyRequest`] with strategy name.
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`StrategyChangedData`] confirming the strategy started.
pub async fn strategy_start(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Json(req): Json<StrategyRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::StartStrategy {
            strategy: req.strategy,
        })
        .await;
    Json(response)
}

/// Stops a strategy by name.
///
/// # Endpoint
/// `POST /api/v1/strategies/stop`
///
/// # Request Body
/// [`StrategyRequest`] with strategy name.
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`StrategyChangedData`] confirming the strategy stopped.
pub async fn strategy_stop(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Json(req): Json<StrategyRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::StopStrategy {
            strategy: req.strategy,
        })
        .await;
    Json(response)
}

// ═══════════════════════════════════════════════════════════════════════════════
// Risk Handlers
// ═══════════════════════════════════════════════════════════════════════════════

/// Returns the current risk management status.
///
/// # Endpoint
/// `GET /api/v1/risk/status`
///
/// # Response
/// Returns [`RiskStatusData`] with limits, current usage, and circuit breaker state.
pub async fn risk_status(State(state): State<AppState>) -> impl IntoResponse {
    let response = state.bus.execute(Command::GetRiskStatus).await;
    Json(response)
}

/// Resets daily risk counters (daily loss, trade count, etc.).
///
/// # Endpoint
/// `POST /api/v1/risk/reset-counters`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns confirmation that counters were reset.
pub async fn risk_reset_counters(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
) -> impl IntoResponse {
    let response = state.bus.execute(Command::ResetRiskCounters).await;
    Json(response)
}

/// Request body for manually triggering the circuit breaker.
#[derive(Debug, Deserialize)]
pub struct CircuitBreakerRequest {
    /// Reason for triggering the circuit breaker.
    pub reason: String,
}

/// Manually triggers the circuit breaker to halt all trading.
///
/// Use this for emergency stops. All strategies will be paused until
/// the circuit breaker is reset.
///
/// # Endpoint
/// `POST /api/v1/risk/circuit-breaker/trigger`
///
/// # Request Body
/// [`CircuitBreakerRequest`] with reason for the halt.
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`CircuitBreakerData`] confirming the breaker was triggered.
pub async fn risk_trigger_circuit_breaker(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Json(req): Json<CircuitBreakerRequest>,
) -> impl IntoResponse {
    let response = state
        .bus
        .execute(Command::TriggerCircuitBreaker { reason: req.reason })
        .await;
    Json(response)
}

/// Resets the circuit breaker to allow trading to resume.
///
/// # Endpoint
/// `POST /api/v1/risk/circuit-breaker/reset`
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`CircuitBreakerData`] confirming the breaker was reset.
pub async fn risk_reset_circuit_breaker(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
) -> impl IntoResponse {
    let response = state.bus.execute(Command::ResetCircuitBreaker).await;
    Json(response)
}

// ═══════════════════════════════════════════════════════════════════════════════
// Command Handler (generic)
// ═══════════════════════════════════════════════════════════════════════════════

/// Executes any command from the unified command bus.
///
/// This is a generic endpoint that accepts any [`Command`] variant. Prefer
/// using the specific endpoints above for better API discoverability.
///
/// # Endpoint
/// `POST /api/v1/command`
///
/// # Request Body
/// Any [`Command`] variant serialized as JSON.
///
/// # Authentication
/// Requires valid JWT token.
///
/// # Response
/// Returns [`CommandResponse`] with the command result.
pub async fn execute_command(
    State(state): State<AppState>,
    _user: AuthenticatedUser,
    Json(command): Json<Command>,
) -> impl IntoResponse {
    debug!(command = ?command, "executing command via REST");
    let response = state.bus.execute(command).await;
    Json(response)
}

// ═══════════════════════════════════════════════════════════════════════════════
// Health Check
// ═══════════════════════════════════════════════════════════════════════════════

/// Simple health check endpoint for load balancers and monitoring.
///
/// # Endpoint
/// `GET /health`
///
/// # Response
/// Returns HTTP 200 with `{"status": "ok"}` if the server is running.
pub async fn health_check() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({"status": "ok"})))
}
