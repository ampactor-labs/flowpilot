use std::collections::HashMap;

use rust_decimal::Decimal;
use tracing::info;

use flowpilot_core::types::{OrderSide, Trade};

/// Real-time P&L tracking: realized (closed trades), unrealized (open positions),
/// and fees paid.
#[derive(Debug)]
pub struct PnlTracker {
    /// Realized P&L from closed trades (in quote currency).
    realized_pnl: Decimal,
    /// Total fees paid across all trades (in quote currency equivalent).
    total_fees: Decimal,
    /// Total number of trades recorded.
    total_trades: u32,
    /// Number of winning trades (positive round-trip P&L).
    winning_trades: u32,
    /// Number of losing trades (negative round-trip P&L).
    losing_trades: u32,
    /// Cost basis tracking: asset -> (total_cost, total_qty).
    cost_basis: HashMap<String, (Decimal, Decimal)>,
}

impl PnlTracker {
    pub fn new() -> Self {
        Self {
            realized_pnl: Decimal::ZERO,
            total_fees: Decimal::ZERO,
            total_trades: 0,
            winning_trades: 0,
            losing_trades: 0,
            cost_basis: HashMap::new(),
        }
    }

    /// Record a trade and update P&L state.
    pub fn record_trade(&mut self, trade: &Trade) {
        self.total_trades += 1;
        self.total_fees += trade.fee;

        match trade.side {
            OrderSide::Buy => {
                // Add to cost basis
                let entry = self
                    .cost_basis
                    .entry(trade.pair.base.clone())
                    .or_insert((Decimal::ZERO, Decimal::ZERO));
                entry.0 += trade.price * trade.quantity; // total cost
                entry.1 += trade.quantity; // total qty
            }
            OrderSide::Sell => {
                // Realize P&L
                let pnl = if let Some(basis) = self.cost_basis.get_mut(&trade.pair.base) {
                    if basis.1 > Decimal::ZERO {
                        let avg_cost = basis.0 / basis.1;
                        let trade_pnl = (trade.price - avg_cost) * trade.quantity - trade.fee;

                        // Reduce cost basis
                        let reduce_qty = trade.quantity.min(basis.1);
                        basis.0 -= avg_cost * reduce_qty;
                        basis.1 -= reduce_qty;

                        // Clean up if fully closed
                        if basis.1 <= Decimal::ZERO {
                            basis.0 = Decimal::ZERO;
                            basis.1 = Decimal::ZERO;
                        }

                        trade_pnl
                    } else {
                        // Selling without prior cost basis -- short sale
                        -trade.fee
                    }
                } else {
                    -trade.fee
                };

                self.realized_pnl += pnl;
                if pnl >= Decimal::ZERO {
                    self.winning_trades += 1;
                } else {
                    self.losing_trades += 1;
                }

                info!(
                    pair = %trade.pair,
                    trade_pnl = %pnl,
                    total_realized = %self.realized_pnl,
                    "trade P&L recorded"
                );
            }
        }
    }

    /// Calculate unrealized P&L for all open positions given current prices.
    /// `current_prices` maps base asset name to current price.
    pub fn unrealized_pnl(&self, current_prices: &HashMap<String, Decimal>) -> Decimal {
        let mut total = Decimal::ZERO;
        for (asset, (total_cost, total_qty)) in &self.cost_basis {
            if *total_qty <= Decimal::ZERO {
                continue;
            }
            if let Some(&current_price) = current_prices.get(asset) {
                let market_value = current_price * *total_qty;
                total += market_value - *total_cost;
            }
        }
        total
    }

    /// Get the total realized P&L.
    pub fn realized_pnl(&self) -> Decimal {
        self.realized_pnl
    }

    /// Get total fees paid.
    pub fn total_fees(&self) -> Decimal {
        self.total_fees
    }

    /// Get total trade count.
    pub fn total_trades(&self) -> u32 {
        self.total_trades
    }

    /// Get winning trade count.
    pub fn winning_trades(&self) -> u32 {
        self.winning_trades
    }

    /// Get losing trade count.
    pub fn losing_trades(&self) -> u32 {
        self.losing_trades
    }

    /// Get cost basis for an asset: (total_cost, total_qty).
    pub fn cost_basis(&self, asset: &str) -> (Decimal, Decimal) {
        self.cost_basis
            .get(asset)
            .copied()
            .unwrap_or((Decimal::ZERO, Decimal::ZERO))
    }

