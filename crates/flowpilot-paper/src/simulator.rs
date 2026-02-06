use chrono::Utc;
use rust_decimal::Decimal;
use std::collections::HashMap;
use tracing::debug;

use flowpilot_core::types::*;

/// Simulated order for the paper trading engine.
#[derive(Debug, Clone)]
pub struct SimulatedOrder {
    pub order: Order,
    pub remaining_quantity: Decimal,
}

/// Simple order matching engine for paper trading.
///
/// Limit orders fill when the market price crosses the order price.
/// Market orders fill immediately at the current price plus/minus slippage.
pub struct OrderMatcher {
    /// Pending limit orders indexed by order ID.
    orders: HashMap<String, SimulatedOrder>,
    /// Configurable slippage for market orders (in basis points).
    slippage_bps: Decimal,
    /// Next auto-increment order ID.
    next_id: u64,
}

impl OrderMatcher {
    pub fn new(slippage_bps: Decimal) -> Self {
        Self {
            orders: HashMap::new(),
            slippage_bps,
            next_id: 1,
        }
    }

    /// Generate a unique order ID.
    fn next_order_id(&mut self) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("paper-{id}")
    }

    /// Submit a new order. Market orders fill immediately at `current_price`.
    /// Limit orders are placed in the book for later matching.
    pub fn submit_order(
        &mut self,
        new_order: &NewOrder,
        current_price: Decimal,
    ) -> (OrderResult, Vec<Trade>) {
        let order_id = self.next_order_id();
        let mut trades = Vec::new();

        match new_order.order_type {
            OrderType::Market => {
                let fill_price = self.apply_slippage(current_price, new_order.side);
                let trade = Trade {
                    id: format!("trade-{}", self.next_id),
                    order_id: order_id.clone(),
                    pair: new_order.pair.clone(),
                    side: new_order.side,
                    price: fill_price,
                    quantity: new_order.quantity,
                    fee: self.compute_fee(fill_price, new_order.quantity),
                    fee_asset: new_order.pair.quote.clone(),
                    timestamp: Utc::now(),
                    strategy: "paper".into(),
                };
                self.next_id += 1;
                trades.push(trade);

                let result = OrderResult {
                    order_id,
                    client_order_id: new_order.client_order_id.clone(),
                    status: OrderStatus::Filled,
                    filled_quantity: new_order.quantity,
                    filled_price: Some(fill_price),
                };
                (result, trades)
            }
            OrderType::Limit => {
                let price = new_order.price.unwrap_or(current_price);
                let order = Order {
                    id: order_id.clone(),
                    client_order_id: new_order.client_order_id.clone(),
                    pair: new_order.pair.clone(),
                    side: new_order.side,
                    order_type: OrderType::Limit,
                    price,
                    quantity: new_order.quantity,
                    filled_quantity: Decimal::ZERO,
                    status: OrderStatus::New,
                    created_at: Utc::now(),
                };

                // Check if limit order fills immediately
                let fills_immediately = match new_order.side {
                    OrderSide::Buy => current_price <= price,
                    OrderSide::Sell => current_price >= price,
                };

                if fills_immediately {
                    let fill_price = price;
                    let trade = Trade {
                        id: format!("trade-{}", self.next_id),
                        order_id: order_id.clone(),
                        pair: new_order.pair.clone(),
                        side: new_order.side,
                        price: fill_price,
                        quantity: new_order.quantity,
                        fee: self.compute_fee(fill_price, new_order.quantity),
                        fee_asset: new_order.pair.quote.clone(),
                        timestamp: Utc::now(),
                        strategy: "paper".into(),
                    };
                    self.next_id += 1;
                    trades.push(trade);

                    let result = OrderResult {
                        order_id,
                        client_order_id: new_order.client_order_id.clone(),
                        status: OrderStatus::Filled,
                        filled_quantity: new_order.quantity,
                        filled_price: Some(fill_price),
                    };
                    (result, trades)
                } else {
                    self.orders.insert(
                        order_id.clone(),
                        SimulatedOrder {
                            order,
                            remaining_quantity: new_order.quantity,
                        },
                    );

                    let result = OrderResult {
                        order_id,
                        client_order_id: new_order.client_order_id.clone(),
                        status: OrderStatus::New,
                        filled_quantity: Decimal::ZERO,
                        filled_price: None,
                    };
                    (result, trades)
                }
            }
        }
    }

    /// Check all pending limit orders against a new price tick.
    /// Returns fills (trades) and user data events for matched orders.
    pub fn check_fills(&mut self, price: Decimal) -> (Vec<Trade>, Vec<UserDataEvent>) {
        let mut trades = Vec::new();
        let mut events = Vec::new();
        let mut filled_ids = Vec::new();

        for (id, sim_order) in &self.orders {
            let fills = match sim_order.order.side {
                OrderSide::Buy => price <= sim_order.order.price,
                OrderSide::Sell => price >= sim_order.order.price,
            };

            if fills {
                let fill_price = sim_order.order.price; // Limit orders fill at their price
                let trade = Trade {
                    id: format!("trade-{}", self.next_id),
                    order_id: id.clone(),
                    pair: sim_order.order.pair.clone(),
                    side: sim_order.order.side,
                    price: fill_price,
                    quantity: sim_order.remaining_quantity,
                    fee: self.compute_fee(fill_price, sim_order.remaining_quantity),
                    fee_asset: sim_order.order.pair.quote.clone(),
                    timestamp: Utc::now(),
                    strategy: "paper".into(),
                };
                self.next_id += 1;

                let filled_order = Order {
                    id: id.clone(),
                    client_order_id: sim_order.order.client_order_id.clone(),
                    pair: sim_order.order.pair.clone(),
                    side: sim_order.order.side,
                    order_type: sim_order.order.order_type,
                    price: sim_order.order.price,
                    quantity: sim_order.order.quantity,
                    filled_quantity: sim_order.order.quantity,
                    status: OrderStatus::Filled,
                    created_at: sim_order.order.created_at,
                };

                events.push(UserDataEvent::OrderUpdate(filled_order));
                trades.push(trade);
                filled_ids.push(id.clone());
            }
        }

        for id in filled_ids {
            self.orders.remove(&id);
            debug!(order_id = %id, "paper order filled");
        }

        (trades, events)
    }

    /// Cancel a pending order by ID.
    pub fn cancel_order(&mut self, order_id: &str) -> bool {
        self.orders.remove(order_id).is_some()
    }

    /// Get all pending (open) orders.
    pub fn open_orders(&self) -> Vec<Order> {
        self.orders.values().map(|so| so.order.clone()).collect()
    }

    /// Get open orders filtered by trading pair.
    pub fn open_orders_for_pair(&self, pair: &TradePair) -> Vec<Order> {
        self.orders
            .values()
            .filter(|so| so.order.pair == *pair)
            .map(|so| so.order.clone())
            .collect()
    }

    fn apply_slippage(&self, price: Decimal, side: OrderSide) -> Decimal {
        let slip = price * self.slippage_bps / Decimal::from(10_000);
        match side {
            OrderSide::Buy => price + slip,
            OrderSide::Sell => price - slip,
        }
    }

    fn compute_fee(&self, price: Decimal, quantity: Decimal) -> Decimal {
        // Simulate 0.1% taker fee
        price * quantity * Decimal::new(1, 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn test_pair() -> TradePair {
        TradePair::new("BTC", "USDT")
    }

    #[test]
    fn test_market_order_buy() {
        let mut matcher = OrderMatcher::new(dec!(10)); // 10 bps slippage
        let order = NewOrder {
            pair: test_pair(),
            side: OrderSide::Buy,
            order_type: OrderType::Market,
            price: None,
            quantity: dec!(1),
            client_order_id: "test-1".into(),
        };

        let (result, trades) = matcher.submit_order(&order, dec!(50000));
        assert_eq!(result.status, OrderStatus::Filled);
        assert_eq!(result.filled_quantity, dec!(1));
        assert_eq!(trades.len(), 1);

        // Price should be 50000 + 50000 * 10/10000 = 50050
        assert_eq!(trades[0].price, dec!(50050));
    }

    #[test]
    fn test_market_order_sell() {
        let mut matcher = OrderMatcher::new(dec!(10));
        let order = NewOrder {
            pair: test_pair(),
            side: OrderSide::Sell,
            order_type: OrderType::Market,
            price: None,
            quantity: dec!(1),
            client_order_id: "test-2".into(),
        };

        let (result, trades) = matcher.submit_order(&order, dec!(50000));
        assert_eq!(result.status, OrderStatus::Filled);
        // Price should be 50000 - 50000 * 10/10000 = 49950
        assert_eq!(trades[0].price, dec!(49950));
    }

    #[test]
    fn test_limit_order_not_filled_immediately() {
        let mut matcher = OrderMatcher::new(dec!(0));
        let order = NewOrder {
            pair: test_pair(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(49000)),
            quantity: dec!(1),
            client_order_id: "test-3".into(),
        };

        let (result, trades) = matcher.submit_order(&order, dec!(50000));
        assert_eq!(result.status, OrderStatus::New);
        assert!(trades.is_empty());
        assert_eq!(matcher.open_orders().len(), 1);
    }

    #[test]
    fn test_limit_order_fills_on_price_cross() {
        let mut matcher = OrderMatcher::new(dec!(0));
        let order = NewOrder {
            pair: test_pair(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(49000)),
            quantity: dec!(1),
            client_order_id: "test-4".into(),
        };

        matcher.submit_order(&order, dec!(50000));

        // Price drops to 49000 -> should fill
        let (trades, events) = matcher.check_fills(dec!(49000));
        assert_eq!(trades.len(), 1);
        assert_eq!(events.len(), 1);
        assert_eq!(trades[0].price, dec!(49000));
        assert!(matcher.open_orders().is_empty());
    }

    #[test]
    fn test_limit_sell_fills_on_price_rise() {
        let mut matcher = OrderMatcher::new(dec!(0));
        let order = NewOrder {
            pair: test_pair(),
            side: OrderSide::Sell,
            order_type: OrderType::Limit,
            price: Some(dec!(51000)),
            quantity: dec!(0.5),
            client_order_id: "test-5".into(),
        };

        matcher.submit_order(&order, dec!(50000));

        let (trades, _) = matcher.check_fills(dec!(51000));
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].price, dec!(51000));
    }

    #[test]
    fn test_cancel_order() {
        let mut matcher = OrderMatcher::new(dec!(0));
        let order = NewOrder {
            pair: test_pair(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(49000)),
            quantity: dec!(1),
            client_order_id: "test-6".into(),
        };

        let (result, _) = matcher.submit_order(&order, dec!(50000));
        assert!(matcher.cancel_order(&result.order_id));
        assert!(matcher.open_orders().is_empty());
    }

    #[test]
    fn test_cancel_nonexistent_order() {
        let mut matcher = OrderMatcher::new(dec!(0));
        assert!(!matcher.cancel_order("nonexistent"));
    }

    #[test]
    fn test_fee_calculation() {
        let matcher = OrderMatcher::new(dec!(0));
        let fee = matcher.compute_fee(dec!(50000), dec!(1));
        // 0.1% of 50000 = 50
        assert_eq!(fee, dec!(50));
    }

    #[test]
    fn test_limit_order_fills_immediately_if_price_crossed() {
        let mut matcher = OrderMatcher::new(dec!(0));
        let order = NewOrder {
            pair: test_pair(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(51000)),
            quantity: dec!(1),
            client_order_id: "test-7".into(),
        };

        // Buy limit at 51000 when price is 50000 -> fills immediately
        let (result, trades) = matcher.submit_order(&order, dec!(50000));
        assert_eq!(result.status, OrderStatus::Filled);
        assert_eq!(trades.len(), 1);
        assert!(matcher.open_orders().is_empty());
    }

    #[test]
    fn test_open_orders_for_pair() {
        let mut matcher = OrderMatcher::new(dec!(0));
        let btc_pair = TradePair::new("BTC", "USDT");
        let eth_pair = TradePair::new("ETH", "USDT");

        let btc_order = NewOrder {
            pair: btc_pair.clone(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(49000)),
            quantity: dec!(1),
            client_order_id: "btc-1".into(),
        };
        let eth_order = NewOrder {
            pair: eth_pair.clone(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(2900)),
            quantity: dec!(1),
            client_order_id: "eth-1".into(),
        };

        matcher.submit_order(&btc_order, dec!(50000));
        matcher.submit_order(&eth_order, dec!(3000));

        assert_eq!(matcher.open_orders_for_pair(&btc_pair).len(), 1);
        assert_eq!(matcher.open_orders_for_pair(&eth_pair).len(), 1);
        assert_eq!(matcher.open_orders().len(), 2);
    }
}
