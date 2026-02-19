use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use flowpilot_core::error::FlowpilotError;

use crate::billing::PositionFeeTracker;
use crate::types::{LPPosition, PositionStatus, Protocol};

/// A position record as stored in the database.
/// This is a simplified view of LPPosition for persistence purposes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionRecord {
    /// Unique identifier.
    pub id: String,
    /// Protocol name.
    pub protocol: Protocol,
    /// Pool address.
    pub pool: String,
    /// Owner's public key.
    pub owner: String,
    /// Entry price.
    pub entry_price: Decimal,
    /// Entry timestamp.
    pub entry_time: DateTime<Utc>,
    /// Lower tick.
    pub tick_lower: i32,
    /// Upper tick.
    pub tick_upper: i32,
    /// Token A deposited.
    pub token_a_deposited: Decimal,
    /// Token B deposited.
    pub token_b_deposited: Decimal,
    /// Current status.
    pub status: DbPositionStatus,
    /// Time when position was closed (if closed).
    pub closed_at: Option<DateTime<Utc>>,
    /// Fees collected in token A (if closed).
    pub fees_collected_a: Option<Decimal>,
    /// Fees collected in token B (if closed).
    pub fees_collected_b: Option<Decimal>,
}

/// Database-specific position status (simpler than the runtime PositionStatus).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum DbPositionStatus {
    Active,
    Closed,
    Liquidated,
}

impl DbPositionStatus {
    fn as_str(&self) -> &'static str {
        match self {
            DbPositionStatus::Active => "active",
            DbPositionStatus::Closed => "closed",
            DbPositionStatus::Liquidated => "liquidated",
        }
    }

    fn from_str(s: &str) -> Result<Self, FlowpilotError> {
        match s {
            "active" => Ok(DbPositionStatus::Active),
            "closed" => Ok(DbPositionStatus::Closed),
            "liquidated" => Ok(DbPositionStatus::Liquidated),
            other => Err(FlowpilotError::Database(format!(
                "unknown position status: {other}"
            ))),
        }
    }
}

impl From<PositionStatus> for DbPositionStatus {
    fn from(status: PositionStatus) -> Self {
        match status {
            PositionStatus::Closed => DbPositionStatus::Closed,
            _ => DbPositionStatus::Active,
        }
    }
}

impl Protocol {
    fn as_str(&self) -> &'static str {
        match self {
            Protocol::Orca => "orca",
            Protocol::Raydium => "raydium",
        }
    }

    fn from_str(s: &str) -> Result<Self, FlowpilotError> {
        match s {
            "orca" => Ok(Protocol::Orca),
            "raydium" => Ok(Protocol::Raydium),
            other => Err(FlowpilotError::Database(format!(
                "unknown protocol: {other}"
            ))),
        }
    }
}

/// SQLite-backed position database.
pub struct PositionDb {
    conn: Connection,
}

impl PositionDb {
    /// Open or create a SQLite database at the given path.
    pub fn open(path: &str) -> Result<Self, FlowpilotError> {
        let conn = Connection::open(path).map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let db = Self { conn };
        db.init_tables()?;
        info!(path = path, "position database opened");
        Ok(db)
    }

    /// Create an in-memory database (for testing).
    pub fn in_memory() -> Result<Self, FlowpilotError> {
        let conn =
            Connection::open_in_memory().map_err(|e| FlowpilotError::Database(e.to_string()))?;
        let db = Self { conn };
        db.init_tables()?;
        Ok(db)
    }

