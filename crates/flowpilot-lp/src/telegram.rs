//! Telegram commands for LP position management.
//!
//! Provides command handlers for:
//! - `/lp status` - Portfolio overview with all positions
//! - `/lp position <id>` - Detailed view of a single position
//! - `/lp pools` - List of tracked pools with current prices
//! - `/lp open <pool> <lower> <upper> <amount>` - Open a new position
//! - `/lp close <position_id>` - Close position and collect fees
//! - `/lp collect <position_id>` - Collect fees only
//! - `/lp rebalance <position_id>` - Manual rebalance
//! - `/lp auto on|off` - Toggle auto-rebalancing
//! - `/lp exit confirm|reject <position_id>` - Handle auto-exit confirmations

use rust_decimal::Decimal;
use std::str::FromStr;

use crate::alerts::format_portfolio_summary;
use crate::types::{ILMetrics, LPPosition, PoolInfo, PositionStatus, Protocol};

/// Format LP status command output.
/// Shows a portfolio overview with all active positions.
pub fn format_lp_status(positions: &[(LPPosition, PoolInfo, ILMetrics)]) -> String {
    if positions.is_empty() {
        return "No active LP positions found.".to_string();
    }

    // Use the existing portfolio summary formatter
    format_portfolio_summary(positions)
}

/// Format LP position command output.
/// Shows detailed information about a single position.
pub fn format_lp_position(position: &LPPosition, pool: &PoolInfo, metrics: &ILMetrics) -> String {
    let status_emoji = match position.status {
        PositionStatus::Active => "Active",
        PositionStatus::OutOfRange => "OUT OF RANGE",
        PositionStatus::Closed => "Closed",
        PositionStatus::Rebalancing => "Rebalancing",
        PositionStatus::Pending => "Pending",
    };

    let protocol = match pool.protocol {
        Protocol::Orca => "Orca Whirlpool",
        Protocol::Raydium => "Raydium CLMM",
    };

    let range_width_pct = position.range_width_pct();
    let il_pct = metrics.il_ratio * Decimal::ONE_HUNDRED;

    // Calculate distance to range bounds
    let price = pool.current_price;
    let distance_to_lower = if position.price_lower > Decimal::ZERO {
        (price - position.price_lower) / position.price_lower * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };
    let distance_to_upper = if position.price_upper > Decimal::ZERO {
        (position.price_upper - price) / price * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };

    let fee_rate_pct = Decimal::new(pool.fee_rate_bps as i64, 4) * Decimal::ONE_HUNDRED;

    format!(
        "Position Details\n\
         \n\
         Pool: {pair} ({protocol})\n\
         Status: {status}\n\
         Position ID: {pos_id}\n\
         \n\
         Price Range:\n\
           Lower: {price_lower:.6}\n\
           Current: {current_price:.6}\n\
           Upper: {price_upper:.6}\n\
           Width: {range_width:.1}%\n\
         \n\
         Distance to Bounds:\n\
           To Lower: {dist_lower:.1}%\n\
           To Upper: {dist_upper:.1}%\n\
         \n\
         Liquidity:\n\
           Token A: {token_a_amt:.6} {token_a}\n\
           Token B: {token_b_amt:.6} {token_b}\n\
         \n\
         Fees (unclaimed):\n\
           Token A: {fees_a:.6} {token_a}\n\
           Token B: {fees_b:.6} {token_b}\n\
         \n\
         Performance:\n\
           LP Value: {lp_value:.4}\n\
           HODL Value: {hodl_value:.4}\n\
           IL: {il_pct:.2}%\n\
           Fees Earned: {fees_earned:.4}\n\
           Net P&L: {net_pnl:.4} ({net_pnl_pct:.2}%)\n\
         \n\
         Pool Info:\n\
           Fee Tier: {fee_rate:.2}%\n\
           Tick Spacing: {tick_spacing}\n\
           Pool: {pool_addr}",
        pair = pool.pair_name(),
        protocol = protocol,
        status = status_emoji,
        pos_id = truncate_address(&position.id),
        price_lower = position.price_lower,
        current_price = pool.current_price,
        price_upper = position.price_upper,
        range_width = range_width_pct,
        dist_lower = distance_to_lower,
        dist_upper = distance_to_upper,
        token_a_amt = position.token_a_amount,
        token_a = pool.token_a_symbol,
        token_b_amt = position.token_b_amount,
        token_b = pool.token_b_symbol,
        fees_a = position.fees_a_unclaimed,
        fees_b = position.fees_b_unclaimed,
        lp_value = metrics.lp_value,
        hodl_value = metrics.hodl_value,
        il_pct = il_pct,
        fees_earned = metrics.fees_earned,
        net_pnl = metrics.net_pnl,
        net_pnl_pct = metrics.net_pnl_pct,
        fee_rate = fee_rate_pct,
        tick_spacing = pool.tick_spacing,
        pool_addr = truncate_address(&pool.address),
    )
}

/// Format LP pools command output.
/// Shows list of tracked pools with current prices and fee tiers.
pub fn format_lp_pools(pools: &[PoolInfo]) -> String {
    if pools.is_empty() {
        return "No pools being tracked.".to_string();
    }

    let mut lines = vec!["Tracked LP Pools".to_string(), String::new()];

    for pool in pools {
        let protocol = match pool.protocol {
            Protocol::Orca => "Orca",
            Protocol::Raydium => "Raydium",
        };
        let fee_rate_pct = Decimal::new(pool.fee_rate_bps as i64, 4) * Decimal::ONE_HUNDRED;

        let tvl_str = match &pool.tvl_usd {
            Some(tvl) => format!("${:.0}", tvl),
            None => "N/A".to_string(),
        };

        let vol_str = match &pool.volume_24h_usd {
            Some(vol) => format!("${:.0}", vol),
            None => "N/A".to_string(),
        };

        lines.push(format!(
            "{pair} ({protocol})\n\
             Price: {price:.6} | Fee: {fee:.2}%\n\
             TVL: {tvl} | 24h Vol: {vol}\n\
             Address: {addr}\n",
            pair = pool.pair_name(),
            protocol = protocol,
            price = pool.current_price,
            fee = fee_rate_pct,
            tvl = tvl_str,
            vol = vol_str,
            addr = truncate_address(&pool.address),
        ));
    }

    lines.join("\n")
}