    /// Net P&L including fees.
    pub fn net_pnl(&self, current_prices: &HashMap<String, Decimal>) -> Decimal {
        self.realized_pnl + self.unrealized_pnl(current_prices)
    }
}

impl Default for PnlTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowpilot_core::types::TradePair;
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn make_trade(side: OrderSide, price: Decimal, quantity: Decimal, fee: Decimal) -> Trade {
        Trade {
            id: "t1".into(),
            order_id: "o1".into(),
            pair: TradePair::new("BTC", "USDT"),
            side,
            price,
            quantity,
            fee,
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "grid".into(),
        }
    }

    #[test]
    fn test_buy_no_realized_pnl() {
        let mut tracker = PnlTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0), dec!(5)));
        assert_eq!(tracker.realized_pnl(), dec!(0));
        assert_eq!(tracker.total_fees(), dec!(5));
        assert_eq!(tracker.total_trades(), 1);
    }

    #[test]
    fn test_buy_then_sell_realizes_pnl() {
        let mut tracker = PnlTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0), dec!(5)));
        tracker.record_trade(&make_trade(
            OrderSide::Sell,
            dec!(51000),
            dec!(1.0),
            dec!(5),
        ));
        // P&L = (51000 - 50000) * 1.0 - 5 (sell fee) = 995
        assert_eq!(tracker.realized_pnl(), dec!(995));
        assert_eq!(tracker.winning_trades(), 1);
        assert_eq!(tracker.losing_trades(), 0);
    }

    #[test]
    fn test_losing_trade() {
        let mut tracker = PnlTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0), dec!(5)));
        tracker.record_trade(&make_trade(
            OrderSide::Sell,
            dec!(49000),
            dec!(1.0),
            dec!(5),
        ));
        // P&L = (49000 - 50000) * 1.0 - 5 = -1005
        assert_eq!(tracker.realized_pnl(), dec!(-1005));
        assert_eq!(tracker.winning_trades(), 0);
        assert_eq!(tracker.losing_trades(), 1);
    }

    #[test]
    fn test_unrealized_pnl() {
        let mut tracker = PnlTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0), dec!(5)));

        let mut prices = HashMap::new();
        prices.insert("BTC".to_string(), dec!(52000));
        // Unrealized = 52000 * 1.0 - 50000 * 1.0 = 2000
        assert_eq!(tracker.unrealized_pnl(&prices), dec!(2000));
    }

    #[test]
    fn test_partial_sell() {
        let mut tracker = PnlTracker::new();
        tracker.record_trade(&make_trade(
            OrderSide::Buy,
            dec!(50000),
            dec!(2.0),
            dec!(10),
        ));
        tracker.record_trade(&make_trade(
            OrderSide::Sell,
            dec!(51000),
            dec!(1.0),
            dec!(5),
        ));
        // P&L on 1.0 sold: (51000 - 50000) * 1.0 - 5 = 995
        assert_eq!(tracker.realized_pnl(), dec!(995));

        // Remaining: 1.0 BTC at cost basis 50000
        let (cost, qty) = tracker.cost_basis("BTC");
        assert_eq!(qty, dec!(1.0));
        assert_eq!(cost, dec!(50000));
    }

    #[test]
    fn test_multiple_buys_then_sell() {
        let mut tracker = PnlTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0), dec!(5)));
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(52000), dec!(1.0), dec!(5)));
        // Avg cost = (50000 + 52000) / 2 = 51000
        tracker.record_trade(&make_trade(
            OrderSide::Sell,
            dec!(53000),
            dec!(2.0),
            dec!(10),
        ));
        // P&L = (53000 - 51000) * 2.0 - 10 = 3990
        assert_eq!(tracker.realized_pnl(), dec!(3990));
    }

    #[test]
    fn test_net_pnl() {
        let mut tracker = PnlTracker::new();
        tracker.record_trade(&make_trade(
            OrderSide::Buy,
            dec!(50000),
            dec!(2.0),
            dec!(10),
        ));
        tracker.record_trade(&make_trade(
            OrderSide::Sell,
            dec!(51000),
            dec!(1.0),
            dec!(5),
        ));

        let mut prices = HashMap::new();
        prices.insert("BTC".to_string(), dec!(52000));

        // realized = 995, unrealized on remaining 1.0: 52000 - 50000 = 2000
        let net = tracker.net_pnl(&prices);
        assert_eq!(net, dec!(995) + dec!(2000));
    }
}
