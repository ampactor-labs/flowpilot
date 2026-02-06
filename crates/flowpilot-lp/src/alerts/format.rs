//! Formatting functions for alerts and notifications.

use rust_decimal::Decimal;

use crate::types::{ILMetrics, LPPosition, PoolInfo};

use super::rebalance::RebalanceNotification;
use super::types::ILAlert;

/// Format an IL alert into a human-readable message.
pub fn format_il_alert_message(alert: &ILAlert) -> String {
    let m = &alert.metrics;

    // Convert ratio to percentage for display
    let il_pct = m.il_ratio * Decimal::ONE_HUNDRED;
    let net_pnl_pct = m.net_pnl_pct;

    let range_status = if m.in_range {
        "In Range"
    } else {
        "OUT OF RANGE"
    };

    format!(
        "Position: {pos_id}\n\
         Pool: {pool} ({protocol})\n\
         \n\
         IL: {il_pct:.2}% ({il_abs:.4})\n\
         Net P&L: {net_pnl_pct:.2}% ({net_pnl:.4})\n\
         LP Value: {lp_value:.4}\n\
         HODL Value: {hodl_value:.4}\n\
         Fees Earned: {fees:.4}\n\
         Range: {range_status}\n\
         Price: {price:.6}",
        pos_id = truncate_id(&alert.position_id),
        pool = alert.pool_name,
        protocol = alert.protocol,
        il_pct = il_pct,
        il_abs = m.il_absolute,
        net_pnl_pct = net_pnl_pct,
        net_pnl = m.net_pnl,
        lp_value = m.lp_value,
        hodl_value = m.hodl_value,
        fees = m.fees_earned,
        range_status = range_status,
        price = m.current_price,
    )
}

/// Truncate a position ID for display (show first 8 and last 4 chars).
pub fn truncate_id(id: &str) -> String {
    if id.len() <= 16 {
        id.to_string()
    } else {
        format!("{}...{}", &id[..8], &id[id.len() - 4..])
    }
}

/// Format a rebalance notification into a human-readable message.
pub fn format_rebalance_notification(notif: &RebalanceNotification) -> String {
    use super::rebalance::RebalanceStatus;

    let status_str = match notif.status {
        RebalanceStatus::PendingApproval => "PENDING APPROVAL",
        RebalanceStatus::Approved => "APPROVED",
        RebalanceStatus::Rejected => "REJECTED",
        RebalanceStatus::Completed => "COMPLETED",
        RebalanceStatus::Failed => "FAILED",
        RebalanceStatus::AutoExecuted => "AUTO-EXECUTED",
    };

    let approval_line =
        if notif.requires_approval && notif.status == RebalanceStatus::PendingApproval {
            "\nReply /lp approve or /lp reject to respond."
        } else {
            ""
        };

    let message_line = notif
        .message
        .as_ref()
        .map(|m| format!("\nMessage: {}", m))
        .unwrap_or_default();

    format!(
        "Rebalance {status}\n\
         \n\
         Pool: {pool} ({protocol})\n\
         Position: {pos_id}\n\
         Reason: {reason}\n\
         \n\
         Current Range:\n\
           {curr_lower:.6} - {curr_upper:.6}\n\
         \n\
         Proposed Range:\n\
           {new_lower:.6} - {new_upper:.6}\n\
         \n\
         Current Price: {price:.6}\n\
         Est. Gas: {gas:.4} SOL{approval}{message}",
        status = status_str,
        pool = notif.pool_name,
        protocol = notif.protocol,
        pos_id = truncate_id(&notif.position_id),
        reason = notif.reason.description(),
        curr_lower = notif.current_lower_price,
        curr_upper = notif.current_upper_price,
        new_lower = notif.new_lower_price,
        new_upper = notif.new_upper_price,
        price = notif.current_price,
        gas = notif.estimated_gas_sol,
        approval = approval_line,
        message = message_line,
    )
}