/// Format a single position as a summary line for list views.
pub fn format_position_line(position: &LPPosition, pool: &PoolInfo, metrics: &ILMetrics) -> String {
    let status = match position.status {
        PositionStatus::Active => "",
        PositionStatus::OutOfRange => " [OOR]",
        PositionStatus::Closed => " [CLOSED]",
        PositionStatus::Rebalancing => " [REBAL]",
        PositionStatus::Pending => " [PENDING]",
    };

    let il_pct = metrics.il_ratio * Decimal::ONE_HUNDRED;

    format!(
        "{pair}: IL {il:.2}% | Net {net:.2}%{status}",
        pair = pool.pair_name(),
        il = il_pct,
        net = metrics.net_pnl_pct,
        status = status,
    )
}

/// Truncate an address for display (show first 6 and last 4 chars).
fn truncate_address(addr: &str) -> String {
    if addr.len() <= 14 {
        addr.to_string()
    } else {
        format!("{}...{}", &addr[..6], &addr[addr.len() - 4..])
    }
}

/// Parse LP command arguments.
/// Returns the parsed command with its arguments.
pub fn parse_lp_command(input: &str) -> (LpCommand, Option<String>) {
    let parts: Vec<&str> = input.split_whitespace().collect();

    match parts.as_slice() {
        [] | ["status"] => (LpCommand::Status, None),
        ["position", id] => (LpCommand::Position, Some(id.to_string())),
        ["position"] => (LpCommand::Position, None),
        ["pools"] => (LpCommand::Pools, None),
        ["help"] => (LpCommand::Help, None),
        ["open", ..] => (LpCommand::Open, Some(parts[1..].join(" "))),
        ["close", id] => (LpCommand::Close, Some(id.to_string())),
        ["close"] => (LpCommand::Close, None),
        ["collect", id] => (LpCommand::Collect, Some(id.to_string())),
        ["collect"] => (LpCommand::Collect, None),
        ["rebalance", id] => (LpCommand::Rebalance, Some(id.to_string())),
        ["rebalance"] => (LpCommand::Rebalance, None),
        ["auto", state] => (LpCommand::Auto, Some(state.to_string())),
        ["auto"] => (LpCommand::Auto, None),
        ["exit", "confirm", id] => (LpCommand::ExitConfirm, Some(id.to_string())),
        ["exit", "reject", id] => (LpCommand::ExitReject, Some(id.to_string())),
        ["exit", "confirm"] => (LpCommand::ExitConfirm, None),
        ["exit", "reject"] => (LpCommand::ExitReject, None),
        ["exit", "pending"] => (LpCommand::ExitPending, None),
        ["exit"] => (LpCommand::ExitPending, None),
        _ => (LpCommand::Unknown, None),
    }
}

/// LP subcommand types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LpCommand {
    /// Show portfolio status overview.
    Status,
    /// Show details for a specific position.
    Position,
    /// List tracked pools.
    Pools,
    /// Show help for LP commands.
    Help,
    /// Open a new position.
    Open,
    /// Close a position and collect fees.
    Close,
    /// Collect fees from a position.
    Collect,
    /// Manually rebalance a position.
    Rebalance,
    /// Toggle auto-rebalancing.
    Auto,
    /// Confirm a pending auto-exit.
    ExitConfirm,
    /// Reject a pending auto-exit.
    ExitReject,
    /// Show pending auto-exit confirmations.
    ExitPending,
    /// Unknown command.
    Unknown,
}

/// Parsed arguments for the open position command.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenPositionArgs {
    /// Pool address or symbol (e.g., "SOL/USDC" or pool pubkey).
    pub pool: String,
    /// Lower price boundary.
    pub lower_price: Decimal,
    /// Upper price boundary.
    pub upper_price: Decimal,
    /// Amount to deposit (in token A).
    pub amount: Decimal,
}

/// Auto-rebalancing state toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoState {
    On,
    Off,
}

/// Parameters for formatting open position success message.
#[derive(Debug, Clone)]
pub struct OpenSuccessParams<'a> {
    pub pool_name: &'a str,
    pub position_id: &'a str,
    pub lower_price: Decimal,
    pub upper_price: Decimal,
    pub token_a_amount: Decimal,
    pub token_b_amount: Decimal,
    pub token_a_symbol: &'a str,
    pub token_b_symbol: &'a str,
    pub tx_signature: &'a str,
}

/// Parameters for formatting close position success message.
#[derive(Debug, Clone)]
pub struct CloseSuccessParams<'a> {
    pub pool_name: &'a str,
    pub position_id: &'a str,
    pub token_a_received: Decimal,
    pub token_b_received: Decimal,
    pub fees_a_collected: Decimal,
    pub fees_b_collected: Decimal,
    pub token_a_symbol: &'a str,
    pub token_b_symbol: &'a str,
    pub tx_signature: &'a str,
}

/// Parameters for formatting rebalance success message.
#[derive(Debug, Clone)]
pub struct RebalanceSuccessParams<'a> {
    pub pool_name: &'a str,
    pub old_position_id: &'a str,
    pub new_position_id: &'a str,
    pub old_lower: Decimal,
    pub old_upper: Decimal,
    pub new_lower: Decimal,
    pub new_upper: Decimal,
    pub tx_signature: &'a str,
}

/// Parse the open command arguments.
/// Format: `/lp open <pool> <lower_price> <upper_price> <amount>`
pub fn parse_open_args(args: &str) -> Result<OpenPositionArgs, String> {
    let parts: Vec<&str> = args.split_whitespace().collect();
    if parts.len() < 4 {
        return Err("Usage: /lp open <pool> <lower_price> <upper_price> <amount>".to_string());
    }

    let pool = parts[0].to_string();

    let lower_price =
        Decimal::from_str(parts[1]).map_err(|_| format!("Invalid lower price: {}", parts[1]))?;

    let upper_price =
        Decimal::from_str(parts[2]).map_err(|_| format!("Invalid upper price: {}", parts[2]))?;

    let amount =
        Decimal::from_str(parts[3]).map_err(|_| format!("Invalid amount: {}", parts[3]))?;

    // Validate price range
    if lower_price >= upper_price {
        return Err("Lower price must be less than upper price".to_string());
    }

    if lower_price <= Decimal::ZERO {
        return Err("Lower price must be positive".to_string());
    }

    if amount <= Decimal::ZERO {
        return Err("Amount must be positive".to_string());
    }

    Ok(OpenPositionArgs {
        pool,
        lower_price,
        upper_price,
        amount,
    })
}

