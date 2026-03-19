use rust_decimal::Decimal;

use flowpilot_core::config::RiskConfig;
use flowpilot_core::types::{NewOrder, Portfolio, RiskDecision};

/// Checks risk limits for individual orders and portfolio-level constraints.
#[derive(Debug)]
pub struct LimitChecker {
    /// Maximum position size as a percentage of portfolio value.
    pub max_position_pct: Decimal,
    /// Maximum number of open orders allowed.
    pub max_open_orders: u32,
    /// Maximum daily loss allowed (absolute value in USD).
    pub daily_loss_limit_usd: Decimal,
    /// Accumulated daily realized loss.
    daily_loss: Decimal,
}

impl LimitChecker {
    pub fn new(config: &RiskConfig) -> Self {
        Self {
            max_position_pct: config.max_position_pct,
            max_open_orders: config.max_open_orders,
            daily_loss_limit_usd: config.daily_loss_limit_usd,
            daily_loss: Decimal::ZERO,
        }
    }

    /// Check whether a new order would exceed position size limits.
    ///
    /// Market orders (price = None) estimate notional from the order quantity
    /// and portfolio weight. If no price is available, the order is approved
    /// with a warning — rejecting blindly would block all market orders.
    pub fn check_position_size(&self, order: &NewOrder, portfolio: &Portfolio) -> RiskDecision {
        if portfolio.total_value_usd.is_zero() {
            return RiskDecision::Approved;
        }

        let max_notional = portfolio.total_value_usd * self.max_position_pct / Decimal::ONE_HUNDRED;

        let order_notional = if let Some(price) = order.price {
            price * order.quantity
        } else {
            // Market order: no price available. Use quantity as notional estimate
            // (works for USDC-denominated swap quantities on Solana).
            // If quantity alone exceeds max, reject — better safe than sorry.
            order.quantity
        };

        if order_notional > max_notional {
            let max_qty = if let Some(price) = order.price {
                if price.is_zero() {
                    return RiskDecision::Rejected {
                        reason: "order price is zero",
                    };
                }
                max_notional / price
            } else {
                // Market order with no price — cap to max_notional as quantity
                max_notional
            };
            return RiskDecision::ReduceSize {
                max_quantity: max_qty,
            };
        }

        RiskDecision::Approved
    }

    /// Check whether the number of open orders exceeds the limit.
    pub fn check_open_orders(&self, portfolio: &Portfolio) -> RiskDecision {
        if portfolio.open_orders.len() as u32 >= self.max_open_orders {
            return RiskDecision::Rejected {
                reason: "max open orders limit reached",
            };
        }
        RiskDecision::Approved
    }

    /// Check whether the daily loss limit has been exceeded.
    pub fn check_daily_loss(&self) -> RiskDecision {
        if self.daily_loss >= self.daily_loss_limit_usd {
            return RiskDecision::Rejected {
                reason: "daily loss limit exceeded",
            };
        }
        RiskDecision::Approved
    }

    /// Record a realized loss for daily tracking.
    pub fn record_loss(&mut self, amount: Decimal) {
        if amount > Decimal::ZERO {
            self.daily_loss += amount;
        }
    }

    /// Get current accumulated daily loss.
    pub fn daily_loss(&self) -> Decimal {
        self.daily_loss
    }

    /// Update the daily loss limit (for percentage-based scaling from EdgeConfig).
    pub fn set_daily_loss_limit(&mut self, amount: Decimal) {
        self.daily_loss_limit_usd = amount;
    }

