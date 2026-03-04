//! Axum router configuration.
//!
//! Creates the router with all REST endpoints and WebSocket support.

use axum::{
    Router,
    extract::Extension,
    routing::{delete, get, post, put},
};
use tower_http::{
    cors::{Any, CorsLayer},
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};
use tracing::info_span;

use crate::AppState;
use crate::handlers;
use crate::ws::ws_handler;

/// Create the Axum router with all routes.
pub fn create_router(state: AppState, cors_enabled: bool) -> Router {
    let api_routes = Router::new()
        // Status
        .route("/status", get(handlers::status))
        .route("/portfolio", get(handlers::portfolio))
        // LP
        .route("/lp/status", get(handlers::lp_status))
        .route("/lp/positions", get(handlers::lp_positions))
        .route("/lp/positions", post(handlers::lp_open))
        .route("/lp/positions/{id}", get(handlers::lp_position))
        .route("/lp/positions/{id}", delete(handlers::lp_close))
        .route(
            "/lp/positions/{id}/collect",
            post(handlers::lp_collect_fees),
        )
        .route("/lp/positions/{id}/rebalance", post(handlers::lp_rebalance))
        .route(
            "/lp/positions/{id}/auto-rebalance",
            post(handlers::lp_auto_rebalance),
        )
        .route("/lp/positions/{id}/auto-exit", post(handlers::lp_auto_exit))
        .route("/lp/collect-all", post(handlers::lp_collect_all_fees))
        .route("/lp/pools", get(handlers::lp_pools))
        // Grid
        .route("/grid/status", get(handlers::grid_status))
        .route("/grid/levels", get(handlers::grid_levels))
        .route("/grid/start", post(handlers::grid_start))
        .route("/grid/stop", post(handlers::grid_stop))
        .route("/grid", put(handlers::grid_update))
        // Arb
        .route("/arb/status", get(handlers::arb_status))
        .route("/arb/opportunities", get(handlers::arb_opportunities))
        .route("/arb/history", get(handlers::arb_history))
        .route("/arb/start", post(handlers::arb_start))
        .route("/arb/stop", post(handlers::arb_stop))
        // Strategies
        .route("/strategies/start", post(handlers::strategy_start))
        .route("/strategies/stop", post(handlers::strategy_stop))
        // Risk
        .route("/risk/status", get(handlers::risk_status))
        .route("/risk/reset-counters", post(handlers::risk_reset_counters))
        .route(
            "/risk/circuit-breaker/trigger",
            post(handlers::risk_trigger_circuit_breaker),
        )
        .route(
            "/risk/circuit-breaker/reset",
            post(handlers::risk_reset_circuit_breaker),
        )
        // Generic command endpoint
        .route("/command", post(handlers::execute_command))
        // Add auth config as extension for the AuthenticatedUser extractor
        .layer(Extension(state.auth.clone()));

    let mut router = Router::new()
        .route("/health", get(handlers::health_check))
        .route("/ws", get(ws_handler))
        .nest("/api/v1", api_routes)
        .with_state(state)
        // Request ID propagation
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        // Tracing
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &axum::http::Request<_>| {
                let request_id = request
                    .headers()
                    .get("x-request-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("unknown");

                info_span!(
                    "http_request",
                    method = %request.method(),
                    uri = %request.uri(),
                    request_id = %request_id,
                )
            }),
        );

    // Add CORS if enabled
    if cors_enabled {
        let cors = CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any);
        router = router.layer(cors);
    }

    router
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AuthConfig;
    use async_trait::async_trait;
    use flowpilot_api::{Command, CommandBus, CommandResponse};

    struct MockBus;

    #[async_trait]
    impl CommandBus for MockBus {
        async fn execute(&self, _command: Command) -> CommandResponse {
            CommandResponse::success_message("OK")
        }
    }

    #[test]
    fn test_create_router() {
        let auth = AuthConfig {
            secret: "test".into(),
            expiry_secs: 3600,
        };
        let broadcast = crate::BroadcastHub::new(16);
        let state = AppState {
            bus: std::sync::Arc::new(MockBus),
            broadcast,
            auth,
            started_at: std::time::Instant::now(),
        };

        let _router = create_router(state, true);
        // Router created successfully
    }
}
