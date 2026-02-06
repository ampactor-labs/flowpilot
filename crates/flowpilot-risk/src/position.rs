use std::collections::HashMap;

use rust_decimal::Decimal;

use flowpilot_core::types::{OrderSide, Trade, TradePair};

/// Tracks open positions per asset and total exposure.
#[derive(Debug, Clone)]
pub struct PositionTracker {
    /// Net position quantity per asset (positive = long, negative = short).
    positions: HashMap<String, Decimal>,
    /// Average entry price per asset.
    avg_entry_prices: HashMap<String, Decimal>,
    /// Total notional exposure across all positions.
    total_exposure: Decimal,
}

impl PositionTracker {
    pub fn new() -> Self {
        Self {
            positions: HashMap::new(),
            avg_entry_prices: HashMap::new(),
            total_exposure: Decimal::ZERO,
        }
    }

    /// Update position after a trade executes.
    pub fn record_trade(&mut self, trade: &Trade) {
        let asset = &trade.pair.base;
        let current_qty = self.positions.get(asset).copied().unwrap_or(Decimal::ZERO);
        let current_avg = self
            .avg_entry_prices
            .get(asset)
            .copied()
            .unwrap_or(Decimal::ZERO);

        match trade.side {
            OrderSide::Buy => {
                let new_qty = current_qty + trade.quantity;
                // Update weighted average entry price
                if new_qty != Decimal::ZERO {
                    let new_avg =
                        (current_avg * current_qty + trade.price * trade.quantity) / new_qty;
                    self.avg_entry_prices.insert(asset.clone(), new_avg);
                }
                self.positions.insert(asset.clone(), new_qty);
            }
            OrderSide::Sell => {
                let new_qty = current_qty - trade.quantity;
                if new_qty <= Decimal::ZERO {
                    // Position closed or flipped
                    self.positions.insert(asset.clone(), new_qty);
                    if new_qty == Decimal::ZERO {
                        self.avg_entry_prices.remove(asset);
                    } else {
                        // Flipped to short -- use trade price as new avg
                        self.avg_entry_prices.insert(asset.clone(), trade.price);
                    }
                } else {
                    // Partial close, avg entry stays the same
                    self.positions.insert(asset.clone(), new_qty);
                }
            }
        }

        self.recalculate_exposure();
    }

    /// Get position quantity for a given asset.
    pub fn position_qty(&self, asset: &str) -> Decimal {
        self.positions.get(asset).copied().unwrap_or(Decimal::ZERO)
    }

    /// Get average entry price for a given asset.
    pub fn avg_entry_price(&self, asset: &str) -> Decimal {
        self.avg_entry_prices
            .get(asset)
            .copied()
            .unwrap_or(Decimal::ZERO)
    }

    /// Get total notional exposure (sum of abs(position) * avg_entry_price).
    pub fn total_exposure(&self) -> Decimal {
        self.total_exposure
    }

    /// Get the notional exposure for a specific pair.
    pub fn pair_exposure(&self, pair: &TradePair) -> Decimal {
        let qty = self.position_qty(&pair.base).abs();
        let price = self.avg_entry_price(&pair.base);
        qty * price
    }

    /// Reset all positions (e.g. after full liquidation).
    pub fn clear(&mut self) {
        self.positions.clear();
        self.avg_entry_prices.clear();
        self.total_exposure = Decimal::ZERO;
    }

    fn recalculate_exposure(&mut self) {
        self.total_exposure = self
            .positions
            .iter()
            .map(|(asset, qty)| {
                let price = self
                    .avg_entry_prices
                    .get(asset)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                qty.abs() * price
            })
            .sum();
    }
}

impl Default for PositionTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn make_trade(side: OrderSide, price: Decimal, quantity: Decimal) -> Trade {
        Trade {
            id: "t1".into(),
            order_id: "o1".into(),
            pair: TradePair::new("BTC", "USDT"),
            side,
            price,
            quantity,
            fee: dec!(0.01),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "test".into(),
        }
    }

    #[test]
    fn test_buy_updates_position() {
        let mut tracker = PositionTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0)));
        assert_eq!(tracker.position_qty("BTC"), dec!(1.0));
        assert_eq!(tracker.avg_entry_price("BTC"), dec!(50000));
        assert_eq!(tracker.total_exposure(), dec!(50000));
    }

    #[test]
    fn test_buy_then_sell_closes_position() {
        let mut tracker = PositionTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0)));
        tracker.record_trade(&make_trade(OrderSide::Sell, dec!(51000), dec!(1.0)));
        assert_eq!(tracker.position_qty("BTC"), dec!(0));
        assert_eq!(tracker.total_exposure(), dec!(0));
    }

    #[test]
    fn test_multiple_buys_average_price() {
        let mut tracker = PositionTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0)));
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(52000), dec!(1.0)));
        assert_eq!(tracker.position_qty("BTC"), dec!(2.0));
        assert_eq!(tracker.avg_entry_price("BTC"), dec!(51000));
    }

    #[test]
    fn test_partial_sell_keeps_avg() {
        let mut tracker = PositionTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(2.0)));
        tracker.record_trade(&make_trade(OrderSide::Sell, dec!(55000), dec!(1.0)));
        assert_eq!(tracker.position_qty("BTC"), dec!(1.0));
        assert_eq!(tracker.avg_entry_price("BTC"), dec!(50000));
    }

    #[test]
    fn test_pair_exposure() {
        let mut tracker = PositionTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(0.5)));
        let pair = TradePair::new("BTC", "USDT");
        assert_eq!(tracker.pair_exposure(&pair), dec!(25000));
    }

    #[test]
    fn test_clear() {
        let mut tracker = PositionTracker::new();
        tracker.record_trade(&make_trade(OrderSide::Buy, dec!(50000), dec!(1.0)));
        tracker.clear();
        assert_eq!(tracker.position_qty("BTC"), dec!(0));
        assert_eq!(tracker.total_exposure(), dec!(0));
    }
}