    fn init_tables(&self) -> Result<(), FlowpilotError> {
        self.conn
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS lp_positions (
                    id TEXT PRIMARY KEY,
                    protocol TEXT NOT NULL,
                    pool TEXT NOT NULL,
                    owner TEXT NOT NULL,
                    entry_price TEXT NOT NULL,
                    entry_time TEXT NOT NULL,
                    tick_lower INTEGER NOT NULL,
                    tick_upper INTEGER NOT NULL,
                    token_a_deposited TEXT NOT NULL,
                    token_b_deposited TEXT NOT NULL,
                    status TEXT NOT NULL DEFAULT 'active',
                    closed_at TEXT,
                    fees_collected_a TEXT,
                    fees_collected_b TEXT
                );

                CREATE INDEX IF NOT EXISTS idx_positions_owner ON lp_positions(owner);
                CREATE INDEX IF NOT EXISTS idx_positions_status ON lp_positions(status);
                CREATE INDEX IF NOT EXISTS idx_positions_pool ON lp_positions(pool);
                CREATE INDEX IF NOT EXISTS idx_positions_protocol ON lp_positions(protocol);

                CREATE TABLE IF NOT EXISTS performance_fees (
                    position_id TEXT PRIMARY KEY,
                    total_fees_collected_a TEXT NOT NULL,
                    total_fees_collected_b TEXT NOT NULL,
                    total_performance_fees_a TEXT NOT NULL,
                    total_performance_fees_b TEXT NOT NULL,
                    last_collection_at TEXT
                );
                ",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;
        Ok(())
    }

