//! Liquidity provider (LP) management for flowpilot.
//!
//! This crate manages concentrated liquidity positions on Solana DEXs (Orca Whirlpools,
//! Raydium CLMM). It tracks impermanent loss, monitors positions, handles automatic
//! rebalancing, and provides Telegram commands for LP portfolio management.
//!
//! # Main Types
//!
//! - [`LPPosition`](types::LPPosition): A tracked LP position with current metrics
//! - [`ILMetrics`](types::ILMetrics): Impermanent loss calculations for a position
//! - [`PositionMonitor`](monitor::PositionMonitor): Background position monitoring
//! - [`RebalanceStrategy`](rebalance::RebalanceStrategy): Rebalancing decision logic
//! - [`MultiProtocolClient`](protocol::MultiProtocolClient): Unified interface for Orca/Raydium
//! - [`ILAutoExitMonitor`](alerts::ILAutoExitMonitor): Automatic position exit on IL threshold
//!
//! # CLI Commands
//!
//! The `flowpilot lp` subcommand exposes:
//! - `lp status` - Portfolio overview with total value and IL
//! - `lp position <id>` - Detailed position info
//! - `lp pools` - List tracked pools
//! - `lp positions` - List all positions
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_lp::{calculate_impermanent_loss, ConcentratedPosition};
//! use rust_decimal_macros::dec;
//!
//! let position = ConcentratedPosition { /* ... */ };
//! let il = calculate_impermanent_loss(&position, current_price)?;
//! ```

pub mod alerts;
pub mod billing;
pub mod db;
pub mod il;
pub mod monitor;
pub mod orca;
pub mod protocol;
pub mod raydium;
pub mod rebalance;
pub mod telegram;
pub mod types;

pub use billing::{
    SubscriptionManager, SubscriptionTier, UsageRecord, UsageTracker, UsageType,
};

pub use il::{
    calculate_amounts_from_liquidity, calculate_hodl_value, calculate_impermanent_loss,
    calculate_liquidity, calculate_position_value, calculate_v2_impermanent_loss, create_position,
    decimal_sqrt, is_in_range, ConcentratedPosition, ILError, ILResult,
};

pub use rebalance::{
    offset_tick, price_to_tick, tick_spacing_for_fee, tick_to_price, ticks_in_range,
    AsymmetricStrategy, CenteredStrategy, HoldStrategy,
    RebalanceAction, RebalanceContext, RebalanceStrategy,
    create_strategy, MAX_TICK, MIN_TICK,
    PriceRange, RebalanceError, RebalanceExecutor, RebalanceExecutorConfig,
    RebalanceOutcome, RebalancePlan, RebalanceResult,
};

pub use orca::{OrcaClient, OrcaError, OrcaResult, PositionReader};

pub use types::{ILMetrics, LPPosition, PoolInfo, PortfolioSummary, PositionStatus, Protocol};

pub use db::{DbPositionStatus, PositionDb, PositionRecord};

pub use alerts::{
    format_il_alert_message, format_portfolio_summary, format_rebalance_notification,
    format_rebalance_preview, AlertState, ILAlert, ILAlertConfig, ILAlertMonitor, ILAlertType,
    RebalanceNotification, RebalanceReason, RebalanceStatus,
    // Auto-exit types
    AutoExitConfig, AutoExitDecision, AutoExitError, AutoExitReason, AutoExitResult,
    AutoExitState, ILAutoExitMonitor, PendingAutoExit,
};

pub use raydium::{
    PoolState as RaydiumPoolState, Position as RaydiumPosition, RaydiumClient,
    RAYDIUM_CLMM_PROGRAM_ID,
};

pub use monitor::{MonitorConfig, MonitorEvent, PositionMonitor, spawn_monitor};

pub use protocol::{
    ClosePositionParams, CollectFeesParams, DecreaseLiquidityParams, IncreaseLiquidityParams,
    LPProtocol, MultiProtocolClient, OpenPositionParams, PositionTransactionResult,
};

pub use telegram::{
    format_invalid_command, format_lp_help, format_lp_pools, format_lp_position, format_lp_status,
    format_position_line, format_position_not_found, parse_lp_command, LpCommand,
    // Action command types and formatters
    AutoState, OpenPositionArgs, parse_auto_state, parse_open_args,
    format_action_error, format_auto_toggle, format_close_success, format_collect_all_success,
    format_collect_success, format_missing_auto_state, format_missing_position_id,
    format_open_confirmation, format_open_success, format_rebalance_success,
    // Parameter structs for action formatters
    OpenSuccessParams, CloseSuccessParams, RebalanceSuccessParams,
};
