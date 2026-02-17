//! Unified API layer for flowpilot.
//!
//! This crate provides a CommandBus pattern that allows CLI, Telegram, and Web interfaces
//! to execute the same commands through a unified API. All commands are defined in the
//! [`commands`] module, and handlers for each domain are in the [`handlers`] module.
//!
//! # Architecture
//!
//! ```text
//!                  ┌─────────┐
//!                  │   CLI   │
//!                  └────┬────┘
//!                       │
//! ┌──────────┐    ┌─────▼─────┐    ┌───────────┐
//! │ Telegram │───►│ CommandBus│◄───│    Web    │
//! └──────────┘    └─────┬─────┘    └───────────┘
//!                       │
//!        ┌──────────────┼──────────────┐
//!        ▼              ▼              ▼
//!   ┌─────────┐   ┌─────────┐   ┌─────────┐
//!   │   LP    │   │  Grid   │   │   Arb   │
//!   │ Handler │   │ Handler │   │ Handler │
//!   └────┬────┘   └────┬────┘   └────┬────┘
//!        │             │             │
//!        ▼             ▼             ▼
//!   flowpilot-lp  flowpilot-grid  flowpilot-arb
//! ```
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_api::{Command, CommandBus, FlowpilotCommandBus};
//!
//! // Create handlers (connected to actual implementations)
//! let bus = FlowpilotCommandBus::new(lp, grid, arb, risk, status);
//!
//! // Execute a command from any interface
//! let response = bus.execute(Command::LpStatus).await;
//! println!("{}", response.message);
//! ```
//!
//! # Command Categories
//!
//! - **Status**: System status, portfolio summary
//! - **LP**: Liquidity provider position management (open, close, rebalance, fees)
//! - **Grid**: Grid trading strategy control (start, stop, update parameters)
//! - **Arb**: Arbitrage strategy control (start, stop, view opportunities)
//! - **Risk**: Risk management (status, circuit breaker, reset counters)

#![allow(missing_docs)]

pub mod bus;
pub mod commands;
pub mod error;
pub mod handlers;
pub mod responses;

// Re-export main types at crate root
pub use bus::{CommandBus, FlowpilotCommandBus, HandlerContext};
pub use commands::Command;
pub use error::{ApiError, ApiResult};
pub use responses::{CommandResponse, ResponseData};

// Re-export handler traits for implementors
pub use handlers::{ArbHandler, GridHandler, LpHandler, RiskHandler, StatusHandler};

// Re-export live handler implementations
pub use handlers::{
    ArbHandlerState, ArbTradeRecord, GridHandlerState, LiveArbHandler, LiveGridHandler,
    LiveLpHandler, LiveRiskHandler, LiveStatusHandler, LpState, RiskHandlerState,
    SimpleRiskHandler, StrategyInfo,
};

// Re-export response data types
pub use responses::{
    ArbHistoryData, ArbOpportunitiesData, ArbOpportunityData, ArbStateChangedData, ArbStatusData,
    ArbTradeData, BalanceData, CircuitBreakerData, GridLevelData, GridLevelsData,
    GridStateChangedData, GridStatusData, GridUpdatedData, LpAutoToggledData, LpClosedData,
    LpFeesCollectedData, LpOpenedData, LpPoolData, LpPoolsData, LpPositionData, LpPositionSummary,
    LpPositionsData, LpRebalancedData, LpStatusData, PortfolioSummaryData, RiskPositionData,
    RiskStatusData, StrategyChangedData, StrategyStatusData, SystemStatusData,
};

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_command_serialization_roundtrip() {
        let cmd = Command::LpOpen {
            pool_address: "pool123".into(),
            amount_a: dec!(10),
            amount_b: dec!(1500),
            price_lower: dec!(100),
            price_upper: dec!(200),
            slippage_bps: 50,
        };

        let json = serde_json::to_string(&cmd).unwrap();
        let parsed: Command = serde_json::from_str(&json).unwrap();

        match parsed {
            Command::LpOpen { pool_address, .. } => assert_eq!(pool_address, "pool123"),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn test_response_serialization() {
        let resp = CommandResponse::success(
            "OK",
            ResponseData::LpStatus(LpStatusData {
                total_value_usd: dec!(1000),
                total_fees_earned: dec!(50),
                total_il: dec!(-20),
                total_il_pct: dec!(-2),
                position_count: 2,
                in_range_count: 1,
                out_of_range_count: 1,
            }),
        );

        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("success"));
        assert!(json.contains("lp_status"));
    }

    #[test]
    fn test_error_response() {
        let resp = CommandResponse::error("Failed", "Position not found");
        assert!(!resp.success);
        assert_eq!(resp.error, Some("Position not found".into()));
    }
}
