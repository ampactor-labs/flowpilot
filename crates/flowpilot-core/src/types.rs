//! Shared data types used throughout the flowpilot trading platform.
//!
//! All types in this module are re-exported from the crate root.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A trading pair consisting of a base asset and a quote asset.
///
/// For example, `BTC/USDT` has base `BTC` and quote `USDT`. Prices are expressed
/// as units of quote per unit of base.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct TradePair {
    /// The asset being bought or sold (e.g., "BTC").
    pub base: String,
    /// The asset used for pricing (e.g., "USDT").
    pub quote: String,
}

impl TradePair {
    /// Create a new trading pair from base and quote assets.
    ///
    /// # Arguments
    /// * `base` - Base asset symbol (e.g., "BTC", "SOL")
    /// * `quote` - Quote asset symbol (e.g., "USDT", "USDC")
    pub fn new(base: impl Into<String>, quote: impl Into<String>) -> Self {
        Self {
            base: base.into(),
            quote: quote.into(),
        }
    }

    /// Returns symbol in exchange format, e.g. "BTCUSDT"
    pub fn symbol(&self) -> String {
        format!("{}{}", self.base, self.quote)
    }
}

impl std::fmt::Display for TradePair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.base, self.quote)
    }
}

/// Direction of a trade or order.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum OrderSide {
    /// Buying the base asset with the quote asset.
    Buy,
    /// Selling the base asset for the quote asset.
    Sell,
}

/// Type of order execution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum OrderType {
    /// Limit order: executes only at the specified price or better.
    Limit,
    /// Market order: executes immediately at best available price.
    Market,
}

/// Current status of an order on the exchange.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum OrderStatus {
    /// Order accepted but not yet matched.
    New,
    /// Order partially filled, still active.
    PartiallyFilled,
    /// Order completely filled.
    Filled,
    /// Order cancelled by user or system.
    Cancelled,
    /// Order rejected by exchange (e.g., insufficient balance).
    Rejected,
}

/// Request to place a new order on an exchange.
///
/// Used as input to [`Exchange::place_order`](crate::traits::Exchange::place_order).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewOrder {
    /// The trading pair for this order.
    pub pair: TradePair,
    /// Buy or sell.
    pub side: OrderSide,
    /// Limit or market order.
    pub order_type: OrderType,
    /// Price for limit orders. `None` for market orders.
    pub price: Option<Decimal>,
    /// Quantity of base asset to buy or sell.
    pub quantity: Decimal,
    /// Client-generated order ID for tracking.
    pub client_order_id: String,
}

/// An order that exists on an exchange.
///
/// Represents both open orders and historical orders. Use [`is_active`](Order::is_active)
/// to check if the order is still working.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Order {
    /// Exchange-assigned order ID.
    pub id: String,
    /// Client-generated order ID.
    pub client_order_id: String,
    /// The trading pair.
    pub pair: TradePair,
    /// Buy or sell.
    pub side: OrderSide,
    /// Limit or market.
    pub order_type: OrderType,
    /// Order price.
    pub price: Decimal,
    /// Total quantity requested.
    pub quantity: Decimal,
    /// Quantity already filled.
    pub filled_quantity: Decimal,
    /// Current order status.
    pub status: OrderStatus,
    /// When the order was created.
    pub created_at: DateTime<Utc>,
}

impl Order {
    /// Check if order is still active (not filled or cancelled).
    pub fn is_active(&self) -> bool {
        matches!(self.status, OrderStatus::New | OrderStatus::PartiallyFilled)
    }

    /// Calculate unfilled quantity.
    pub fn remaining_quantity(&self) -> Decimal {
        self.quantity - self.filled_quantity
    }
}

/// Result of placing an order via [`Exchange::place_order`](crate::traits::Exchange::place_order).
///
/// For market orders, this may already show partial or full fills.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderResult {
    /// Exchange-assigned order ID.
    pub order_id: String,
    /// Client-generated order ID (echoed back).
    pub client_order_id: String,
    /// Order status after placement.
    pub status: OrderStatus,
    /// Quantity filled immediately (if any).
    pub filled_quantity: Decimal,
    /// Average fill price (if any fills occurred).
    pub filled_price: Option<Decimal>,
}

/// A completed trade (order fill).
///
/// One order can result in multiple trades if it fills across price levels.
/// Trades are used for P&L tracking and risk management.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trade {
    /// Exchange-assigned trade ID.
    pub id: String,
    /// The order that generated this trade.
    pub order_id: String,
    /// The trading pair.
    pub pair: TradePair,
    /// Buy or sell.
    pub side: OrderSide,
    /// Execution price.
    pub price: Decimal,
    /// Quantity filled in this trade.
    pub quantity: Decimal,
    /// Trading fee charged.
    pub fee: Decimal,
    /// Asset in which the fee was charged.
    pub fee_asset: String,
    /// When the trade executed.
    pub timestamp: DateTime<Utc>,
    /// Which strategy generated this trade.
    pub strategy: String,
}