/// Parse the auto command state argument.
pub fn parse_auto_state(arg: &str) -> Result<AutoState, String> {
    match arg.to_lowercase().as_str() {
        "on" | "true" | "1" | "enable" | "enabled" => Ok(AutoState::On),
        "off" | "false" | "0" | "disable" | "disabled" => Ok(AutoState::Off),
        _ => Err(format!("Invalid auto state: '{}'. Use 'on' or 'off'.", arg)),
    }
}

/// Format help text for LP commands.
pub fn format_lp_help() -> String {
    "LP Commands:\n\
     \n\
     Read Operations:\n\
     /lp status        - Portfolio overview with all positions\n\
     /lp position <id> - Detailed view of a specific position\n\
     /lp pools         - List of tracked pools with prices\n\
     \n\
     Action Commands:\n\
     /lp open <pool> <lower> <upper> <amount>\n\
                       - Open new CLMM position\n\
     /lp close <id>    - Close position and collect fees\n\
     /lp collect <id>  - Collect fees only (or 'all')\n\
     /lp rebalance <id> - Manual rebalance trigger\n\
     /lp auto on|off   - Toggle auto-rebalancing\n\
     \n\
     Auto-Exit Commands:\n\
     /lp exit          - Show pending auto-exit confirmations\n\
     /lp exit confirm <id> - Confirm and execute auto-exit\n\
     /lp exit reject <id>  - Reject pending auto-exit\n\
     \n\
     /lp help          - Show this help message\n\
     \n\
     Position IDs can be found in the status output or on-chain."
        .to_string()
}

/// Format error message for position not found.
pub fn format_position_not_found(position_id: &str) -> String {
    format!(
        "Position not found: {}\n\n\
         Use /lp status to see all active positions.",
        truncate_address(position_id)
    )
}

/// Format error message for invalid command.
pub fn format_invalid_command(input: &str) -> String {
    format!(
        "Unknown LP command: {}\n\n\
         Use /lp help for available commands.",
        input
    )
}

// ============================================================================
// Action command formatters
// ============================================================================

/// Format success message for open position command.
pub fn format_open_success(params: &OpenSuccessParams<'_>) -> String {
    format!(
        "Position Opened Successfully\n\
         \n\
         Pool: {pool}\n\
         Position: {pos_id}\n\
         \n\
         Price Range:\n\
           Lower: {lower:.6}\n\
           Upper: {upper:.6}\n\
         \n\
         Deposited:\n\
           {amt_a:.6} {sym_a}\n\
           {amt_b:.6} {sym_b}\n\
         \n\
         Transaction: {tx}",
        pool = params.pool_name,
        pos_id = truncate_address(params.position_id),
        lower = params.lower_price,
        upper = params.upper_price,
        amt_a = params.token_a_amount,
        sym_a = params.token_a_symbol,
        amt_b = params.token_b_amount,
        sym_b = params.token_b_symbol,
        tx = truncate_address(params.tx_signature),
    )
}

/// Format confirmation prompt for open position command.
pub fn format_open_confirmation(
    pool_name: &str,
    lower_price: Decimal,
    upper_price: Decimal,
    estimated_token_a: Decimal,
    estimated_token_b: Decimal,
    token_a_symbol: &str,
    token_b_symbol: &str,
) -> String {
    let range_width = if lower_price > Decimal::ZERO {
        (upper_price - lower_price) / lower_price * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };

    format!(
        "Open Position Confirmation\n\
         \n\
         Pool: {pool}\n\
         \n\
         Price Range:\n\
           Lower: {lower:.6}\n\
           Upper: {upper:.6}\n\
           Width: {width:.1}%\n\
         \n\
         Estimated Deposit:\n\
           {amt_a:.6} {sym_a}\n\
           {amt_b:.6} {sym_b}\n\
         \n\
         Reply 'confirm' to proceed or 'cancel' to abort.",
        pool = pool_name,
        lower = lower_price,
        upper = upper_price,
        width = range_width,
        amt_a = estimated_token_a,
        sym_a = token_a_symbol,
        amt_b = estimated_token_b,
        sym_b = token_b_symbol,
    )
}

/// Format success message for close position command.
pub fn format_close_success(params: &CloseSuccessParams<'_>) -> String {
    format!(
        "Position Closed Successfully\n\
         \n\
         Pool: {pool}\n\
         Position: {pos_id}\n\
         \n\
         Withdrawn:\n\
           {amt_a:.6} {sym_a}\n\
           {amt_b:.6} {sym_b}\n\
         \n\
         Fees Collected:\n\
           {fee_a:.6} {sym_a}\n\
           {fee_b:.6} {sym_b}\n\
         \n\
         Transaction: {tx}",
        pool = params.pool_name,
        pos_id = truncate_address(params.position_id),
        amt_a = params.token_a_received,
        sym_a = params.token_a_symbol,
        amt_b = params.token_b_received,
        sym_b = params.token_b_symbol,
        fee_a = params.fees_a_collected,
        fee_b = params.fees_b_collected,
        tx = truncate_address(params.tx_signature),
    )
}

/// Format success message for collect fees command.
pub fn format_collect_success(
    pool_name: &str,
    position_id: &str,
    fees_a: Decimal,
    fees_b: Decimal,
    token_a_symbol: &str,
    token_b_symbol: &str,
    tx_signature: &str,
) -> String {
    format!(
        "Fees Collected Successfully\n\
         \n\
         Pool: {pool}\n\
         Position: {pos_id}\n\
         \n\
         Collected:\n\
           {fee_a:.6} {sym_a}\n\
           {fee_b:.6} {sym_b}\n\
         \n\
         Transaction: {tx}",
        pool = pool_name,
        pos_id = truncate_address(position_id),
        fee_a = fees_a,
        sym_a = token_a_symbol,
        fee_b = fees_b,
        sym_b = token_b_symbol,
        tx = truncate_address(tx_signature),
    )
}

/// Format success message for collect all fees command.
pub fn format_collect_all_success(
    positions_count: usize,
    total_fees_a: Decimal,
    total_fees_b: Decimal,
    token_a_symbol: &str,
    token_b_symbol: &str,
) -> String {
    format!(
        "Fees Collected from All Positions\n\
         \n\
         Positions: {count}\n\
         \n\
         Total Collected:\n\
           {fee_a:.6} {sym_a}\n\
           {fee_b:.6} {sym_b}",
        count = positions_count,
        fee_a = total_fees_a,
        sym_a = token_a_symbol,
        fee_b = total_fees_b,
        sym_b = token_b_symbol,
    )
}

