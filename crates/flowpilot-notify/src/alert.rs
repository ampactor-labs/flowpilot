use flowpilot_core::types::{Alert, AlertSeverity, DailyReport, Trade};

/// Format an Alert into a human-readable Telegram message.
pub fn format_alert(alert: &Alert) -> String {
    let icon = match alert.severity {
        AlertSeverity::Info => "INFO",
        AlertSeverity::Warning => "WARN",
        AlertSeverity::Critical => "CRIT",
    };

    let strategy_line = match &alert.strategy {
        Some(s) => format!("Strategy: {s}\n"),
        None => String::new(),
    };

    format!(
        "[{icon}] {title}\n{strategy}{message}",
        title = alert.title,
        strategy = strategy_line,
        message = alert.message,
    )
}

/// Format a Trade into a readable Telegram notification.
pub fn format_trade(trade: &Trade) -> String {
    let side = match trade.side {
        flowpilot_core::types::OrderSide::Buy => "BUY",
        flowpilot_core::types::OrderSide::Sell => "SELL",
    };

    format!(
        "Trade Executed\n\
         {side} {qty} {base}/{quote} @ {price}\n\
         Fee: {fee} {fee_asset}\n\
         Strategy: {strategy}",
        qty = trade.quantity,
        base = trade.pair.base,
        quote = trade.pair.quote,
        price = trade.price,
        fee = trade.fee,
        fee_asset = trade.fee_asset,
        strategy = trade.strategy,
    )
}

/// Format a DailyReport into a readable Telegram digest.
pub fn format_daily_report(report: &DailyReport) -> String {
    let win_rate = if report.total_trades > 0 {
        let rate = rust_decimal::Decimal::from(report.winning_trades)
            * rust_decimal::Decimal::ONE_HUNDRED
            / rust_decimal::Decimal::from(report.total_trades);
        format!("{rate:.1}%")
    } else {
        "N/A".to_string()
    };

    let mut msg = format!(
        "Daily Report - {date}\n\
         \n\
         Realized P&L: {realized}\n\
         Unrealized P&L: {unrealized}\n\
         Total Trades: {total}\n\
         Win Rate: {win_rate} ({wins}W / {losses}L)\n\
         Fees Paid: {fees}\n\
         Portfolio Value: {value}\n\
         Drawdown: {drawdown}%",
        date = report.date,
        realized = report.realized_pnl,
        unrealized = report.unrealized_pnl,
        total = report.total_trades,
        wins = report.winning_trades,
        losses = report.losing_trades,
        fees = report.fees_paid,
        value = report.portfolio_value,
        drawdown = report.drawdown_pct,
    );

    if !report.strategies.is_empty() {
        msg.push_str("\n\nStrategies:");
        for s in &report.strategies {
            msg.push_str(&format!(
                "\n  {name}: {state:?} | P&L: {pnl} | Trades: {trades}",
                name = s.name,
                state = s.state,
                pnl = s.realized_pnl,
                trades = s.total_trades,
            ));
        }
    }

    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowpilot_core::types::{OrderSide, StrategyReport, StrategyState, TradePair};
    use chrono::Utc;
    use rust_decimal_macros::dec;

    #[test]
    fn test_format_alert_info() {
        let alert = Alert::info("Test Title", "Something happened");
        let msg = format_alert(&alert);
        assert!(msg.contains("[INFO]"));
        assert!(msg.contains("Test Title"));
        assert!(msg.contains("Something happened"));
    }

    #[test]
    fn test_format_alert_critical_with_strategy() {
        let alert = Alert::critical("Drawdown", "Max drawdown exceeded").with_strategy("grid");
        let msg = format_alert(&alert);
        assert!(msg.contains("[CRIT]"));
        assert!(msg.contains("Strategy: grid"));
    }

    #[test]
    fn test_format_trade() {
        let trade = Trade {
            id: "t1".into(),
            order_id: "o1".into(),
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Buy,
            price: dec!(50000),
            quantity: dec!(0.1),
            fee: dec!(5),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "grid".into(),
        };
        let msg = format_trade(&trade);
        assert!(msg.contains("BUY"));
        assert!(msg.contains("0.1"));
        assert!(msg.contains("BTC/USDT"));
        assert!(msg.contains("50000"));
        assert!(msg.contains("grid"));
    }

    #[test]
    fn test_format_daily_report() {
        let report = DailyReport {
            date: chrono::NaiveDate::from_ymd_opt(2025, 1, 15).unwrap(),
            realized_pnl: dec!(150.50),
            unrealized_pnl: dec!(25),
            total_trades: 20,
            winning_trades: 14,
            losing_trades: 6,
            fees_paid: dec!(12.50),
            portfolio_value: dec!(1200),
            drawdown_pct: dec!(1.5),
            strategies: vec![StrategyReport {
                name: "grid".into(),
                state: StrategyState::Running,
                realized_pnl: dec!(150.50),
                total_trades: 20,
            }],
        };
        let msg = format_daily_report(&report);
        assert!(msg.contains("2025-01-15"));
        assert!(msg.contains("150.50"));
        assert!(msg.contains("Win Rate:"));
        assert!(msg.contains("14W / 6L"));
        assert!(msg.contains("grid"));
    }

    #[test]
    fn test_format_daily_report_no_trades() {
        let report = DailyReport {
            date: chrono::NaiveDate::from_ymd_opt(2025, 1, 15).unwrap(),
            realized_pnl: dec!(0),
            unrealized_pnl: dec!(0),
            total_trades: 0,
            winning_trades: 0,
            losing_trades: 0,
            fees_paid: dec!(0),
            portfolio_value: dec!(1000),
            drawdown_pct: dec!(0),
            strategies: vec![],
        };
        let msg = format_daily_report(&report);
        assert!(msg.contains("Win Rate: N/A"));
    }
}