impl Trade {
    /// Total cost/proceeds of this trade (price * quantity)
    pub fn notional(&self) -> Decimal {
        self.price * self.quantity
    }
}

/// Current price data for a trading pair.
///
/// Retrieved via [`Exchange::get_ticker`](crate::traits::Exchange::get_ticker) or
/// price subscription streams.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TickerPrice {
    /// The trading pair.
    pub pair: TradePair,
    /// Best bid (highest buy order) price.
    pub bid: Decimal,
    /// Best ask (lowest sell order) price.
    pub ask: Decimal,
    /// Last traded price.
    pub last: Decimal,
    /// When this price data was generated.
    pub timestamp: DateTime<Utc>,
}

impl TickerPrice {
    /// Calculate mid-price between bid and ask.
    pub fn mid_price(&self) -> Decimal {
        (self.bid + self.ask) / Decimal::TWO
    }

    /// Calculate bid-ask spread in absolute terms.
    pub fn spread(&self) -> Decimal {
        self.ask - self.bid
    }

    /// Calculate bid-ask spread in basis points.
    pub fn spread_bps(&self) -> Decimal {
        if self.mid_price().is_zero() {
            return Decimal::ZERO;
        }
        self.spread() / self.mid_price() * Decimal::from(10_000)
    }
}

/// Real-time account events from the exchange WebSocket.
///
/// Received via [`Exchange::subscribe_user_data`](crate::traits::Exchange::subscribe_user_data).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UserDataEvent {
    /// An order's status changed (filled, cancelled, etc.).
    OrderUpdate(Order),
    /// Account balance changed.
    BalanceUpdate {
        /// The asset whose balance changed.
        asset: String,
        /// Available balance (not in open orders).
        free: Decimal,
        /// Balance locked in open orders.
        locked: Decimal,
    },
}

/// Risk classification for a strategy.
///
/// Used by the risk gate to apply different limits to different strategies.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RiskProfile {
    /// Conservative strategy (e.g., grid trading with tight ranges).
    Low,
    /// Aggressive strategy (e.g., arbitrage, leverage).
    High,
}

/// Result of a risk check from [`RiskGate::check_order`](crate::traits::RiskGate::check_order).
#[derive(Debug, Clone, Copy)]
pub enum RiskDecision {
    /// Order is allowed to proceed.
    Approved,
    /// Order is rejected entirely.
    Rejected {
        /// Human-readable rejection reason.
        reason: &'static str,
    },
    /// Order size should be reduced before submission.
    ReduceSize {
        /// Maximum allowed quantity.
        max_quantity: Decimal,
    },
}

/// Current lifecycle state of a strategy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum StrategyState {
    /// Strategy is starting up, loading state.
    Initializing,
    /// Strategy is actively trading.
    Running,
    /// Strategy is paused (no new orders).
    Paused,
    /// Strategy has stopped cleanly.
    Stopped,
    /// Strategy encountered an error.
    Error,
}

/// Aggregated portfolio state used for risk checks and reporting.
///
/// Updated periodically by the orchestrator and passed to risk checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Portfolio {
    /// Current balances by asset (e.g., "BTC" -> 1.5).
    pub balances: HashMap<String, Decimal>,
    /// All open orders across strategies.
    pub open_orders: Vec<Order>,
    /// Total portfolio value in USDT.
    pub total_value_usdt: Decimal,
    /// Unrealized P&L from open positions.
    pub unrealized_pnl: Decimal,
    /// Realized P&L from closed trades.
    pub realized_pnl: Decimal,
    /// Highest portfolio value reached (for drawdown calc).
    pub peak_value: Decimal,
    /// Maximum drawdown percentage ever recorded.
    pub max_drawdown_pct: Decimal,
    /// Current drawdown from peak (triggers circuit breaker if too high).
    pub current_drawdown_pct: Decimal,
}

impl Portfolio {
    /// Create new empty portfolio.
    pub fn new() -> Self {
        Self {
            balances: HashMap::new(),
            open_orders: Vec::new(),
            total_value_usdt: Decimal::ZERO,
            unrealized_pnl: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
            peak_value: Decimal::ZERO,
            max_drawdown_pct: Decimal::ZERO,
            current_drawdown_pct: Decimal::ZERO,
        }
    }
}

impl Default for Portfolio {
    fn default() -> Self {
        Self::new()
    }
}

/// Severity level for alerts sent via [`Notifier`](crate::traits::Notifier).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlertSeverity {
    /// Informational (e.g., order filled).
    Info,
    /// Warning (e.g., approaching risk limit).
    Warning,
    /// Critical (e.g., circuit breaker tripped).
    Critical,
}