/// Format success message for rebalance command.
pub fn format_rebalance_success(params: &RebalanceSuccessParams<'_>) -> String {
    format!(
        "Position Rebalanced Successfully\n\
         \n\
         Pool: {pool}\n\
         Old Position: {old_pos}\n\
         New Position: {new_pos}\n\
         \n\
         Old Range: {old_l:.6} - {old_u:.6}\n\
         New Range: {new_l:.6} - {new_u:.6}\n\
         \n\
         Transaction: {tx}",
        pool = params.pool_name,
        old_pos = truncate_address(params.old_position_id),
        new_pos = truncate_address(params.new_position_id),
        old_l = params.old_lower,
        old_u = params.old_upper,
        new_l = params.new_lower,
        new_u = params.new_upper,
        tx = truncate_address(params.tx_signature),
    )
}

/// Format success message for auto-rebalancing toggle.
pub fn format_auto_toggle(state: AutoState, affected_positions: usize) -> String {
    let state_str = match state {
        AutoState::On => "ENABLED",
        AutoState::Off => "DISABLED",
    };

    format!(
        "Auto-Rebalancing {state}\n\
         \n\
         Affected positions: {count}\n\
         \n\
         {}",
        match state {
            AutoState::On =>
                "Positions will be automatically rebalanced when they go out of range.",
            AutoState::Off => "Positions will NOT be automatically rebalanced.",
        },
        state = state_str,
        count = affected_positions,
    )
}

/// Format error message for action commands.
pub fn format_action_error(command: &str, error: &str) -> String {
    format!("Error: {cmd} failed\n\n{err}", cmd = command, err = error,)
}

/// Format message for missing position ID.
pub fn format_missing_position_id(command: &str) -> String {
    format!(
        "Missing position ID.\n\n\
         Usage: /lp {cmd} <position_id>\n\n\
         Use /lp status to see all active positions.",
        cmd = command,
    )
}

/// Format message for missing auto state.
pub fn format_missing_auto_state() -> String {
    "Missing auto state.\n\n\
     Usage: /lp auto on|off\n\n\
     'on' enables automatic rebalancing.\n\
     'off' disables automatic rebalancing."
        .to_string()
}

// ============================================================================
// Auto-exit command formatters
// ============================================================================

use crate::alerts::{AutoExitReason, PendingAutoExit};

/// Format the list of pending auto-exit confirmations.
pub fn format_pending_auto_exits(pending: &[&PendingAutoExit]) -> String {
    if pending.is_empty() {
        return "No pending auto-exit confirmations.\n\n\
                Auto-exit triggers when IL thresholds are breached.\n\
                Configure thresholds in your config file."
            .to_string();
    }

    let mut lines = vec!["Pending Auto-Exit Confirmations".to_string(), String::new()];

    for p in pending {
        let il_pct = p.il_ratio * Decimal::ONE_HUNDRED;
        let short_id = truncate_address(&p.position_id);
        let expires_in = (p.expires_at - chrono::Utc::now()).num_seconds();
        let expires_str = if expires_in > 0 {
            format!("{}s", expires_in)
        } else {
            "EXPIRED".to_string()
        };

        lines.push(format!(
            "{pool} ({protocol})\n\
             Position: {pos_id}\n\
             IL: {il:.2}% | Net P&L: {net:.2}%\n\
             Reason: {reason}\n\
             Expires: {expires}\n\
             \n\
             /lp exit confirm {short}\n\
             /lp exit reject {short}\n",
            pool = p.pool_name,
            protocol = p.protocol,
            pos_id = short_id,
            il = il_pct,
            net = p.net_pnl_pct,
            reason = format_auto_exit_reason(p.reason),
            expires = expires_str,
            short = &p.position_id[..8.min(p.position_id.len())],
        ));
    }

    lines.join("\n")
}

/// Format the auto-exit reason for display.
pub fn format_auto_exit_reason(reason: AutoExitReason) -> &'static str {
    match reason {
        AutoExitReason::ILThresholdBreached => "IL threshold breached",
        AutoExitReason::NetLossThresholdBreached => "Net loss threshold breached",
        AutoExitReason::BothThresholdsBreached => "Both IL and net loss thresholds breached",
    }
}

/// Format success message for confirmed auto-exit.
pub fn format_exit_confirm_success(
    pool_name: &str,
    position_id: &str,
    il_ratio: Decimal,
    net_pnl_pct: Decimal,
    tx_signature: Option<&str>,
) -> String {
    let il_pct = il_ratio * Decimal::ONE_HUNDRED;
    let tx_str = tx_signature
        .map(|s| format!("\nTransaction: {}", truncate_address(s)))
        .unwrap_or_default();

    format!(
        "Auto-Exit Confirmed\n\
         \n\
         Pool: {pool}\n\
         Position: {pos_id}\n\
         \n\
         Final IL: {il:.2}%\n\
         Final Net P&L: {net:.2}%\n\
         \n\
         Position closing in progress...{tx}",
        pool = pool_name,
        pos_id = truncate_address(position_id),
        il = il_pct,
        net = net_pnl_pct,
        tx = tx_str,
    )
}

/// Format success message for rejected auto-exit.
pub fn format_exit_reject_success(pool_name: &str, position_id: &str) -> String {
    format!(
        "Auto-Exit Rejected\n\
         \n\
         Pool: {pool}\n\
         Position: {pos_id}\n\
         \n\
         The position will NOT be closed.\n\
         You may receive another auto-exit request if thresholds remain breached.",
        pool = pool_name,
        pos_id = truncate_address(position_id),
    )
}

/// Format error message for auto-exit not found.
pub fn format_exit_not_found(position_id: &str) -> String {
    format!(
        "No pending auto-exit for position: {}\n\n\
         Use /lp exit to see all pending confirmations.",
        truncate_address(position_id)
    )
}

/// Format message for missing position ID in exit command.
pub fn format_missing_exit_position_id(action: &str) -> String {
    format!(
        "Missing position ID.\n\n\
         Usage: /lp exit {action} <position_id>\n\n\
         Use /lp exit to see pending confirmations.",
        action = action,
    )
}

