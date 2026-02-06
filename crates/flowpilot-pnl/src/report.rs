use rust_decimal::Decimal;

use flowpilot_core::types::{DailyReport, StrategyReport};

use crate::tracker::PnlTracker;

/// Generate a DailyReport from the current tracker state and per-strategy data.
pub fn generate_daily_report(
    date: chrono::NaiveDate,
    tracker: &PnlTracker,
    unrealized_pnl: Decimal,
    portfolio_value: Decimal,
    drawdown_pct: Decimal,
    strategy_reports: Vec<StrategyReport>,
) -> DailyReport {
    DailyReport {
        date,
        realized_pnl: tracker.realized_pnl(),
        unrealized_pnl,
        total_trades: tracker.total_trades(),
        winning_trades: tracker.winning_trades(),
        losing_trades: tracker.losing_trades(),
        fees_paid: tracker.total_fees(),
        portfolio_value,
        drawdown_pct,
        strategies: strategy_reports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowpilot_core::types::{OrderSide, StrategyState, Trade, TradePair};
    use chrono::Utc;
    use rust_decimal_macros::dec;

    #[test]
    fn test_generate_daily_report_empty() {
        let tracker = PnlTracker::new();
        let report = generate_daily_report(
            chrono::NaiveDate::from_ymd_opt(2025, 1, 15).unwrap(),
            &tracker,
            dec!(0),
            dec!(1000),
            dec!(0),
            vec![],
        );
        assert_eq!(report.total_trades, 0);
        assert_eq!(report.realized_pnl, dec!(0));
        assert_eq!(report.portfolio_value, dec!(1000));
        assert!(report.strategies.is_empty());
    }

    #[test]
    fn test_generate_daily_report_with_trades() {
        let mut tracker = PnlTracker::new();
        let buy = Trade {
            id: "t1".into(),
            order_id: "o1".into(),
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Buy,
            price: dec!(50000),
            quantity: dec!(1.0),
            fee: dec!(5),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "grid".into(),
        };
        tracker.record_trade(&buy);

        let sell = Trade {
            id: "t2".into(),
            order_id: "o2".into(),
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Sell,
            price: dec!(51000),
            quantity: dec!(1.0),
            fee: dec!(5),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "grid".into(),
        };
        tracker.record_trade(&sell);

        let strategy_reports = vec![StrategyReport {
            name: "grid".into(),
            state: StrategyState::Running,
            realized_pnl: dec!(995),
            total_trades: 2,
        }];

        let report = generate_daily_report(
            chrono::NaiveDate::from_ymd_opt(2025, 1, 15).unwrap(),
            &tracker,
            dec!(0),
            dec!(1995),
            dec!(0),
            strategy_reports,
        );

        assert_eq!(report.total_trades, 2);
        assert_eq!(report.realized_pnl, dec!(995));
        assert_eq!(report.winning_trades, 1);
        assert_eq!(report.losing_trades, 0);
        assert_eq!(report.fees_paid, dec!(10));
        assert_eq!(report.strategies.len(), 1);
        assert_eq!(report.strategies[0].name, "grid");
    }
}
