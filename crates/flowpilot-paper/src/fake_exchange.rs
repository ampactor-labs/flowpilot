use async_trait::async_trait;
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, mpsc};
use tracing::{debug, info};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::traits::Exchange;
use flowpilot_core::types::*;

use crate::simulator::OrderMatcher;

/// Paper trading exchange that simulates order execution against real price feeds.
///
/// Uses a real exchange connection for price data but executes all orders locally
/// in memory with simulated balances.
pub struct PaperExchange {
    /// The real exchange used only for price data.
    price_source: Arc<dyn Exchange>,
    /// Simulated account balances.
    balances: RwLock<HashMap<String, Decimal>>,
    /// Order matching engine.
    matcher: Mutex<OrderMatcher>,
    /// Current prices cache.
    current_prices: RwLock<HashMap<String, Decimal>>,
    /// User data event senders for active subscriptions.
    user_data_senders: Mutex<Vec<mpsc::Sender<UserDataEvent>>>,
}

impl PaperExchange {
    pub fn new(
        price_source: Arc<dyn Exchange>,
        initial_balances: HashMap<String, Decimal>,
    ) -> Self {
        Self {
            price_source,
            balances: RwLock::new(initial_balances),
            matcher: Mutex::new(OrderMatcher::new(Decimal::new(5, 0))), // 5 bps slippage
            current_prices: RwLock::new(HashMap::new()),
            user_data_senders: Mutex::new(Vec::new()),
        }
    }

    /// Get the current simulated price for a pair symbol.
    async fn current_price(&self, pair: &TradePair) -> Result<Decimal, FlowpilotError> {
        let symbol = pair.symbol();
        if let Some(price) = self.current_prices.read().await.get(&symbol).copied() {
            return Ok(price);
        }
        let ticker = self.price_source.get_ticker(pair).await?;
        self.current_prices
            .write()
            .await
            .insert(symbol, ticker.last);
        Ok(ticker.last)
    }

    /// Deduct balance for a buy order (lock quote currency).
    async fn lock_balance_for_order(&self, order: &NewOrder) -> Result<(), FlowpilotError> {
        let mut balances = self.balances.write().await;
        match order.side {
            OrderSide::Buy => {
                let price = order.price.unwrap_or(
                    self.current_prices
                        .read()
                        .await
                        .get(&order.pair.symbol())
                        .copied()
                        .unwrap_or(Decimal::ZERO),
                );
                let cost = price * order.quantity;
                let available = balances
                    .get(&order.pair.quote)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                if available < cost {
                    return Err(FlowpilotError::InsufficientBalance {
                        asset: order.pair.quote.clone(),
                        needed: cost,
                        available,
                    });
                }
                *balances
                    .entry(order.pair.quote.clone())
                    .or_insert(Decimal::ZERO) -= cost;
            }
            OrderSide::Sell => {
                let available = balances
                    .get(&order.pair.base)
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                if available < order.quantity {
                    return Err(FlowpilotError::InsufficientBalance {
                        asset: order.pair.base.clone(),
                        needed: order.quantity,
                        available,
                    });
                }
                *balances
                    .entry(order.pair.base.clone())
                    .or_insert(Decimal::ZERO) -= order.quantity;
            }
        }
        Ok(())
    }

    /// Credit balance after a trade fills.
    async fn credit_trade(&self, trade: &Trade) {
        let mut balances = self.balances.write().await;
        match trade.side {
            OrderSide::Buy => {
                // Received base asset
                *balances
                    .entry(trade.pair.base.clone())
                    .or_insert(Decimal::ZERO) += trade.quantity;
            }
            OrderSide::Sell => {
                // Received quote asset
                let proceeds = trade.price * trade.quantity - trade.fee;
                *balances
                    .entry(trade.pair.quote.clone())
                    .or_insert(Decimal::ZERO) += proceeds;
            }
        }
    }

    /// Refund locked balance when an order is cancelled.
    async fn refund_cancelled_order(&self, order: &Order) {
        let mut balances = self.balances.write().await;
        let remaining = order.quantity - order.filled_quantity;
        match order.side {
            OrderSide::Buy => {
                let refund = order.price * remaining;
                *balances
                    .entry(order.pair.quote.clone())
                    .or_insert(Decimal::ZERO) += refund;
            }
            OrderSide::Sell => {
                *balances
                    .entry(order.pair.base.clone())
                    .or_insert(Decimal::ZERO) += remaining;
            }
        }
    }