/// Format the auto-exit pending notification (for Telegram alerts).
pub fn format_auto_exit_pending_notification(
    pool_name: &str,
    position_id: &str,
    protocol: &str,
    il_ratio: Decimal,
    net_pnl_pct: Decimal,
    reason: AutoExitReason,
    expires_at: chrono::DateTime<chrono::Utc>,
) -> String {
    let il_pct = il_ratio * Decimal::ONE_HUNDRED;
    let short_id = &position_id[..8.min(position_id.len())];

    format!(
        "AUTO-EXIT CONFIRMATION NEEDED\n\
         \n\
         Pool: {pool} ({protocol})\n\
         Position: {pos_id}\n\
         \n\
         Current IL: {il:.2}%\n\
         Current Net P&L: {net:.2}%\n\
         Reason: {reason}\n\
         \n\
         Expires: {expires}\n\
         \n\
         Reply:\n\
         /lp exit confirm {short} - Execute exit\n\
         /lp exit reject {short} - Cancel\n\
         \n\
         WARNING: Confirming will permanently close this position.",
        pool = pool_name,
        protocol = protocol,
        pos_id = truncate_address(position_id),
        il = il_pct,
        net = net_pnl_pct,
        reason = format_auto_exit_reason(reason),
        expires = expires_at.format("%H:%M:%S UTC"),
        short = short_id,
    )
}

