use rusqlite::{Connection, params};
use rust_decimal::Decimal;
use tracing::{debug, info};

use flowpilot_core::error::FlowpilotError;
use flowpilot_core::types::{DailyReport, OrderSide, Trade, TradePair};

/// SQLite-backed persistence for trade history and daily snapshots.
pub struct TradeStore {
    conn: Connection,
}

impl TradeStore {
    /// Open or create a SQLite database at the given path.
    pub fn open(path: &str) -> Result<Self, FlowpilotError> {
        let conn = Connection::open(path).map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let store = Self { conn };
        store.init_tables()?;
        info!(path = path, "trade store opened");
        Ok(store)
    }

    /// Create an in-memory database (for testing).
    pub fn in_memory() -> Result<Self, FlowpilotError> {
        let conn =
            Connection::open_in_memory().map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let store = Self { conn };
        store.init_tables()?;
        Ok(store)
    }

    fn init_tables(&self) -> Result<(), FlowpilotError> {
        self.conn
            .execute_batch(
                "
            CREATE TABLE IF NOT EXISTS trades (
                id TEXT PRIMARY KEY,
                order_id TEXT NOT NULL,
                base TEXT NOT NULL,
                quote TEXT NOT NULL,
                side TEXT NOT NULL,
                price TEXT NOT NULL,
                quantity TEXT NOT NULL,
                fee TEXT NOT NULL,
                fee_asset TEXT NOT NULL,
                timestamp TEXT NOT NULL,
                strategy TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS daily_snapshots (
                date TEXT PRIMARY KEY,
                realized_pnl TEXT NOT NULL,
                unrealized_pnl TEXT NOT NULL,
                total_trades INTEGER NOT NULL,
                winning_trades INTEGER NOT NULL,
                losing_trades INTEGER NOT NULL,
                fees_paid TEXT NOT NULL,
                portfolio_value TEXT NOT NULL,
                drawdown_pct TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS trade_lots (
                id TEXT PRIMARY KEY,
                asset TEXT NOT NULL,
                quantity TEXT NOT NULL,
                remaining TEXT NOT NULL,
                cost_basis TEXT NOT NULL,
                total_cost TEXT NOT NULL,
                acquired_at TEXT NOT NULL,
                source TEXT NOT NULL,
                trade_id TEXT
            );

            CREATE TABLE IF NOT EXISTS equity_snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                equity TEXT NOT NULL,
                cash TEXT NOT NULL,
                positions_value TEXT NOT NULL,
                unrealized_pnl TEXT NOT NULL,
                realized_pnl TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_trades_timestamp ON trades(timestamp);
            CREATE INDEX IF NOT EXISTS idx_trades_strategy ON trades(strategy);
            CREATE INDEX IF NOT EXISTS idx_trade_lots_asset ON trade_lots(asset);
            CREATE INDEX IF NOT EXISTS idx_trade_lots_acquired ON trade_lots(acquired_at);
            CREATE INDEX IF NOT EXISTS idx_equity_snapshots_timestamp ON equity_snapshots(timestamp);
            ",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;
        Ok(())
    }

    /// Insert a trade record.
    pub fn insert_trade(&self, trade: &Trade) -> Result<(), FlowpilotError> {
        let side_str = match trade.side {
            OrderSide::Buy => "buy",
            OrderSide::Sell => "sell",
        };

        self.conn
            .execute(
                "INSERT OR REPLACE INTO trades (id, order_id, base, quote, side, price, quantity, fee, fee_asset, timestamp, strategy)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    trade.id,
                    trade.order_id,
                    trade.pair.base,
                    trade.pair.quote,
                    side_str,
                    trade.price.to_string(),
                    trade.quantity.to_string(),
                    trade.fee.to_string(),
                    trade.fee_asset,
                    trade.timestamp.to_rfc3339(),
                    trade.strategy,
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        debug!(trade_id = %trade.id, "trade persisted");
        Ok(())
    }

    /// Insert or update a daily snapshot.
    pub fn insert_daily_snapshot(&self, report: &DailyReport) -> Result<(), FlowpilotError> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO daily_snapshots (date, realized_pnl, unrealized_pnl, total_trades, winning_trades, losing_trades, fees_paid, portfolio_value, drawdown_pct)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    report.date.to_string(),
                    report.realized_pnl.to_string(),
                    report.unrealized_pnl.to_string(),
                    report.total_trades,
                    report.winning_trades,
                    report.losing_trades,
                    report.fees_paid.to_string(),
                    report.portfolio_value.to_string(),
                    report.drawdown_pct.to_string(),
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        info!(date = %report.date, "daily snapshot persisted");
        Ok(())
    }

    /// Get all trades for a given strategy.
    pub fn get_trades_by_strategy(&self, strategy: &str) -> Result<Vec<Trade>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, order_id, base, quote, side, price, quantity, fee, fee_asset, timestamp, strategy
                 FROM trades WHERE strategy = ?1 ORDER BY timestamp ASC",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let trades = stmt
            .query_map(params![strategy], |row| {
                Ok(TradeRow {
                    id: row.get(0)?,
                    order_id: row.get(1)?,
                    base: row.get(2)?,
                    quote: row.get(3)?,
                    side: row.get::<_, String>(4)?,
                    price: row.get::<_, String>(5)?,
                    quantity: row.get::<_, String>(6)?,
                    fee: row.get::<_, String>(7)?,
                    fee_asset: row.get(8)?,
                    timestamp: row.get::<_, String>(9)?,
                    strategy: row.get(10)?,
                })
            })
            .map_err(|e| FlowpilotError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        trades.into_iter().map(|r| r.into_trade()).collect()
    }

    /// Get all trades within a date range.
    pub fn get_trades_by_date(&self, from: &str, to: &str) -> Result<Vec<Trade>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, order_id, base, quote, side, price, quantity, fee, fee_asset, timestamp, strategy
                 FROM trades WHERE timestamp >= ?1 AND timestamp <= ?2 ORDER BY timestamp ASC",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let trades = stmt
            .query_map(params![from, to], |row| {
                Ok(TradeRow {
                    id: row.get(0)?,
                    order_id: row.get(1)?,
                    base: row.get(2)?,
                    quote: row.get(3)?,
                    side: row.get::<_, String>(4)?,
                    price: row.get::<_, String>(5)?,
                    quantity: row.get::<_, String>(6)?,
                    fee: row.get::<_, String>(7)?,
                    fee_asset: row.get(8)?,
                    timestamp: row.get::<_, String>(9)?,
                    strategy: row.get(10)?,
                })
            })
            .map_err(|e| FlowpilotError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        trades.into_iter().map(|r| r.into_trade()).collect()
    }

    /// Get the count of all trades.
    pub fn trade_count(&self) -> Result<u32, FlowpilotError> {
        let count: u32 = self
            .conn
            .query_row("SELECT COUNT(*) FROM trades", [], |row| row.get(0))
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;
        Ok(count)
    }
}

/// Internal row type for mapping SQLite rows to Trade.
struct TradeRow {
    id: String,
    order_id: String,
    base: String,
    quote: String,
    side: String,
    price: String,
    quantity: String,
    fee: String,
    fee_asset: String,
    timestamp: String,
    strategy: String,
}

impl TradeRow {
    fn into_trade(self) -> Result<Trade, FlowpilotError> {
        let side = match self.side.as_str() {
            "buy" => OrderSide::Buy,
            "sell" => OrderSide::Sell,
            other => {
                return Err(FlowpilotError::Database(format!(
                    "unknown order side: {other}"
                )));
            }
        };

        let price: Decimal = self
            .price
            .parse()
            .map_err(|e| FlowpilotError::Database(format!("invalid price: {e}")))?;
        let quantity: Decimal = self
            .quantity
            .parse()
            .map_err(|e| FlowpilotError::Database(format!("invalid quantity: {e}")))?;
        let fee: Decimal = self
            .fee
            .parse()
            .map_err(|e| FlowpilotError::Database(format!("invalid fee: {e}")))?;
        let timestamp = chrono::DateTime::parse_from_rfc3339(&self.timestamp)
            .map_err(|e| FlowpilotError::Database(format!("invalid timestamp: {e}")))?
            .with_timezone(&chrono::Utc);

        Ok(Trade {
            id: self.id,
            order_id: self.order_id,
            pair: TradePair::new(self.base, self.quote),
            side,
            price,
            quantity,
            fee,
            fee_asset: self.fee_asset,
            timestamp,
            strategy: self.strategy,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rust_decimal_macros::dec;

    fn make_trade(id: &str, strategy: &str) -> Trade {
        Trade {
            id: id.into(),
            order_id: "o1".into(),
            pair: TradePair::new("BTC", "USDT"),
            side: OrderSide::Buy,
            price: dec!(50000),
            quantity: dec!(0.1),
            fee: dec!(5),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: strategy.into(),
        }
    }

    #[test]
    fn test_insert_and_count() {
        let store = TradeStore::in_memory().unwrap();
        store.insert_trade(&make_trade("t1", "grid")).unwrap();
        store.insert_trade(&make_trade("t2", "grid")).unwrap();
        assert_eq!(store.trade_count().unwrap(), 2);
    }

    #[test]
    fn test_get_trades_by_strategy() {
        let store = TradeStore::in_memory().unwrap();
        store.insert_trade(&make_trade("t1", "grid")).unwrap();
        store.insert_trade(&make_trade("t2", "arb")).unwrap();
        store.insert_trade(&make_trade("t3", "grid")).unwrap();

        let grid_trades = store.get_trades_by_strategy("grid").unwrap();
        assert_eq!(grid_trades.len(), 2);
        assert!(grid_trades.iter().all(|t| t.strategy == "grid"));
    }

    #[test]
    fn test_trade_roundtrip() {
        let store = TradeStore::in_memory().unwrap();
        let original = Trade {
            id: "rt1".into(),
            order_id: "o1".into(),
            pair: TradePair::new("ETH", "USDT"),
            side: OrderSide::Sell,
            price: dec!(3000.50),
            quantity: dec!(2.5),
            fee: dec!(1.25),
            fee_asset: "USDT".into(),
            timestamp: Utc::now(),
            strategy: "arb".into(),
        };
        store.insert_trade(&original).unwrap();

        let loaded = store.get_trades_by_strategy("arb").unwrap();
        assert_eq!(loaded.len(), 1);
        let t = &loaded[0];
        assert_eq!(t.id, "rt1");
        assert_eq!(t.pair.base, "ETH");
        assert_eq!(t.pair.quote, "USDT");
        assert_eq!(t.side, OrderSide::Sell);
        assert_eq!(t.price, dec!(3000.50));
        assert_eq!(t.quantity, dec!(2.5));
        assert_eq!(t.fee, dec!(1.25));
        assert_eq!(t.strategy, "arb");
    }

    #[test]
    fn test_insert_daily_snapshot() {
        let store = TradeStore::in_memory().unwrap();
        let report = DailyReport {
            date: chrono::NaiveDate::from_ymd_opt(2025, 1, 15).unwrap(),
            realized_pnl: dec!(100),
            unrealized_pnl: dec!(50),
            total_trades: 10,
            winning_trades: 7,
            losing_trades: 3,
            fees_paid: dec!(15),
            portfolio_value: dec!(1000),
            drawdown_pct: dec!(2.5),
            strategies: vec![],
        };
        store.insert_daily_snapshot(&report).unwrap();
    }

    #[test]
    fn test_upsert_trade() {
        let store = TradeStore::in_memory().unwrap();
        let trade = make_trade("t1", "grid");
        store.insert_trade(&trade).unwrap();
        // Insert same ID again should not error (OR REPLACE)
        store.insert_trade(&trade).unwrap();
        assert_eq!(store.trade_count().unwrap(), 1);
    }
}