    /// Send a user data event to all active subscribers.
    async fn emit_user_event(&self, event: UserDataEvent) {
        let senders = self.user_data_senders.lock().await;
        for sender in senders.iter() {
            let _ = sender.send(event.clone()).await;
        }
    }
}

#[async_trait]
impl Exchange for PaperExchange {
    async fn get_balance(&self, asset: &str) -> Result<Decimal, FlowpilotError> {
        Ok(self
            .balances
            .read()
            .await
            .get(asset)
            .copied()
            .unwrap_or(Decimal::ZERO))
    }

    async fn get_ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError> {
        let ticker = self.price_source.get_ticker(pair).await?;
        self.current_prices
            .write()
            .await
            .insert(pair.symbol(), ticker.last);
        Ok(ticker)
    }

    async fn place_order(&self, order: &NewOrder) -> Result<OrderResult, FlowpilotError> {
        self.lock_balance_for_order(order).await?;

        let current_price = self.current_price(&order.pair).await?;
        let (result, trades) = self.matcher.lock().await.submit_order(order, current_price);

        for trade in &trades {
            self.credit_trade(trade).await;
            debug!(
                order_id = %trade.order_id,
                side = ?trade.side,
                price = %trade.price,
                qty = %trade.quantity,
                "paper trade executed"
            );
        }

        if result.status == OrderStatus::Filled {
            let filled_order = Order {
                id: result.order_id.clone(),
                client_order_id: result.client_order_id.clone(),
                pair: order.pair.clone(),
                side: order.side,
                order_type: order.order_type,
                price: result.filled_price.unwrap_or(current_price),
                quantity: order.quantity,
                filled_quantity: result.filled_quantity,
                status: OrderStatus::Filled,
                created_at: chrono::Utc::now(),
            };
            self.emit_user_event(UserDataEvent::OrderUpdate(filled_order))
                .await;
        }

        info!(
            order_id = %result.order_id,
            status = ?result.status,
            "paper order submitted"
        );

        Ok(result)
    }

    async fn cancel_order(&self, pair: &TradePair, order_id: &str) -> Result<(), FlowpilotError> {
        let mut matcher = self.matcher.lock().await;
        let open = matcher.open_orders_for_pair(pair);
        let order = open.iter().find(|o| o.id == order_id).cloned();

        if matcher.cancel_order(order_id) {
            if let Some(order) = order {
                self.refund_cancelled_order(&order).await;
            }
            debug!(order_id, "paper order cancelled");
            Ok(())
        } else {
            Err(FlowpilotError::Exchange(format!(
                "order {order_id} not found"
            )))
        }
    }

    async fn get_open_orders(&self, pair: &TradePair) -> Result<Vec<Order>, FlowpilotError> {
        Ok(self.matcher.lock().await.open_orders_for_pair(pair))
    }

    async fn subscribe_price(&self, pair: &TradePair) -> Result<PriceStream, FlowpilotError> {
        // Use the real exchange for price data
        let mut real_stream = self.price_source.subscribe_price(pair).await?;

        let (tx, rx) = mpsc::channel(256);
        let matcher = self.matcher.lock().await;
        // We can't hold the lock across the spawn, so we'll use a separate approach
        drop(matcher);

        let price_source = Arc::clone(&self.price_source);
        let pair = pair.clone();
        let current_prices = self.current_prices.read().await.clone();
        drop(current_prices);

        // Forward price data and check fills
        // Note: In a full implementation this would also trigger fill checks.
        // For simplicity, fills are checked on each place_order call.
        tokio::spawn(async move {
            while let Some(ticker) = real_stream.recv().await {
                if tx.send(ticker).await.is_err() {
                    break;
                }
            }
            let _ = price_source;
            let _ = pair;
        });

        Ok(rx)
    }