/// Format the auto-exit executed notification (for Telegram alerts).
#[allow(clippy::too_many_arguments)]
pub fn format_auto_exit_executed_notification(
    pool_name: &str,
    position_id: &str,
    protocol: &str,
    il_ratio: Decimal,
    net_pnl_pct: Decimal,
    token_a_withdrawn: Decimal,
    token_b_withdrawn: Decimal,
    token_a_symbol: &str,
    token_b_symbol: &str,
    tx_signature: Option<&str>,
) -> String {
    let il_pct = il_ratio * Decimal::ONE_HUNDRED;
    let tx_str = tx_signature
        .map(|s| format!("Transaction: {}", truncate_address(s)))
        .unwrap_or_else(|| "Transaction: pending".to_string());

    format!(
        "AUTO-EXIT EXECUTED\n\
         \n\
         Pool: {pool} ({protocol})\n\
         Position: {pos_id}\n\
         \n\
         Final IL: {il:.2}%\n\
         Final Net P&L: {net:.2}%\n\
         \n\
         Withdrawn:\n\
           {amt_a:.6} {sym_a}\n\
           {amt_b:.6} {sym_b}\n\
         \n\
         {tx}",
        pool = pool_name,
        protocol = protocol,
        pos_id = truncate_address(position_id),
        il = il_pct,
        net = net_pnl_pct,
        amt_a = token_a_withdrawn,
        sym_a = token_a_symbol,
        amt_b = token_b_withdrawn,
        sym_b = token_b_symbol,
        tx = tx_str,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn make_test_pool() -> PoolInfo {
        PoolInfo {
            address: "7qbRF6YsyGuLUVs6Y1q64bdVrfe4ZcUUz1JRdoVNUJnm".to_string(),
            protocol: Protocol::Orca,
            token_a_mint: "So11111111111111111111111111111111111111112".to_string(),
            token_b_mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".to_string(),
            token_a_symbol: "SOL".to_string(),
            token_b_symbol: "USDC".to_string(),
            token_a_decimals: 9,
            token_b_decimals: 6,
            current_price: dec!(150),
            current_tick: 0,
            tick_spacing: 64,
            fee_rate_bps: 30,
            tvl_usd: Some(dec!(1_000_000)),
            volume_24h_usd: Some(dec!(500_000)),
            fetched_at: Utc::now(),
        }
    }

    fn make_test_position() -> LPPosition {
        LPPosition {
            id: "2EtH4ZZStW8Ffh2CbbW4baekdtWgPLcBXfYQ6FRmMVsq".to_string(),
            protocol: Protocol::Orca,
            pool_address: "7qbRF6YsyGuLUVs6Y1q64bdVrfe4ZcUUz1JRdoVNUJnm".to_string(),
            owner: "owner123".to_string(),
            status: PositionStatus::Active,
            tick_lower: -1000,
            tick_upper: 1000,
            price_lower: dec!(120),
            price_upper: dec!(180),
            liquidity: dec!(1000000),
            token_a_amount: dec!(10),
            token_b_amount: dec!(1500),
            fees_a_unclaimed: dec!(0.05),
            fees_b_unclaimed: dec!(7.5),
            fees_a_total: dec!(0.1),
            fees_b_total: dec!(15),
            token_a_deposited: dec!(10),
            token_b_deposited: dec!(1500),
            entry_price: dec!(150),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn make_test_metrics() -> ILMetrics {
        ILMetrics {
            position_id: "2EtH4ZZStW8Ffh2CbbW4baekdtWgPLcBXfYQ6FRmMVsq".to_string(),
            current_price: dec!(150),
            il_ratio: dec!(-0.02),
            il_absolute: dec!(-60),
            lp_value: dec!(2940),
            hodl_value: dec!(3000),
            fees_earned: dec!(22.5),
            net_pnl: dec!(-37.5),
            net_pnl_pct: dec!(-1.25),
            in_range: true,
            calculated_at: Utc::now(),
        }
    }

    #[test]
    fn test_format_lp_status_empty() {
        let result = format_lp_status(&[]);
        assert_eq!(result, "No active LP positions found.");
    }

    #[test]
    fn test_format_lp_status_with_positions() {
        let pool = make_test_pool();
        let position = make_test_position();
        let metrics = make_test_metrics();

        let result = format_lp_status(&[(position, pool, metrics)]);
        assert!(result.contains("LP Portfolio Summary"));
        assert!(result.contains("SOL/USDC"));
    }

    #[test]
    fn test_format_lp_position() {
        let pool = make_test_pool();
        let position = make_test_position();
        let metrics = make_test_metrics();

        let result = format_lp_position(&position, &pool, &metrics);
        assert!(result.contains("Position Details"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("Orca Whirlpool"));
        assert!(result.contains("Active"));
        assert!(result.contains("Price Range:"));
        assert!(result.contains("Liquidity:"));
        assert!(result.contains("Performance:"));
    }

    #[test]
    fn test_format_lp_position_out_of_range() {
        let pool = make_test_pool();
        let mut position = make_test_position();
        position.status = PositionStatus::OutOfRange;
        let metrics = make_test_metrics();

        let result = format_lp_position(&position, &pool, &metrics);
        assert!(result.contains("OUT OF RANGE"));
    }

    #[test]
    fn test_format_lp_pools_empty() {
        let result = format_lp_pools(&[]);
        assert_eq!(result, "No pools being tracked.");
    }

    #[test]
    fn test_format_lp_pools() {
        let pool = make_test_pool();
        let result = format_lp_pools(&[pool]);
        assert!(result.contains("Tracked LP Pools"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("Orca"));
        assert!(result.contains("0.30%")); // Fee rate
        assert!(result.contains("$1000000")); // TVL
    }

    #[test]
    fn test_parse_lp_command_status() {
        assert_eq!(parse_lp_command(""), (LpCommand::Status, None));
        assert_eq!(parse_lp_command("status"), (LpCommand::Status, None));
    }

    #[test]
    fn test_parse_lp_command_position() {
        let (cmd, arg) = parse_lp_command("position abc123");
        assert_eq!(cmd, LpCommand::Position);
        assert_eq!(arg, Some("abc123".to_string()));
    }

    #[test]
    fn test_parse_lp_command_position_no_id() {
        let (cmd, arg) = parse_lp_command("position");
        assert_eq!(cmd, LpCommand::Position);
        assert_eq!(arg, None);
    }

    #[test]
    fn test_parse_lp_command_pools() {
        assert_eq!(parse_lp_command("pools"), (LpCommand::Pools, None));
    }

    #[test]
    fn test_parse_lp_command_help() {
        assert_eq!(parse_lp_command("help"), (LpCommand::Help, None));
    }

    #[test]
    fn test_parse_lp_command_unknown() {
        assert_eq!(parse_lp_command("foobar"), (LpCommand::Unknown, None));
    }

    #[test]
    fn test_truncate_address_short() {
        assert_eq!(truncate_address("short"), "short");
    }

    #[test]
    fn test_truncate_address_long() {
        let addr = "7qbRF6YsyGuLUVs6Y1q64bdVrfe4ZcUUz1JRdoVNUJnm";
        let truncated = truncate_address(addr);
        assert!(truncated.contains("..."));
        assert_eq!(truncated, "7qbRF6...UJnm");
    }

    #[test]
    fn test_format_lp_help() {
        let help = format_lp_help();
        assert!(help.contains("/lp status"));
        assert!(help.contains("/lp position"));
        assert!(help.contains("/lp pools"));
        assert!(help.contains("/lp help"));
    }

    #[test]
    fn test_format_position_line() {
        let pool = make_test_pool();
        let position = make_test_position();
        let metrics = make_test_metrics();

        let line = format_position_line(&position, &pool, &metrics);
        assert!(line.contains("SOL/USDC"));
        assert!(line.contains("IL"));
        assert!(line.contains("Net"));
    }

    #[test]
    fn test_format_position_line_out_of_range() {
        let pool = make_test_pool();
        let mut position = make_test_position();
        position.status = PositionStatus::OutOfRange;
        let metrics = make_test_metrics();

        let line = format_position_line(&position, &pool, &metrics);
        assert!(line.contains("[OOR]"));
    }

    // ========================================================================
    // Action command parser tests
    // ========================================================================

    #[test]
    fn test_parse_lp_command_open() {
        let (cmd, arg) = parse_lp_command("open SOL/USDC 100 200 10");
        assert_eq!(cmd, LpCommand::Open);
        assert_eq!(arg, Some("SOL/USDC 100 200 10".to_string()));
    }

    #[test]
    fn test_parse_lp_command_close() {
        let (cmd, arg) = parse_lp_command("close abc123");
        assert_eq!(cmd, LpCommand::Close);
        assert_eq!(arg, Some("abc123".to_string()));
    }

    #[test]
    fn test_parse_lp_command_close_no_id() {
        let (cmd, arg) = parse_lp_command("close");
        assert_eq!(cmd, LpCommand::Close);
        assert_eq!(arg, None);
    }

    #[test]
    fn test_parse_lp_command_collect() {
        let (cmd, arg) = parse_lp_command("collect abc123");
        assert_eq!(cmd, LpCommand::Collect);
        assert_eq!(arg, Some("abc123".to_string()));
    }

    #[test]
    fn test_parse_lp_command_collect_all() {
        let (cmd, arg) = parse_lp_command("collect all");
        assert_eq!(cmd, LpCommand::Collect);
        assert_eq!(arg, Some("all".to_string()));
    }

    #[test]
    fn test_parse_lp_command_rebalance() {
        let (cmd, arg) = parse_lp_command("rebalance abc123");
        assert_eq!(cmd, LpCommand::Rebalance);
        assert_eq!(arg, Some("abc123".to_string()));
    }

    #[test]
    fn test_parse_lp_command_auto_on() {
        let (cmd, arg) = parse_lp_command("auto on");
        assert_eq!(cmd, LpCommand::Auto);
        assert_eq!(arg, Some("on".to_string()));
    }

    #[test]
    fn test_parse_lp_command_auto_off() {
        let (cmd, arg) = parse_lp_command("auto off");
        assert_eq!(cmd, LpCommand::Auto);
        assert_eq!(arg, Some("off".to_string()));
    }

    #[test]
    fn test_parse_open_args_valid() {
        let args = parse_open_args("SOL/USDC 100 200 10").unwrap();
        assert_eq!(args.pool, "SOL/USDC");
        assert_eq!(args.lower_price, dec!(100));
        assert_eq!(args.upper_price, dec!(200));
        assert_eq!(args.amount, dec!(10));
    }

    #[test]
    fn test_parse_open_args_with_decimals() {
        let args = parse_open_args("SOL/USDC 99.50 150.75 5.5").unwrap();
        assert_eq!(args.pool, "SOL/USDC");
        assert_eq!(args.lower_price, dec!(99.50));
        assert_eq!(args.upper_price, dec!(150.75));
        assert_eq!(args.amount, dec!(5.5));
    }

    #[test]
    fn test_parse_open_args_missing_args() {
        let result = parse_open_args("SOL/USDC 100");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Usage:"));
    }

    #[test]
    fn test_parse_open_args_invalid_lower_price() {
        let result = parse_open_args("SOL/USDC abc 200 10");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid lower price"));
    }

    #[test]
    fn test_parse_open_args_invalid_upper_price() {
        let result = parse_open_args("SOL/USDC 100 xyz 10");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid upper price"));
    }

    #[test]
    fn test_parse_open_args_invalid_amount() {
        let result = parse_open_args("SOL/USDC 100 200 foo");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid amount"));
    }

    #[test]
    fn test_parse_open_args_lower_gte_upper() {
        let result = parse_open_args("SOL/USDC 200 100 10");
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .contains("Lower price must be less than upper price")
        );
    }

    #[test]
    fn test_parse_open_args_negative_lower() {
        let result = parse_open_args("SOL/USDC -100 200 10");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Lower price must be positive"));
    }

    #[test]
    fn test_parse_open_args_zero_amount() {
        let result = parse_open_args("SOL/USDC 100 200 0");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Amount must be positive"));
    }

    #[test]
    fn test_parse_auto_state_on() {
        assert_eq!(parse_auto_state("on").unwrap(), AutoState::On);
        assert_eq!(parse_auto_state("ON").unwrap(), AutoState::On);
        assert_eq!(parse_auto_state("true").unwrap(), AutoState::On);
        assert_eq!(parse_auto_state("1").unwrap(), AutoState::On);
        assert_eq!(parse_auto_state("enable").unwrap(), AutoState::On);
        assert_eq!(parse_auto_state("enabled").unwrap(), AutoState::On);
    }

    #[test]
    fn test_parse_auto_state_off() {
        assert_eq!(parse_auto_state("off").unwrap(), AutoState::Off);
        assert_eq!(parse_auto_state("OFF").unwrap(), AutoState::Off);
        assert_eq!(parse_auto_state("false").unwrap(), AutoState::Off);
        assert_eq!(parse_auto_state("0").unwrap(), AutoState::Off);
        assert_eq!(parse_auto_state("disable").unwrap(), AutoState::Off);
        assert_eq!(parse_auto_state("disabled").unwrap(), AutoState::Off);
    }

    #[test]
    fn test_parse_auto_state_invalid() {
        let result = parse_auto_state("maybe");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid auto state"));
    }

    // ========================================================================
    // Action command formatter tests
    // ========================================================================

    #[test]
    fn test_format_open_success() {
        let params = OpenSuccessParams {
            pool_name: "SOL/USDC",
            position_id: "pos123456789012345678901234567890123456789012",
            lower_price: dec!(100),
            upper_price: dec!(200),
            token_a_amount: dec!(10),
            token_b_amount: dec!(1500),
            token_a_symbol: "SOL",
            token_b_symbol: "USDC",
            tx_signature: "sig123456789012345678901234567890123456789012",
        };
        let result = format_open_success(&params);
        assert!(result.contains("Position Opened Successfully"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("100.000000"));
        assert!(result.contains("200.000000"));
        assert!(result.contains("10.000000 SOL"));
        assert!(result.contains("1500.000000 USDC"));
    }

    #[test]
    fn test_format_open_confirmation() {
        let result = format_open_confirmation(
            "SOL/USDC",
            dec!(100),
            dec!(200),
            dec!(10),
            dec!(1500),
            "SOL",
            "USDC",
        );
        assert!(result.contains("Open Position Confirmation"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("Width:"));
        assert!(result.contains("confirm"));
        assert!(result.contains("cancel"));
    }

    #[test]
    fn test_format_close_success() {
        let params = CloseSuccessParams {
            pool_name: "SOL/USDC",
            position_id: "pos123456789012345678901234567890123456789012",
            token_a_received: dec!(10),
            token_b_received: dec!(1500),
            fees_a_collected: dec!(0.05),
            fees_b_collected: dec!(7.5),
            token_a_symbol: "SOL",
            token_b_symbol: "USDC",
            tx_signature: "sig123456789012345678901234567890123456789012",
        };
        let result = format_close_success(&params);
        assert!(result.contains("Position Closed Successfully"));
        assert!(result.contains("Withdrawn:"));
        assert!(result.contains("Fees Collected:"));
        assert!(result.contains("0.050000 SOL"));
        assert!(result.contains("7.500000 USDC"));
    }

    #[test]
    fn test_format_collect_success() {
        let result = format_collect_success(
            "SOL/USDC",
            "pos123456789012345678901234567890123456789012",
            dec!(0.05),
            dec!(7.5),
            "SOL",
            "USDC",
            "sig123456789012345678901234567890123456789012",
        );
        assert!(result.contains("Fees Collected Successfully"));
        assert!(result.contains("0.050000 SOL"));
        assert!(result.contains("7.500000 USDC"));
    }

    #[test]
    fn test_format_collect_all_success() {
        let result = format_collect_all_success(3, dec!(0.15), dec!(22.5), "SOL", "USDC");
        assert!(result.contains("Fees Collected from All Positions"));
        assert!(result.contains("Positions: 3"));
        assert!(result.contains("0.150000 SOL"));
        assert!(result.contains("22.500000 USDC"));
    }

    #[test]
    fn test_format_rebalance_success() {
        let params = RebalanceSuccessParams {
            pool_name: "SOL/USDC",
            old_position_id: "old123456789012345678901234567890123456789012",
            new_position_id: "new123456789012345678901234567890123456789012",
            old_lower: dec!(100),
            old_upper: dec!(200),
            new_lower: dec!(140),
            new_upper: dec!(160),
            tx_signature: "sig123456789012345678901234567890123456789012",
        };
        let result = format_rebalance_success(&params);
        assert!(result.contains("Position Rebalanced Successfully"));
        assert!(result.contains("Old Position:"));
        assert!(result.contains("New Position:"));
        assert!(result.contains("Old Range:"));
        assert!(result.contains("New Range:"));
    }

    #[test]
    fn test_format_auto_toggle_on() {
        let result = format_auto_toggle(AutoState::On, 5);
        assert!(result.contains("Auto-Rebalancing ENABLED"));
        assert!(result.contains("Affected positions: 5"));
        assert!(result.contains("automatically rebalanced"));
    }

    #[test]
    fn test_format_auto_toggle_off() {
        let result = format_auto_toggle(AutoState::Off, 3);
        assert!(result.contains("Auto-Rebalancing DISABLED"));
        assert!(result.contains("Affected positions: 3"));
        assert!(result.contains("will NOT"));
    }

    #[test]
    fn test_format_action_error() {
        let result = format_action_error("close", "Position not found");
        assert!(result.contains("Error: close failed"));
        assert!(result.contains("Position not found"));
    }

    #[test]
    fn test_format_missing_position_id() {
        let result = format_missing_position_id("close");
        assert!(result.contains("Missing position ID"));
        assert!(result.contains("/lp close <position_id>"));
    }

    #[test]
    fn test_format_missing_auto_state() {
        let result = format_missing_auto_state();
        assert!(result.contains("Missing auto state"));
        assert!(result.contains("/lp auto on|off"));
    }

    #[test]
    fn test_format_lp_help_includes_action_commands() {
        let help = format_lp_help();
        assert!(help.contains("/lp open"));
        assert!(help.contains("/lp close"));
        assert!(help.contains("/lp collect"));
        assert!(help.contains("/lp rebalance"));
        assert!(help.contains("/lp auto"));
        assert!(help.contains("Action Commands:"));
        assert!(help.contains("Read Operations:"));
    }

    // ========================================================================
    // Auto-exit command parser tests
    // ========================================================================

    #[test]
    fn test_parse_lp_command_exit_confirm() {
        let (cmd, arg) = parse_lp_command("exit confirm abc123");
        assert_eq!(cmd, LpCommand::ExitConfirm);
        assert_eq!(arg, Some("abc123".to_string()));
    }

    #[test]
    fn test_parse_lp_command_exit_confirm_no_id() {
        let (cmd, arg) = parse_lp_command("exit confirm");
        assert_eq!(cmd, LpCommand::ExitConfirm);
        assert_eq!(arg, None);
    }

    #[test]
    fn test_parse_lp_command_exit_reject() {
        let (cmd, arg) = parse_lp_command("exit reject abc123");
        assert_eq!(cmd, LpCommand::ExitReject);
        assert_eq!(arg, Some("abc123".to_string()));
    }

    #[test]
    fn test_parse_lp_command_exit_reject_no_id() {
        let (cmd, arg) = parse_lp_command("exit reject");
        assert_eq!(cmd, LpCommand::ExitReject);
        assert_eq!(arg, None);
    }

    #[test]
    fn test_parse_lp_command_exit_pending() {
        let (cmd, arg) = parse_lp_command("exit pending");
        assert_eq!(cmd, LpCommand::ExitPending);
        assert_eq!(arg, None);
    }

    #[test]
    fn test_parse_lp_command_exit_default() {
        let (cmd, arg) = parse_lp_command("exit");
        assert_eq!(cmd, LpCommand::ExitPending);
        assert_eq!(arg, None);
    }

    // ========================================================================
    // Auto-exit formatter tests
    // ========================================================================

    #[test]
    fn test_format_pending_auto_exits_empty() {
        let result = format_pending_auto_exits(&[]);
        assert!(result.contains("No pending auto-exit confirmations"));
    }

    #[test]
    fn test_format_pending_auto_exits_with_items() {
        use crate::types::Protocol;

        let pending = PendingAutoExit {
            position_id: "pos123456789abcdef".to_string(),
            pool_name: "SOL/USDC".to_string(),
            protocol: Protocol::Orca,
            il_ratio: dec!(-0.25),
            net_pnl_pct: dec!(-20),
            reason: AutoExitReason::ILThresholdBreached,
            requested_at: Utc::now(),
            expires_at: Utc::now() + chrono::Duration::seconds(300),
        };

        let result = format_pending_auto_exits(&[&pending]);
        assert!(result.contains("Pending Auto-Exit Confirmations"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("Orca"));
        assert!(result.contains("/lp exit confirm"));
        assert!(result.contains("/lp exit reject"));
    }

    #[test]
    fn test_format_auto_exit_reason() {
        assert!(format_auto_exit_reason(AutoExitReason::ILThresholdBreached).contains("IL"));
        assert!(
            format_auto_exit_reason(AutoExitReason::NetLossThresholdBreached).contains("Net loss")
        );
        assert!(format_auto_exit_reason(AutoExitReason::BothThresholdsBreached).contains("Both"));
    }

    #[test]
    fn test_format_exit_confirm_success() {
        let result = format_exit_confirm_success(
            "SOL/USDC",
            "pos123456789abcdef",
            dec!(-0.25),
            dec!(-20),
            Some("sig123456789abcdef"),
        );
        assert!(result.contains("Auto-Exit Confirmed"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("-25.00%")); // IL percentage
        assert!(result.contains("-20.00%")); // Net P&L
        assert!(result.contains("Transaction:"));
    }

    #[test]
    fn test_format_exit_confirm_success_no_tx() {
        let result = format_exit_confirm_success(
            "SOL/USDC",
            "pos123456789abcdef",
            dec!(-0.25),
            dec!(-20),
            None,
        );
        assert!(result.contains("Auto-Exit Confirmed"));
        assert!(!result.contains("Transaction:"));
    }

    #[test]
    fn test_format_exit_reject_success() {
        let result = format_exit_reject_success("SOL/USDC", "pos123456789abcdef");
        assert!(result.contains("Auto-Exit Rejected"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("will NOT be closed"));
    }

    #[test]
    fn test_format_exit_not_found() {
        let result = format_exit_not_found("pos123456789abcdef");
        assert!(result.contains("No pending auto-exit"));
        assert!(result.contains("/lp exit"));
    }

    #[test]
    fn test_format_missing_exit_position_id() {
        let result = format_missing_exit_position_id("confirm");
        assert!(result.contains("Missing position ID"));
        assert!(result.contains("/lp exit confirm <position_id>"));
    }

    #[test]
    fn test_format_auto_exit_pending_notification() {
        let result = format_auto_exit_pending_notification(
            "SOL/USDC",
            "pos123456789abcdef",
            "Orca",
            dec!(-0.25),
            dec!(-20),
            AutoExitReason::ILThresholdBreached,
            Utc::now() + chrono::Duration::seconds(300),
        );
        assert!(result.contains("AUTO-EXIT CONFIRMATION NEEDED"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("Orca"));
        assert!(result.contains("/lp exit confirm"));
        assert!(result.contains("/lp exit reject"));
        assert!(result.contains("WARNING"));
    }

    #[test]
    fn test_format_auto_exit_executed_notification() {
        let result = format_auto_exit_executed_notification(
            "SOL/USDC",
            "pos123456789abcdef",
            "Orca",
            dec!(-0.25),
            dec!(-20),
            dec!(10),
            dec!(1500),
            "SOL",
            "USDC",
            Some("sig123456789abcdef"),
        );
        assert!(result.contains("AUTO-EXIT EXECUTED"));
        assert!(result.contains("SOL/USDC"));
        assert!(result.contains("Withdrawn:"));
        assert!(result.contains("10.000000 SOL"));
        assert!(result.contains("1500.000000 USDC"));
        assert!(result.contains("Transaction:"));
    }

    #[test]
    fn test_format_lp_help_includes_exit_commands() {
        let help = format_lp_help();
        assert!(help.contains("/lp exit"));
        assert!(help.contains("exit confirm"));
        assert!(help.contains("exit reject"));
        assert!(help.contains("Auto-Exit Commands:"));
    }
}