    /// Record a new LP position being opened.
    pub fn record_position_opened(&self, position: &LPPosition) -> Result<(), FlowpilotError> {
        self.conn
            .execute(
                "INSERT INTO lp_positions (
                    id, protocol, pool, owner, entry_price, entry_time,
                    tick_lower, tick_upper, token_a_deposited, token_b_deposited, status
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    position.id,
                    position.protocol.as_str(),
                    position.pool_address,
                    position.owner,
                    position.entry_price.to_string(),
                    position.created_at.to_rfc3339(),
                    position.tick_lower,
                    position.tick_upper,
                    position.token_a_deposited.to_string(),
                    position.token_b_deposited.to_string(),
                    DbPositionStatus::Active.as_str(),
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        debug!(
            position_id = %position.id,
            pool = %position.pool_address,
            "position opened recorded"
        );
        Ok(())
    }

    /// Record a position being closed with collected fees.
    pub fn record_position_closed(
        &self,
        id: &str,
        fees: (Decimal, Decimal),
    ) -> Result<(), FlowpilotError> {
        let now = Utc::now();
        let rows_updated = self
            .conn
            .execute(
                "UPDATE lp_positions
                 SET status = ?1, closed_at = ?2, fees_collected_a = ?3, fees_collected_b = ?4
                 WHERE id = ?5 AND status = ?6",
                params![
                    DbPositionStatus::Closed.as_str(),
                    now.to_rfc3339(),
                    fees.0.to_string(),
                    fees.1.to_string(),
                    id,
                    DbPositionStatus::Active.as_str(),
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        if rows_updated == 0 {
            return Err(FlowpilotError::Database(format!(
                "position not found or already closed: {id}"
            )));
        }

        info!(
            position_id = %id,
            fees_a = %fees.0,
            fees_b = %fees.1,
            "position closed recorded"
        );
        Ok(())
    }

    /// Get a position by ID.
    pub fn get_position(&self, id: &str) -> Result<Option<PositionRecord>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, protocol, pool, owner, entry_price, entry_time,
                        tick_lower, tick_upper, token_a_deposited, token_b_deposited,
                        status, closed_at, fees_collected_a, fees_collected_b
                 FROM lp_positions WHERE id = ?1",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let result = stmt
            .query_row(params![id], |row| {
                Ok(PositionRow {
                    id: row.get(0)?,
                    protocol: row.get(1)?,
                    pool: row.get(2)?,
                    owner: row.get(3)?,
                    entry_price: row.get(4)?,
                    entry_time: row.get(5)?,
                    tick_lower: row.get(6)?,
                    tick_upper: row.get(7)?,
                    token_a_deposited: row.get(8)?,
                    token_b_deposited: row.get(9)?,
                    status: row.get(10)?,
                    closed_at: row.get(11)?,
                    fees_collected_a: row.get(12)?,
                    fees_collected_b: row.get(13)?,
                })
            })
            .optional()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        match result {
            Some(row) => Ok(Some(row.into_record()?)),
            None => Ok(None),
        }
    }

    /// Get all active positions for an owner.
    pub fn get_active_positions(&self, owner: &str) -> Result<Vec<PositionRecord>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, protocol, pool, owner, entry_price, entry_time,
                        tick_lower, tick_upper, token_a_deposited, token_b_deposited,
                        status, closed_at, fees_collected_a, fees_collected_b
                 FROM lp_positions
                 WHERE owner = ?1 AND status = ?2
                 ORDER BY entry_time DESC",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let rows = stmt
            .query_map(params![owner, DbPositionStatus::Active.as_str()], |row| {
                Ok(PositionRow {
                    id: row.get(0)?,
                    protocol: row.get(1)?,
                    pool: row.get(2)?,
                    owner: row.get(3)?,
                    entry_price: row.get(4)?,
                    entry_time: row.get(5)?,
                    tick_lower: row.get(6)?,
                    tick_upper: row.get(7)?,
                    token_a_deposited: row.get(8)?,
                    token_b_deposited: row.get(9)?,
                    status: row.get(10)?,
                    closed_at: row.get(11)?,
                    fees_collected_a: row.get(12)?,
                    fees_collected_b: row.get(13)?,
                })
            })
            .map_err(|e| FlowpilotError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        rows.into_iter().map(|r| r.into_record()).collect()
    }

    /// Get all positions for an owner (including closed).
    pub fn get_all_positions(&self, owner: &str) -> Result<Vec<PositionRecord>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, protocol, pool, owner, entry_price, entry_time,
                        tick_lower, tick_upper, token_a_deposited, token_b_deposited,
                        status, closed_at, fees_collected_a, fees_collected_b
                 FROM lp_positions
                 WHERE owner = ?1
                 ORDER BY entry_time DESC",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let rows = stmt
            .query_map(params![owner], |row| {
                Ok(PositionRow {
                    id: row.get(0)?,
                    protocol: row.get(1)?,
                    pool: row.get(2)?,
                    owner: row.get(3)?,
                    entry_price: row.get(4)?,
                    entry_time: row.get(5)?,
                    tick_lower: row.get(6)?,
                    tick_upper: row.get(7)?,
                    token_a_deposited: row.get(8)?,
                    token_b_deposited: row.get(9)?,
                    status: row.get(10)?,
                    closed_at: row.get(11)?,
                    fees_collected_a: row.get(12)?,
                    fees_collected_b: row.get(13)?,
                })
            })
            .map_err(|e| FlowpilotError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        rows.into_iter().map(|r| r.into_record()).collect()
    }

    /// Get positions by pool.
    pub fn get_positions_by_pool(&self, pool: &str) -> Result<Vec<PositionRecord>, FlowpilotError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, protocol, pool, owner, entry_price, entry_time,
                        tick_lower, tick_upper, token_a_deposited, token_b_deposited,
                        status, closed_at, fees_collected_a, fees_collected_b
                 FROM lp_positions
                 WHERE pool = ?1
                 ORDER BY entry_time DESC",
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        let rows = stmt
            .query_map(params![pool], |row| {
                Ok(PositionRow {
                    id: row.get(0)?,
                    protocol: row.get(1)?,
                    pool: row.get(2)?,
                    owner: row.get(3)?,
                    entry_price: row.get(4)?,
                    entry_time: row.get(5)?,
                    tick_lower: row.get(6)?,
                    tick_upper: row.get(7)?,
                    token_a_deposited: row.get(8)?,
                    token_b_deposited: row.get(9)?,
                    status: row.get(10)?,
                    closed_at: row.get(11)?,
                    fees_collected_a: row.get(12)?,
                    fees_collected_b: row.get(13)?,
                })
            })
            .map_err(|e| FlowpilotError::Database(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        rows.into_iter().map(|r| r.into_record()).collect()
    }

    /// Count active positions for an owner.
    pub fn count_active_positions(&self, owner: &str) -> Result<u32, FlowpilotError> {
        let count: u32 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM lp_positions WHERE owner = ?1 AND status = ?2",
                params![owner, DbPositionStatus::Active.as_str()],
                |row| row.get(0),
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;
        Ok(count)
    }

    /// Upsert a performance fee tracker record.
    pub fn upsert_fee_tracker(&self, tracker: &PositionFeeTracker) -> Result<(), FlowpilotError> {
        self.conn
            .execute(
                "INSERT INTO performance_fees
                 (position_id, total_fees_collected_a, total_fees_collected_b,
                  total_performance_fees_a, total_performance_fees_b, last_collection_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(position_id) DO UPDATE SET
                    total_fees_collected_a = excluded.total_fees_collected_a,
                    total_fees_collected_b = excluded.total_fees_collected_b,
                    total_performance_fees_a = excluded.total_performance_fees_a,
                    total_performance_fees_b = excluded.total_performance_fees_b,
                    last_collection_at = excluded.last_collection_at",
                params![
                    tracker.position_id,
                    tracker.total_fees_collected_a.to_string(),
                    tracker.total_fees_collected_b.to_string(),
                    tracker.total_performance_fees_a.to_string(),
                    tracker.total_performance_fees_b.to_string(),
                    tracker.last_collection_at.map(|dt| dt.to_rfc3339()),
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        debug!(
            position_id = %tracker.position_id,
            "performance fee tracker upserted"
        );
        Ok(())
    }

    /// Get performance fee tracker for a position.
    pub fn get_fee_tracker(
        &self,
        position_id: &str,
    ) -> Result<Option<PositionFeeTracker>, FlowpilotError> {
        let result = self
            .conn
            .query_row(
                "SELECT position_id, total_fees_collected_a, total_fees_collected_b,
                        total_performance_fees_a, total_performance_fees_b, last_collection_at
                 FROM performance_fees WHERE position_id = ?1",
                params![position_id],
                |row| {
                    let position_id: String = row.get(0)?;
                    let fees_a: String = row.get(1)?;
                    let fees_b: String = row.get(2)?;
                    let perf_a: String = row.get(3)?;
                    let perf_b: String = row.get(4)?;
                    let last_at: Option<String> = row.get(5)?;
                    Ok((position_id, fees_a, fees_b, perf_a, perf_b, last_at))
                },
            )
            .optional()
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        match result {
            Some((position_id, fees_a, fees_b, perf_a, perf_b, last_at)) => {
                let parse_dec = |s: &str, field: &str| -> Result<Decimal, FlowpilotError> {
                    s.parse()
                        .map_err(|e| FlowpilotError::Database(format!("invalid {field}: {e}")))
                };

                let last_collection_at = match last_at {
                    Some(ref s) => Some(
                        chrono::DateTime::parse_from_rfc3339(s)
                            .map_err(|e| {
                                FlowpilotError::Database(format!("invalid timestamp: {e}"))
                            })?
                            .with_timezone(&Utc),
                    ),
                    None => None,
                };

                Ok(Some(PositionFeeTracker {
                    position_id,
                    total_fees_collected_a: parse_dec(&fees_a, "total_fees_collected_a")?,
                    total_fees_collected_b: parse_dec(&fees_b, "total_fees_collected_b")?,
                    total_performance_fees_a: parse_dec(&perf_a, "total_performance_fees_a")?,
                    total_performance_fees_b: parse_dec(&perf_b, "total_performance_fees_b")?,
                    last_collection_at,
                }))
            }
            None => Ok(None),
        }
    }

    /// Mark a position as liquidated.
    pub fn mark_liquidated(&self, id: &str) -> Result<(), FlowpilotError> {
        let now = Utc::now();
        let rows_updated = self
            .conn
            .execute(
                "UPDATE lp_positions
                 SET status = ?1, closed_at = ?2
                 WHERE id = ?3 AND status = ?4",
                params![
                    DbPositionStatus::Liquidated.as_str(),
                    now.to_rfc3339(),
                    id,
                    DbPositionStatus::Active.as_str(),
                ],
            )
            .map_err(|e| FlowpilotError::Database(e.to_string()))?;

        if rows_updated == 0 {
            return Err(FlowpilotError::Database(format!(
                "position not found or already closed: {id}"
            )));
        }

        info!(position_id = %id, "position marked as liquidated");
        Ok(())
    }
}

/// Internal row type for mapping SQLite rows to PositionRecord.
struct PositionRow {
    id: String,
    protocol: String,
    pool: String,
    owner: String,
    entry_price: String,
    entry_time: String,
    tick_lower: i32,
    tick_upper: i32,
    token_a_deposited: String,
    token_b_deposited: String,
    status: String,
    closed_at: Option<String>,
    fees_collected_a: Option<String>,
    fees_collected_b: Option<String>,
}

impl PositionRow {
    fn into_record(self) -> Result<PositionRecord, FlowpilotError> {
        let parse_decimal = |s: &str, field: &str| -> Result<Decimal, FlowpilotError> {
            s.parse()
                .map_err(|e| FlowpilotError::Database(format!("invalid {field}: {e}")))
        };

        let parse_datetime = |s: &str| -> Result<DateTime<Utc>, FlowpilotError> {
            chrono::DateTime::parse_from_rfc3339(s)
                .map_err(|e| FlowpilotError::Database(format!("invalid timestamp: {e}")))
                .map(|dt| dt.with_timezone(&Utc))
        };

        let parse_optional_decimal =
            |s: Option<String>, field: &str| -> Result<Option<Decimal>, FlowpilotError> {
                match s {
                    Some(ref val) => Ok(Some(parse_decimal(val, field)?)),
                    None => Ok(None),
                }
            };

        let parse_optional_datetime =
            |s: Option<String>| -> Result<Option<DateTime<Utc>>, FlowpilotError> {
                match s {
                    Some(ref val) => Ok(Some(parse_datetime(val)?)),
                    None => Ok(None),
                }
            };

        Ok(PositionRecord {
            id: self.id,
            protocol: Protocol::from_str(&self.protocol)?,
            pool: self.pool,
            owner: self.owner,
            entry_price: parse_decimal(&self.entry_price, "entry_price")?,
            entry_time: parse_datetime(&self.entry_time)?,
            tick_lower: self.tick_lower,
            tick_upper: self.tick_upper,
            token_a_deposited: parse_decimal(&self.token_a_deposited, "token_a_deposited")?,
            token_b_deposited: parse_decimal(&self.token_b_deposited, "token_b_deposited")?,
            status: DbPositionStatus::from_str(&self.status)?,
            closed_at: parse_optional_datetime(self.closed_at)?,
            fees_collected_a: parse_optional_decimal(self.fees_collected_a, "fees_collected_a")?,
            fees_collected_b: parse_optional_decimal(self.fees_collected_b, "fees_collected_b")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn make_lp_position(id: &str, owner: &str) -> LPPosition {
        LPPosition {
            id: id.to_string(),
            protocol: Protocol::Orca,
            pool_address: "SOL/USDC".to_string(),
            owner: owner.to_string(),
            status: PositionStatus::Active,
            tick_lower: -1000,
            tick_upper: 1000,
            price_lower: dec!(100),
            price_upper: dec!(200),
            liquidity: dec!(1000),
            token_a_amount: dec!(10),
            token_b_amount: dec!(1505),
            fees_a_unclaimed: dec!(0),
            fees_b_unclaimed: dec!(0),
            fees_a_total: dec!(0),
            fees_b_total: dec!(0),
            token_a_deposited: dec!(10),
            token_b_deposited: dec!(1505),
            entry_price: dec!(150.50),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn test_db_position_status_roundtrip() {
        for status in [
            DbPositionStatus::Active,
            DbPositionStatus::Closed,
            DbPositionStatus::Liquidated,
        ] {
            let s = status.as_str();
            let parsed = DbPositionStatus::from_str(s).unwrap();
            assert_eq!(parsed, status);
        }
    }

    #[test]
    fn test_protocol_roundtrip() {
        for protocol in [Protocol::Orca, Protocol::Raydium] {
            let s = protocol.as_str();
            let parsed = Protocol::from_str(s).unwrap();
            assert_eq!(parsed, protocol);
        }
    }

    #[test]
    fn test_record_and_get_position() {
        let db = PositionDb::in_memory().unwrap();
        let position = make_lp_position("pos1", "owner123");

        db.record_position_opened(&position).unwrap();

        let loaded = db.get_position("pos1").unwrap();
        assert!(loaded.is_some());

        let record = loaded.unwrap();
        assert_eq!(record.id, "pos1");
        assert_eq!(record.protocol, Protocol::Orca);
        assert_eq!(record.pool, "SOL/USDC");
        assert_eq!(record.owner, "owner123");
        assert_eq!(record.entry_price, dec!(150.50));
        assert_eq!(record.tick_lower, -1000);
        assert_eq!(record.tick_upper, 1000);
        assert_eq!(record.status, DbPositionStatus::Active);
        assert!(record.closed_at.is_none());
    }

    #[test]
    fn test_get_nonexistent_position() {
        let db = PositionDb::in_memory().unwrap();
        let result = db.get_position("nonexistent").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_record_position_closed() {
        let db = PositionDb::in_memory().unwrap();
        let position = make_lp_position("pos2", "owner456");

        db.record_position_opened(&position).unwrap();
        db.record_position_closed("pos2", (dec!(5.5), dec!(100.25)))
            .unwrap();

        let record = db.get_position("pos2").unwrap().unwrap();
        assert_eq!(record.status, DbPositionStatus::Closed);
        assert!(record.closed_at.is_some());
        assert_eq!(record.fees_collected_a, Some(dec!(5.5)));
        assert_eq!(record.fees_collected_b, Some(dec!(100.25)));
    }

    #[test]
    fn test_close_nonexistent_position() {
        let db = PositionDb::in_memory().unwrap();
        let result = db.record_position_closed("nonexistent", (dec!(0), dec!(0)));
        assert!(result.is_err());
    }

    #[test]
    fn test_close_already_closed_position() {
        let db = PositionDb::in_memory().unwrap();
        let position = make_lp_position("pos3", "owner789");

        db.record_position_opened(&position).unwrap();
        db.record_position_closed("pos3", (dec!(1), dec!(2)))
            .unwrap();

        // Try to close again
        let result = db.record_position_closed("pos3", (dec!(3), dec!(4)));
        assert!(result.is_err());
    }

    #[test]
    fn test_get_active_positions() {
        let db = PositionDb::in_memory().unwrap();

        // Create multiple positions for same owner
        db.record_position_opened(&make_lp_position("pos4", "ownerA"))
            .unwrap();
        db.record_position_opened(&make_lp_position("pos5", "ownerA"))
            .unwrap();
        db.record_position_opened(&make_lp_position("pos6", "ownerB"))
            .unwrap();

        // Close one of ownerA's positions
        db.record_position_closed("pos4", (dec!(0), dec!(0)))
            .unwrap();

        // Get active positions for ownerA
        let active = db.get_active_positions("ownerA").unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "pos5");
    }

    #[test]
    fn test_get_all_positions() {
        let db = PositionDb::in_memory().unwrap();

        db.record_position_opened(&make_lp_position("pos7", "ownerC"))
            .unwrap();
        db.record_position_opened(&make_lp_position("pos8", "ownerC"))
            .unwrap();
        db.record_position_closed("pos7", (dec!(1), dec!(2)))
            .unwrap();

        let all = db.get_all_positions("ownerC").unwrap();
        assert_eq!(all.len(), 2);

        let active_count = all
            .iter()
            .filter(|p| p.status == DbPositionStatus::Active)
            .count();
        let closed_count = all
            .iter()
            .filter(|p| p.status == DbPositionStatus::Closed)
            .count();
        assert_eq!(active_count, 1);
        assert_eq!(closed_count, 1);
    }

    #[test]
    fn test_count_active_positions() {
        let db = PositionDb::in_memory().unwrap();

        db.record_position_opened(&make_lp_position("pos9", "ownerD"))
            .unwrap();
        db.record_position_opened(&make_lp_position("pos10", "ownerD"))
            .unwrap();
        db.record_position_opened(&make_lp_position("pos11", "ownerD"))
            .unwrap();

        assert_eq!(db.count_active_positions("ownerD").unwrap(), 3);

        db.record_position_closed("pos9", (dec!(0), dec!(0)))
            .unwrap();
        assert_eq!(db.count_active_positions("ownerD").unwrap(), 2);
    }

    #[test]
    fn test_get_positions_by_pool() {
        let db = PositionDb::in_memory().unwrap();

        let mut pos1 = make_lp_position("pos12", "ownerE");
        pos1.pool_address = "ETH/USDC".to_string();

        let mut pos2 = make_lp_position("pos13", "ownerF");
        pos2.pool_address = "ETH/USDC".to_string();

        let pos3 = make_lp_position("pos14", "ownerE"); // SOL/USDC

        db.record_position_opened(&pos1).unwrap();
        db.record_position_opened(&pos2).unwrap();
        db.record_position_opened(&pos3).unwrap();

        let eth_positions = db.get_positions_by_pool("ETH/USDC").unwrap();
        assert_eq!(eth_positions.len(), 2);

        let sol_positions = db.get_positions_by_pool("SOL/USDC").unwrap();
        assert_eq!(sol_positions.len(), 1);
    }

    #[test]
    fn test_mark_liquidated() {
        let db = PositionDb::in_memory().unwrap();
        let position = make_lp_position("pos15", "ownerG");

        db.record_position_opened(&position).unwrap();
        db.mark_liquidated("pos15").unwrap();

        let record = db.get_position("pos15").unwrap().unwrap();
        assert_eq!(record.status, DbPositionStatus::Liquidated);
        assert!(record.closed_at.is_some());
        assert!(record.fees_collected_a.is_none());
        assert!(record.fees_collected_b.is_none());
    }

    #[test]
    fn test_mark_liquidated_already_closed() {
        let db = PositionDb::in_memory().unwrap();
        let position = make_lp_position("pos16", "ownerH");

        db.record_position_opened(&position).unwrap();
        db.record_position_closed("pos16", (dec!(1), dec!(2)))
            .unwrap();

        let result = db.mark_liquidated("pos16");
        assert!(result.is_err());
    }

    #[test]
    fn test_position_roundtrip_precision() {
        let db = PositionDb::in_memory().unwrap();

        let mut position = make_lp_position("precise", "preciseOwner");
        position.protocol = Protocol::Raydium;
        position.pool_address = "BTC/USDT".to_string();
        position.entry_price = dec!(45123.456789012345);
        position.tick_lower = -887220;
        position.tick_upper = 887220;
        position.token_a_deposited = dec!(0.00001234);
        position.token_b_deposited = dec!(556.789012345678);

        db.record_position_opened(&position).unwrap();

        let record = db.get_position("precise").unwrap().unwrap();
        assert_eq!(record.protocol, Protocol::Raydium);
        assert_eq!(record.entry_price, dec!(45123.456789012345));
        assert_eq!(record.token_a_deposited, dec!(0.00001234));
        assert_eq!(record.token_b_deposited, dec!(556.789012345678));
    }

    #[test]
    fn test_duplicate_position_id() {
        let db = PositionDb::in_memory().unwrap();
        let position = make_lp_position("dup1", "ownerI");

        db.record_position_opened(&position).unwrap();

        // Try to insert same ID again
        let result = db.record_position_opened(&position);
        assert!(result.is_err());
    }

    #[test]
    fn test_fee_tracker_roundtrip() {
        let db = PositionDb::in_memory().unwrap();

        // Not found initially
        assert!(db.get_fee_tracker("pos_fee_1").unwrap().is_none());

        // Insert
        let mut tracker = PositionFeeTracker::new("pos_fee_1");
        tracker.record_collection(dec!(10), dec!(20), dec!(1), dec!(2));

        db.upsert_fee_tracker(&tracker).unwrap();

        let loaded = db.get_fee_tracker("pos_fee_1").unwrap().unwrap();
        assert_eq!(loaded.position_id, "pos_fee_1");
        assert_eq!(loaded.total_fees_collected_a, dec!(10));
        assert_eq!(loaded.total_fees_collected_b, dec!(20));
        assert_eq!(loaded.total_performance_fees_a, dec!(1));
        assert_eq!(loaded.total_performance_fees_b, dec!(2));
        assert!(loaded.last_collection_at.is_some());

        // Update
        let mut tracker2 = loaded;
        tracker2.record_collection(dec!(5), dec!(15), dec!(0.5), dec!(1.5));
        db.upsert_fee_tracker(&tracker2).unwrap();

        let reloaded = db.get_fee_tracker("pos_fee_1").unwrap().unwrap();
        assert_eq!(reloaded.total_fees_collected_a, dec!(15));
        assert_eq!(reloaded.total_fees_collected_b, dec!(35));
        assert_eq!(reloaded.total_performance_fees_a, dec!(1.5));
        assert_eq!(reloaded.total_performance_fees_b, dec!(3.5));
    }
}
