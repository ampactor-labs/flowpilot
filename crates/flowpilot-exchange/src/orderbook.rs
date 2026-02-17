use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A single price level in the order book.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceLevel {
    /// Price at this level.
    pub price: Decimal,
    /// Total quantity at this price level.
    pub quantity: Decimal,
}

/// Local order book snapshot.
#[derive(Debug, Clone)]
pub struct OrderBook {
    /// Bids sorted by price descending (best bid first).
    pub bids: BTreeMap<Decimal, Decimal>,
    /// Asks sorted by price ascending (best ask first).
    pub asks: BTreeMap<Decimal, Decimal>,
}

impl OrderBook {
    /// Create an empty order book.
    pub fn new() -> Self {
        Self {
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
        }
    }

    /// Best bid price (highest buy order).
    pub fn best_bid(&self) -> Option<Decimal> {
        self.bids.keys().next_back().copied()
    }

    /// Best ask price (lowest sell order).
    pub fn best_ask(&self) -> Option<Decimal> {
        self.asks.keys().next().copied()
    }

    /// Spread between best ask and best bid.
    pub fn spread(&self) -> Option<Decimal> {
        match (self.best_ask(), self.best_bid()) {
            (Some(ask), Some(bid)) => Some(ask - bid),
            _ => None,
        }
    }

    /// Mid price between best bid and best ask.
    pub fn mid_price(&self) -> Option<Decimal> {
        match (self.best_ask(), self.best_bid()) {
            (Some(ask), Some(bid)) => Some((ask + bid) / Decimal::TWO),
            _ => None,
        }
    }

    /// Update a bid level. If quantity is zero, remove it.
    pub fn update_bid(&mut self, price: Decimal, quantity: Decimal) {
        if quantity.is_zero() {
            self.bids.remove(&price);
        } else {
            self.bids.insert(price, quantity);
        }
    }

    /// Update an ask level. If quantity is zero, remove it.
    pub fn update_ask(&mut self, price: Decimal, quantity: Decimal) {
        if quantity.is_zero() {
            self.asks.remove(&price);
        } else {
            self.asks.insert(price, quantity);
        }
    }

    /// Clear the entire book (used before applying a snapshot).
    pub fn clear(&mut self) {
        self.bids.clear();
        self.asks.clear();
    }
}

impl Default for OrderBook {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_empty_orderbook() {
        let ob = OrderBook::new();
        assert!(ob.best_bid().is_none());
        assert!(ob.best_ask().is_none());
        assert!(ob.spread().is_none());
        assert!(ob.mid_price().is_none());
    }

    #[test]
    fn test_best_bid_ask() {
        let mut ob = OrderBook::new();
        ob.update_bid(dec!(100), dec!(1));
        ob.update_bid(dec!(99), dec!(2));
        ob.update_ask(dec!(101), dec!(1));
        ob.update_ask(dec!(102), dec!(3));

        assert_eq!(ob.best_bid(), Some(dec!(100)));
        assert_eq!(ob.best_ask(), Some(dec!(101)));
        assert_eq!(ob.spread(), Some(dec!(1)));
        assert_eq!(ob.mid_price(), Some(dec!(100.5)));
    }

    #[test]
    fn test_update_removes_zero_quantity() {
        let mut ob = OrderBook::new();
        ob.update_bid(dec!(100), dec!(5));
        assert_eq!(ob.bids.len(), 1);

        ob.update_bid(dec!(100), dec!(0));
        assert_eq!(ob.bids.len(), 0);
        assert!(ob.best_bid().is_none());
    }

    #[test]
    fn test_clear() {
        let mut ob = OrderBook::new();
        ob.update_bid(dec!(100), dec!(1));
        ob.update_ask(dec!(101), dec!(1));
        ob.clear();
        assert!(ob.bids.is_empty());
        assert!(ob.asks.is_empty());
    }
}