    async fn subscribe_user_data(&self) -> Result<UserDataStream, FlowpilotError> {
        let (tx, rx) = mpsc::channel(256);
        self.user_data_senders.lock().await.push(tx);
        Ok(rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    struct MockPriceSource;

    #[async_trait]
    impl Exchange for MockPriceSource {
        async fn get_balance(&self, _asset: &str) -> Result<Decimal, FlowpilotError> {
            Ok(Decimal::ZERO)
        }
        async fn get_ticker(&self, pair: &TradePair) -> Result<TickerPrice, FlowpilotError> {
            Ok(TickerPrice {
                pair: pair.clone(),
                bid: dec!(50000),
                ask: dec!(50010),
                last: dec!(50005),
                timestamp: chrono::Utc::now(),
            })
        }
        async fn place_order(&self, _order: &NewOrder) -> Result<OrderResult, FlowpilotError> {
            unreachable!("price source should not place orders")
        }
        async fn cancel_order(
            &self,
            _pair: &TradePair,
            _order_id: &str,
        ) -> Result<(), FlowpilotError> {
            unreachable!()
        }
        async fn get_open_orders(&self, _pair: &TradePair) -> Result<Vec<Order>, FlowpilotError> {
            unreachable!()
        }
        async fn subscribe_price(&self, _pair: &TradePair) -> Result<PriceStream, FlowpilotError> {
            let (_tx, rx) = mpsc::channel(1);
            Ok(rx)
        }
        async fn subscribe_user_data(&self) -> Result<UserDataStream, FlowpilotError> {
            let (_tx, rx) = mpsc::channel(1);
            Ok(rx)
        }
    }

    fn make_paper_exchange() -> PaperExchange {
        let mut balances = HashMap::new();
        balances.insert("USDT".into(), dec!(10000));
        balances.insert("BTC".into(), dec!(0.1));
        PaperExchange::new(Arc::new(MockPriceSource), balances)
    }

    #[tokio::test]
    async fn test_get_balance() {
        let exchange = make_paper_exchange();
        assert_eq!(exchange.get_balance("USDT").await.unwrap(), dec!(10000));
        assert_eq!(exchange.get_balance("BTC").await.unwrap(), dec!(0.1));
        assert_eq!(exchange.get_balance("ETH").await.unwrap(), Decimal::ZERO);
    }

    #[tokio::test]
    async fn test_get_ticker() {
        let exchange = make_paper_exchange();
        let pair = TradePair::new("BTC", "USDT");
        let ticker = exchange.get_ticker(&pair).await.unwrap();
        assert_eq!(ticker.last, dec!(50005));
    }

    #[tokio::test]
    async fn test_place_market_buy() {
        let exchange = make_paper_exchange();
        let pair = TradePair::new("BTC", "USDT");

        // Fetch ticker first to populate current_prices
        let _ = exchange.get_ticker(&pair).await;

        let order = NewOrder {
            pair: pair.clone(),
            side: OrderSide::Buy,
            order_type: OrderType::Market,
            price: None,
            quantity: dec!(0.01),
            client_order_id: "test-buy".into(),
        };

        let result = exchange.place_order(&order).await.unwrap();
        assert_eq!(result.status, OrderStatus::Filled);

        // BTC balance should increase
        let btc = exchange.get_balance("BTC").await.unwrap();
        assert!(btc > dec!(0.1));
    }

    #[tokio::test]
    async fn test_place_market_sell() {
        let exchange = make_paper_exchange();
        let pair = TradePair::new("BTC", "USDT");
        let _ = exchange.get_ticker(&pair).await;

        let order = NewOrder {
            pair: pair.clone(),
            side: OrderSide::Sell,
            order_type: OrderType::Market,
            price: None,
            quantity: dec!(0.01),
            client_order_id: "test-sell".into(),
        };

        let result = exchange.place_order(&order).await.unwrap();
        assert_eq!(result.status, OrderStatus::Filled);

        let btc = exchange.get_balance("BTC").await.unwrap();
        assert_eq!(btc, dec!(0.09));
    }

    #[tokio::test]
    async fn test_insufficient_balance() {
        let exchange = make_paper_exchange();
        let pair = TradePair::new("BTC", "USDT");
        let _ = exchange.get_ticker(&pair).await;

        let order = NewOrder {
            pair,
            side: OrderSide::Sell,
            order_type: OrderType::Market,
            price: None,
            quantity: dec!(1.0), // More than we have
            client_order_id: "test-too-much".into(),
        };

        let result = exchange.place_order(&order).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_place_and_cancel_limit() {
        let exchange = make_paper_exchange();
        let pair = TradePair::new("BTC", "USDT");
        let _ = exchange.get_ticker(&pair).await;

        let order = NewOrder {
            pair: pair.clone(),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(dec!(40000)),
            quantity: dec!(0.01),
            client_order_id: "test-limit".into(),
        };

        let result = exchange.place_order(&order).await.unwrap();
        assert_eq!(result.status, OrderStatus::New);

        let open = exchange.get_open_orders(&pair).await.unwrap();
        assert_eq!(open.len(), 1);

        exchange
            .cancel_order(&pair, &result.order_id)
            .await
            .unwrap();
        let open = exchange.get_open_orders(&pair).await.unwrap();
        assert!(open.is_empty());
    }
}