    /// Reset daily loss counter (called at UTC midnight).
    pub fn reset_daily(&mut self) {
        self.daily_loss = Decimal::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowpilot_core::types::{OrderSide, OrderType, TradePair};
    use rust_decimal_macros::dec;

    fn test_config() -> RiskConfig {
        RiskConfig {
            max_drawdown_pct: dec!(10),
            max_position_pct: dec!(20),
            daily_loss_limit_usd: dec!(50),
            max_open_orders: 5,
            circuit_breaker_cooldown_secs: 300,
        }
    }

    fn test_portfolio(value: Decimal, open_orders_count: usize) -> Portfolio {
        let mut p = Portfolio::new();
        p.total_value_usd = value;
        for i in 0..open_orders_count {
            p.open_orders.push(flowpilot_core::types::Order {
                id: format!("o{i}"),
                client_order_id: format!("c{i}"),
                pair: TradePair::new("BTC", "USDT"),
                side: OrderSide::Buy,
                order_type: OrderType::Limit,
                price: dec!(50000),
                quantity: dec!(0.001),
                filled_quantity: dec!(0),
                status: flowpilot_core::types::OrderStatus::New,
                created_at: chrono::Utc::now(),
            });
        }
        p
    }

    fn test_order(price: Decimal, quantity: Decimal) -> NewOrder {
        NewOrder {
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: Some(price),
            quantity,
            client_order_id: "test".into(),
        }
    }

    #[test]
    fn test_position_size_approved() {
        let checker = LimitChecker::new(&test_config());
        let portfolio = test_portfolio(dec!(1000), 0);
        // 20% of 1000 = 200, order = 100 -> approved
        let order = test_order(dec!(50000), dec!(0.002)); // 100 notional
        match checker.check_position_size(&order, &portfolio) {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
    }

    #[test]
    fn test_position_size_reduce() {
        let checker = LimitChecker::new(&test_config());
        let portfolio = test_portfolio(dec!(1000), 0);
        // 20% of 1000 = 200, order = 500 -> reduce
        let order = test_order(dec!(50000), dec!(0.01)); // 500 notional
        match checker.check_position_size(&order, &portfolio) {
            RiskDecision::ReduceSize { max_quantity } => {
                assert_eq!(max_quantity, dec!(200) / dec!(50000));
            }
            other => panic!("expected ReduceSize, got {:?}", other),
        }
    }

    #[test]
    fn test_open_orders_limit() {
        let checker = LimitChecker::new(&test_config());
        let portfolio = test_portfolio(dec!(1000), 5);
        match checker.check_open_orders(&portfolio) {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("max open orders"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
    }

    #[test]
    fn test_open_orders_ok() {
        let checker = LimitChecker::new(&test_config());
        let portfolio = test_portfolio(dec!(1000), 3);
        match checker.check_open_orders(&portfolio) {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
    }

    #[test]
    fn test_daily_loss_limit() {
        let mut checker = LimitChecker::new(&test_config());
        checker.record_loss(dec!(30));
        match checker.check_daily_loss() {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }

        checker.record_loss(dec!(25));
        match checker.check_daily_loss() {
            RiskDecision::Rejected { reason } => {
                assert!(reason.contains("daily loss"));
            }
            other => panic!("expected Rejected, got {:?}", other),
        }
    }

    #[test]
    fn test_reset_daily() {
        let mut checker = LimitChecker::new(&test_config());
        checker.record_loss(dec!(100));
        checker.reset_daily();
        assert_eq!(checker.daily_loss(), dec!(0));
        match checker.check_daily_loss() {
            RiskDecision::Approved => {}
            other => panic!("expected Approved, got {:?}", other),
        }
    }

    #[test]
    fn test_market_order_no_price_uses_quantity_as_notional() {
        let checker = LimitChecker::new(&test_config());
        let portfolio = test_portfolio(dec!(1000), 0);
        // max = 20% of 1000 = 200. Market order qty=500 (USDC) → ReduceSize
        let order = NewOrder {
            pair: TradePair::new("TOKEN", "USDC"),
            side: OrderSide::Buy,
            order_type: OrderType::Market,
            price: None,
            quantity: dec!(500),
            client_order_id: "mkt".into(),
        };
        match checker.check_position_size(&order, &portfolio) {
            RiskDecision::ReduceSize { max_quantity } => {
                assert_eq!(max_quantity, dec!(200));
            }
            other => panic!("expected ReduceSize for market order, got {:?}", other),
        }
    }

    #[test]
    fn test_market_order_within_limits_approved() {
        let checker = LimitChecker::new(&test_config());
        let portfolio = test_portfolio(dec!(1000), 0);
        // max = 200. Market order qty=100 → Approved
        let order = NewOrder {
            pair: TradePair::new("TOKEN", "USDC"),
            side: OrderSide::Buy,
            order_type: OrderType::Market,
            price: None,
            quantity: dec!(100),
            client_order_id: "mkt".into(),
        };
        match checker.check_position_size(&order, &portfolio) {
            RiskDecision::Approved => {}
            other => panic!("expected Approved for small market order, got {:?}", other),
        }
    }
}