/// Format a rebalance preview showing before/after comparison.
/// Used before executing to give user a clear picture of the change.
pub fn format_rebalance_preview(
    position: &LPPosition,
    pool: &PoolInfo,
    new_lower_price: Decimal,
    new_upper_price: Decimal,
) -> String {
    let current_width = position.price_upper - position.price_lower;
    let new_width = new_upper_price - new_lower_price;

    let width_change_pct = if !current_width.is_zero() {
        (new_width - current_width) / current_width * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };

    let width_change_str = if width_change_pct > Decimal::ZERO {
        format!("+{:.1}% wider", width_change_pct)
    } else if width_change_pct < Decimal::ZERO {
        format!("{:.1}% narrower", width_change_pct)
    } else {
        "same width".to_string()
    };

    // Calculate centering - how centered is the price in the new range
    let new_center = (new_lower_price + new_upper_price) / Decimal::TWO;
    let center_offset_pct = if !new_center.is_zero() {
        (pool.current_price - new_center) / new_center * Decimal::ONE_HUNDRED
    } else {
        Decimal::ZERO
    };

    let centering_str = if center_offset_pct.abs() < Decimal::ONE {
        "centered".to_string()
    } else if center_offset_pct > Decimal::ZERO {
        format!("{:.1}% above center", center_offset_pct)
    } else {
        format!("{:.1}% below center", center_offset_pct.abs())
    };

    format!(
        "Rebalance Preview\n\
         \n\
         Pool: {pool} ({protocol})\n\
         Position: {pos_id}\n\
         \n\
         CURRENT RANGE:\n\
           Lower: {curr_lower:.6}\n\
           Upper: {curr_upper:.6}\n\
           Width: {curr_width:.6}\n\
         \n\
         NEW RANGE:\n\
           Lower: {new_lower:.6}\n\
           Upper: {new_upper:.6}\n\
           Width: {new_width:.6}\n\
         \n\
         Changes:\n\
           Range: {width_change}\n\
           Price position: {centering}\n\
         \n\
         Current Price: {price:.6}\n\
         \n\
         This will:\n\
         1. Withdraw all liquidity from current range\n\
         2. Collect any unclaimed fees\n\
         3. Deposit liquidity into new range\n\
         \n\
         Use /lp rebalance confirm to execute.",
        pool = pool.pair_name(),
        protocol = pool.protocol,
        pos_id = truncate_id(&position.id),
        curr_lower = position.price_lower,
        curr_upper = position.price_upper,
        curr_width = current_width,
        new_lower = new_lower_price,
        new_upper = new_upper_price,
        new_width = new_width,
        width_change = width_change_str,
        centering = centering_str,
        price = pool.current_price,
    )
}

