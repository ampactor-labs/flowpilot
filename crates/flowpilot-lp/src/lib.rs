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

#![allow(missing_docs)]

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

pub use billing::{SubscriptionManager, SubscriptionTier, UsageRecord, UsageTracker, UsageType};

pub use il::{
    ConcentratedPosition, ILError, ILResult, calculate_amounts_from_liquidity,
    calculate_hodl_value, calculate_impermanent_loss, calculate_liquidity,
    calculate_position_value, calculate_v2_impermanent_loss, create_position, decimal_sqrt,
    is_in_range,
};

pub use rebalance::{
    AsymmetricStrategy, CenteredStrategy, HoldStrategy, MAX_TICK, MIN_TICK, PriceRange,
    RebalanceAction, RebalanceContext, RebalanceError, RebalanceExecutor, RebalanceExecutorConfig,
    RebalanceOutcome, RebalancePlan, RebalanceResult, RebalanceStrategy, create_strategy,
    offset_tick, price_to_tick, tick_spacing_for_fee, tick_to_price, ticks_in_range,
};

pub use orca::{OrcaClient, OrcaError, OrcaResult, PositionReader};

pub use types::{ILMetrics, LPPosition, PoolInfo, PortfolioSummary, PositionStatus, Protocol};

pub use db::{DbPositionStatus, PositionDb, PositionRecord};

pub use alerts::{
    AlertState,
    // Auto-exit types
    AutoExitConfig,
    AutoExitDecision,
    AutoExitError,
    AutoExitReason,
    AutoExitResult,
    AutoExitState,
    ILAlert,
    ILAlertConfig,
    ILAlertMonitor,
    ILAlertType,
    ILAutoExitMonitor,
    PendingAutoExit,
    RebalanceNotification,
    RebalanceReason,
    RebalanceStatus,
    format_il_alert_message,
    format_portfolio_summary,
    format_rebalance_notification,
    format_rebalance_preview,
};

pub use raydium::{
    PoolState as RaydiumPoolState, Position as RaydiumPosition, RAYDIUM_CLMM_PROGRAM_ID,
    RaydiumClient,
};

pub use monitor::{MonitorConfig, MonitorEvent, PositionMonitor, spawn_monitor};

pub use protocol::{
    ClosePositionParams, CollectFeesParams, DecreaseLiquidityParams, IncreaseLiquidityParams,
    LPProtocol, MultiProtocolClient, OpenPositionParams, PositionTransactionResult,
};

pub use telegram::{
    // Action command types and formatters
    AutoState,
    CloseSuccessParams,
    LpCommand,
    OpenPositionArgs,
    // Parameter structs for action formatters
    OpenSuccessParams,
    RebalanceSuccessParams,
    format_action_error,
    format_auto_exit_executed_notification,
    format_auto_exit_pending_notification,
    // Auto-exit command formatters
    format_auto_exit_reason,
    format_auto_toggle,
    format_close_success,
    format_collect_all_success,
    format_collect_success,
    format_exit_confirm_success,
    format_exit_not_found,
    format_exit_reject_success,
    format_invalid_command,
    format_lp_help,
    format_lp_pools,
    format_lp_position,
    format_lp_status,
    format_missing_auto_state,
    format_missing_exit_position_id,
    format_missing_position_id,
    format_open_confirmation,
    format_open_success,
    format_pending_auto_exits,
    format_position_line,
    format_position_not_found,
    format_rebalance_success,
    parse_auto_state,
    parse_lp_command,
    parse_open_args,
};