/// An alert to be sent via notifications.
///
/// Created with [`Alert::info`], [`Alert::warning`], or [`Alert::critical`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alert {
    /// How urgent this alert is.
    pub severity: AlertSeverity,
    /// Short title for the alert.
    pub title: String,
    /// Detailed message body.
    pub message: String,
    /// Which strategy generated this alert (if any).
    pub strategy: Option<String>,
    /// When the alert was created.
    pub timestamp: DateTime<Utc>,
}

impl Alert {
    /// Create an info-level alert.
    pub fn info(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: AlertSeverity::Info,
            title: title.into(),
            message: message.into(),
            strategy: None,
            timestamp: Utc::now(),
        }
    }

    /// Create a warning-level alert.
    pub fn warning(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: AlertSeverity::Warning,
            title: title.into(),
            message: message.into(),
            strategy: None,
            timestamp: Utc::now(),
        }
    }

    /// Create a critical-level alert.
    pub fn critical(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: AlertSeverity::Critical,
            title: title.into(),
            message: message.into(),
            strategy: None,
            timestamp: Utc::now(),
        }
    }

    /// Attach a strategy name to this alert.
    pub fn with_strategy(mut self, strategy: impl Into<String>) -> Self {
        self.strategy = Some(strategy.into());
        self
    }
}

/// Daily P&L summary sent via [`Notifier::send_daily_report`](crate::traits::Notifier::send_daily_report).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyReport {
    /// The date this report covers.
    pub date: chrono::NaiveDate,
    /// Total realized P&L for the day.
    pub realized_pnl: Decimal,
    /// Unrealized P&L at end of day.
    pub unrealized_pnl: Decimal,
    /// Number of trades executed.
    pub total_trades: u32,
    /// Trades that closed at a profit.
    pub winning_trades: u32,
    /// Trades that closed at a loss.
    pub losing_trades: u32,
    /// Total trading fees paid.
    pub fees_paid: Decimal,
    /// Portfolio value at end of day.
    pub portfolio_value: Decimal,
    /// Current drawdown percentage.
    pub drawdown_pct: Decimal,
    /// Per-strategy breakdown.
    pub strategies: Vec<StrategyReport>,
}

/// P&L breakdown for a single strategy within a [`DailyReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyReport {
    /// Strategy name (e.g., "grid", "arb").
    pub name: String,
    /// Current strategy state.
    pub state: StrategyState,
    /// Realized P&L from this strategy.
    pub realized_pnl: Decimal,
    /// Number of trades from this strategy.
    pub total_trades: u32,
}

/// Channel receiver for real-time price updates.
///
/// Returned by [`Exchange::subscribe_price`](crate::traits::Exchange::subscribe_price).
pub type PriceStream = tokio::sync::mpsc::Receiver<TickerPrice>;

/// Channel receiver for account events (order updates, balance changes).
///
/// Returned by [`Exchange::subscribe_user_data`](crate::traits::Exchange::subscribe_user_data).
pub type UserDataStream = tokio::sync::mpsc::Receiver<UserDataEvent>;

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_trade_pair_symbol() {
        let pair = TradePair::new("BTC", "USDT");
        assert_eq!(pair.symbol(), "BTCUSDT");
        assert_eq!(pair.to_string(), "BTC/USDT");
    }

    #[test]
    fn test_ticker_price_spread() {
        let ticker = TickerPrice {
            pair: TradePair::new("BTC", "USDT"),
            bid: dec!(50000.00),
            ask: dec!(50010.00),
            last: dec!(50005.00),
            timestamp: Utc::now(),
        };
        assert_eq!(ticker.spread(), dec!(10.00));
        assert_eq!(ticker.mid_price(), dec!(50005.00));
    }

    #[test]
    fn test_order_remaining_quantity() {
        let order = Order {
            id: "1".into(),
            client_order_id: "c1".into(),
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Buy,
            order_type: OrderType::Limit,
            price: dec!(50000),
            quantity: dec!(1.0),
            filled_quantity: dec!(0.3),
            status: OrderStatus::PartiallyFilled,
            created_at: Utc::now(),
        };
        assert_eq!(order.remaining_quantity(), dec!(0.7));
        assert!(order.is_active());
    }

    #[test]
    fn test_trade_notional() {
        let trade = Trade {
            id: "t1".into(),
            order_id: "o1".into(),
            pair: TradePair::new("ETH", "USDT"),
            side: OrderSide::Buy,
            price: dec!(3000),
            quantity: dec!(0.5),
            fee: dec!(0.75),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "grid".into(),
        };
        assert_eq!(trade.notional(), dec!(1500));
    }

    #[test]
    fn test_portfolio_default() {
        let p = Portfolio::default();
        assert_eq!(p.total_value_usdt, Decimal::ZERO);
        assert!(p.balances.is_empty());
    }
}