/// Format a portfolio-wide IL summary for multiple positions.
pub fn format_portfolio_summary(positions: &[(LPPosition, PoolInfo, ILMetrics)]) -> String {
    if positions.is_empty() {
        return "No active LP positions.".to_string();
    }

    let mut total_lp_value = Decimal::ZERO;
    let mut total_hodl_value = Decimal::ZERO;
    let mut total_fees = Decimal::ZERO;
    let mut out_of_range_count = 0;

    let mut lines = vec!["LP Portfolio Summary".to_string(), String::new()];

    for (_position, pool, metrics) in positions {
        total_lp_value += metrics.lp_value;
        total_hodl_value += metrics.hodl_value;
        total_fees += metrics.fees_earned;

        if !metrics.in_range {
            out_of_range_count += 1;
        }

        let il_pct = metrics.il_ratio * Decimal::ONE_HUNDRED;
        let range_indicator = if metrics.in_range { "" } else { " [OOR]" };

        lines.push(format!(
            "{pool}: IL {il_pct:.2}% | Net {net_pnl_pct:.2}%{range}",
            pool = pool.pair_name(),
            il_pct = il_pct,
            net_pnl_pct = metrics.net_pnl_pct,
            range = range_indicator,
        ));
    }

    let total_il = total_lp_value - total_hodl_value;
    let total_il_pct = if total_hodl_value.is_zero() {
        Decimal::ZERO
    } else {
        total_il / total_hodl_value * Decimal::ONE_HUNDRED
    };

    let total_net_pnl = total_lp_value + total_fees - total_hodl_value;
    let total_net_pnl_pct = if total_hodl_value.is_zero() {
        Decimal::ZERO
    } else {
        total_net_pnl / total_hodl_value * Decimal::ONE_HUNDRED
    };

    lines.push(String::new());
    lines.push(format!("Total Positions: {}", positions.len()));
    lines.push(format!("Out of Range: {}", out_of_range_count));
    lines.push(format!("Total LP Value: {:.4}", total_lp_value));
    lines.push(format!("Total HODL Value: {:.4}", total_hodl_value));
    lines.push(format!("Total Fees: {:.4}", total_fees));
    lines.push(format!("Total IL: {:.2}%", total_il_pct));
    lines.push(format!("Total Net P&L: {:.2}%", total_net_pnl_pct));

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{PositionStatus, Protocol};
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn make_pool() -> PoolInfo {
        PoolInfo {
            address: "pool123".into(),
            protocol: Protocol::Orca,
            token_a_mint: "So111".into(),
            token_b_mint: "EPjF".into(),
            token_a_symbol: "SOL".into(),
            token_b_symbol: "USDC".into(),
            token_a_decimals: 9,
            token_b_decimals: 6,
            current_price: dec!(150),
            current_tick: 0,
            tick_spacing: 64,
            fee_rate_bps: 30,
            tvl_usd: None,
            volume_24h_usd: None,
            fetched_at: Utc::now(),
        }
    }

    fn make_position() -> LPPosition {
        LPPosition {
            id: "pos123456789abcdef".into(),
            protocol: Protocol::Orca,
            pool_address: "pool123".into(),
            owner: "owner123".into(),
            status: PositionStatus::Active,
            tick_lower: -1000,
            tick_upper: 1000,
            price_lower: dec!(100),
            price_upper: dec!(200),
            liquidity: dec!(1000),
            token_a_amount: dec!(10),
            token_b_amount: dec!(1500),
            fees_a_unclaimed: dec!(0.5),
            fees_b_unclaimed: dec!(75),
            fees_a_total: dec!(1),
            fees_b_total: dec!(150),
            token_a_deposited: dec!(10),
            token_b_deposited: dec!(1500),
            entry_price: dec!(150),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn make_metrics(il_ratio: Decimal, in_range: bool) -> ILMetrics {
        ILMetrics {
            position_id: "pos123456789abcdef".into(),
            current_price: dec!(150),
            il_ratio,
            il_absolute: il_ratio * dec!(3000),
            lp_value: dec!(3000) + il_ratio * dec!(3000),
            hodl_value: dec!(3000),
            fees_earned: dec!(225),
            net_pnl: il_ratio * dec!(3000) + dec!(225),
            net_pnl_pct: (il_ratio + dec!(0.075)) * dec!(100),
            in_range,
            calculated_at: Utc::now(),
        }
    }

    #[test]
    fn test_format_portfolio_summary() {
        let position = make_position();
        let pool = make_pool();
        let metrics = make_metrics(dec!(-0.05), true);

        let positions = vec![(position, pool, metrics)];
        let summary = format_portfolio_summary(&positions);

        assert!(summary.contains("LP Portfolio Summary"));
        assert!(summary.contains("SOL/USDC"));
        assert!(summary.contains("Total Positions: 1"));
    }

    #[test]
    fn test_format_portfolio_summary_empty() {
        let summary = format_portfolio_summary(&[]);
        assert!(summary.contains("No active LP positions"));
    }

    #[test]
    fn test_format_rebalance_preview() {
        let position = make_position();
        let pool = make_pool();

        let preview = format_rebalance_preview(&position, &pool, dec!(120), dec!(180));

        assert!(preview.contains("Rebalance Preview"));
        assert!(preview.contains("SOL/USDC"));
        assert!(preview.contains("CURRENT RANGE:"));
        assert!(preview.contains("NEW RANGE:"));
        assert!(preview.contains("Changes:"));
        assert!(preview.contains("/lp rebalance confirm"));
    }

    #[test]
    fn test_format_rebalance_preview_narrower_range() {
        let position = make_position();
        let pool = make_pool();

        // New range is narrower (120-180 vs 100-200)
        let preview = format_rebalance_preview(&position, &pool, dec!(130), dec!(170));

        assert!(preview.contains("narrower"));
    }

    #[test]
    fn test_format_rebalance_preview_wider_range() {
        let position = make_position();
        let pool = make_pool();

        // New range is wider than current (100-200)
        let preview = format_rebalance_preview(&position, &pool, dec!(80), dec!(220));

        assert!(preview.contains("wider"));
    }
}
