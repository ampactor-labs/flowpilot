//! Historical data sources for backtesting.
//!
//! Provides traits and implementations for loading historical market data
//! from various sources (CSV files, databases, APIs).

use chrono::{DateTime, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

/// Error type for data source operations.
///
/// Covers I/O errors, parsing failures, and data validation issues.
#[derive(Debug, Error)]
pub enum DataSourceError {
    /// File I/O error (file not found, permission denied, etc.).
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    /// CSV parsing error (malformed rows, missing columns, etc.).
    #[error("CSV parse error: {0}")]
    Csv(#[from] csv::Error),
    /// Data validation error (invalid timestamps, negative prices, etc.).
    #[error("Invalid data: {0}")]
    InvalidData(String),
    /// No data points exist for the requested time range.
    #[error("No data available for the requested time range")]
    NoData,
}

/// Result type alias for data source operations.
pub type DataSourceResult<T> = Result<T, DataSourceError>;

/// A single historical price tick representing market data at a point in time.
///
/// This is the fundamental unit of historical data for backtesting. Each tick
/// represents the market state at a specific timestamp. At minimum, it contains
/// a price and timestamp; optionally it includes bid/ask spread and volume.
///
/// # Example
///
/// ```rust,ignore
/// use chrono::Utc;
/// use rust_decimal_macros::dec;
///
/// // Simple tick with just price
/// let tick = HistoricalTick::simple(Utc::now(), dec!(42000));
///
/// // Tick with order book data
/// let tick = HistoricalTick::with_book(Utc::now(), dec!(42000), dec!(41999), dec!(42001));
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoricalTick {
    /// The timestamp when this price was observed.
    pub timestamp: DateTime<Utc>,
    /// The price (typically last trade price or mid price).
    pub price: Decimal,
    /// Best bid price (optional).
    pub bid: Option<Decimal>,
    /// Best ask price (optional).
    pub ask: Option<Decimal>,
    /// Trading volume at this tick (optional).
    pub volume: Option<Decimal>,
}

impl HistoricalTick {
    /// Creates a tick with just price and timestamp.
    ///
    /// Use this when you only have price data without order book information.
    ///
    /// # Arguments
    /// * `timestamp` - When the price was observed
    /// * `price` - The observed price
    pub fn simple(timestamp: DateTime<Utc>, price: Decimal) -> Self {
        Self {
            timestamp,
            price,
            bid: None,
            ask: None,
            volume: None,
        }
    }

    /// Creates a tick with full order book data.
    ///
    /// Use this when you have bid/ask spread information, which enables
    /// more realistic simulation of market orders and slippage.
    ///
    /// # Arguments
    /// * `timestamp` - When the price was observed
    /// * `price` - The mid price (or last trade price)
    /// * `bid` - Best bid price
    /// * `ask` - Best ask price
    pub fn with_book(timestamp: DateTime<Utc>, price: Decimal, bid: Decimal, ask: Decimal) -> Self {
        Self {
            timestamp,
            price,
            bid: Some(bid),
            ask: Some(ask),
            volume: None,
        }
    }
}

/// OHLCV (Open-High-Low-Close-Volume) candle data for a time period.
///
/// Candles aggregate price action over a time interval (e.g., 1 minute, 1 hour).
/// This is the most common format for historical price data from exchanges.
///
/// # Example
///
/// ```rust,ignore
/// let candle = Candle {
///     timestamp: Utc::now(),
///     open: dec!(42000),
///     high: dec!(42500),
///     low: dec!(41800),
///     close: dec!(42300),
///     volume: dec!(1500),
/// };
///
/// // Convert to ticks for simulation
/// let ticks = candle.to_ticks();
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candle {
    /// Start timestamp of the candle period.
    pub timestamp: DateTime<Utc>,
    /// Opening price at the start of the period.
    pub open: Decimal,
    /// Highest price during the period.
    pub high: Decimal,
    /// Lowest price during the period.
    pub low: Decimal,
    /// Closing price at the end of the period.
    pub close: Decimal,
    /// Total trading volume during the period.
    pub volume: Decimal,
}

impl Candle {
    /// Converts the candle to a sequence of ticks for simulation.
    ///
    /// This creates four ticks representing the price path through the candle.
    /// The order depends on whether the candle was bullish (close >= open) or
    /// bearish (close < open):
    ///
    /// - **Bullish**: open -> low -> high -> close
    /// - **Bearish**: open -> high -> low -> close
    ///
    /// This is a simplification; real price paths are more complex, but this
    /// provides reasonable simulation behavior for grid and limit order fills.
    ///
    /// # Returns
    /// A vector of 4 [`HistoricalTick`] values representing the price path.
    pub fn to_ticks(&self) -> Vec<HistoricalTick> {
        // Simple approximation: O -> H -> L -> C (or O -> L -> H -> C based on direction)
        let going_up = self.close >= self.open;

        if going_up {
            vec![
                HistoricalTick::simple(self.timestamp, self.open),
                HistoricalTick::simple(self.timestamp, self.low),
                HistoricalTick::simple(self.timestamp, self.high),
                HistoricalTick::simple(self.timestamp, self.close),
            ]
        } else {
            vec![
                HistoricalTick::simple(self.timestamp, self.open),
                HistoricalTick::simple(self.timestamp, self.high),
                HistoricalTick::simple(self.timestamp, self.low),
                HistoricalTick::simple(self.timestamp, self.close),
            ]
        }
    }
}

/// Historical DEX quote data for arbitrage backtesting.
///
/// Represents a price quote from a specific DEX at a point in time.
/// Used to simulate cross-DEX arbitrage opportunities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DexQuote {
    /// When this quote was observed.
    pub timestamp: DateTime<Utc>,
    /// Name of the DEX (e.g., "jupiter", "raydium", "orca").
    pub dex: String,
    /// Solana mint address of the input token.
    pub input_mint: String,
    /// Solana mint address of the output token.
    pub output_mint: String,
    /// Input amount for this quote.
    pub input_amount: Decimal,
    /// Output amount received for the input.
    pub output_amount: Decimal,
    /// Effective price (output_amount / input_amount).
    pub price: Decimal,
}

/// Historical LP pool state for LP strategy backtesting.
///
/// Captures the state of a concentrated liquidity pool at a point in time,
/// including price, liquidity, and accumulated fees. Used for simulating
/// LP position performance and impermanent loss.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LpTick {
    /// When this pool state was observed.
    pub timestamp: DateTime<Utc>,
    /// Current pool price.
    pub price: Decimal,
    /// Total liquidity in the pool.
    pub liquidity: Decimal,
    /// Lower tick boundary of the active range.
    pub tick_lower: i32,
    /// Upper tick boundary of the active range.
    pub tick_upper: i32,
    /// Accumulated fee growth for token A (per unit liquidity).
    pub fee_growth_a: Decimal,
    /// Accumulated fee growth for token B (per unit liquidity).
    pub fee_growth_b: Decimal,
}

/// Trait for loading historical market data from various sources.
///
/// Implementations can load data from CSV files, databases, APIs, or other
/// sources. The backtesting framework uses this trait to abstract over the
/// data source, allowing easy switching between different data providers.
///
/// # Implementors
///
/// - [`CsvDataSource`]: Loads data from CSV files (tick or OHLCV format)
/// - (future) `DatabaseSource`: Loads from SQLite or PostgreSQL
/// - (future) `ApiSource`: Fetches from exchange APIs
pub trait HistoricalDataSource: Send + Sync {
    /// Loads price ticks within the specified time range.
    ///
    /// # Arguments
    /// * `start` - Start of the time range (inclusive)
    /// * `end` - End of the time range (inclusive)
    ///
    /// # Returns
    /// Vector of ticks sorted by timestamp, or error if no data in range.
    fn load_ticks(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> DataSourceResult<Vec<HistoricalTick>>;

    /// Loads OHLCV candles within the specified time range.
    ///
    /// # Arguments
    /// * `start` - Start of the time range (inclusive)
    /// * `end` - End of the time range (inclusive)
    ///
    /// # Returns
    /// Vector of candles sorted by timestamp, or error if no data in range.
    fn load_candles(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> DataSourceResult<Vec<Candle>>;

    /// Returns the available time range of the data source.
    ///
    /// # Returns
    /// Tuple of (earliest_timestamp, latest_timestamp) in the dataset.
    fn time_range(&self) -> DataSourceResult<(DateTime<Utc>, DateTime<Utc>)>;

    /// Returns the total number of data points (ticks) in the source.
    fn len(&self) -> usize;

    /// Returns true if the data source contains no data points.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// CSV file data source for loading historical price data.
///
/// Supports two CSV formats:
/// - **Tick data**: `timestamp,price[,bid,ask,volume]`
/// - **Candle data**: `timestamp,open,high,low,close,volume`
///
/// Timestamps can be Unix epoch seconds (e.g., `1700000000`) or ISO 8601
/// format (e.g., `2024-01-15T10:30:00Z`).
///
/// # Example
///
/// ```rust,ignore
/// // Load tick data
/// let source = CsvDataSource::from_file("prices.csv")?;
///
/// // Load candle data (automatically converts to ticks)
/// let source = CsvDataSource::from_candles_file("ohlcv.csv")?;
///
/// // Get time range
/// let (start, end) = source.time_range()?;
///
/// // Load subset of data
/// let ticks = source.load_ticks(start, end)?;
/// ```
pub struct CsvDataSource {
    /// All loaded ticks, sorted by timestamp.
    ticks: Vec<HistoricalTick>,
    /// Original candles (if loaded from candle file).
    candles: Vec<Candle>,
}

impl CsvDataSource {
    /// Loads price tick data from a CSV file.
    ///
    /// # CSV Format
    /// ```csv
    /// timestamp,price,bid,ask,volume
    /// 1700000000,42000.50,41999.00,42002.00,1500
    /// ```
    ///
    /// Only `timestamp` and `price` columns are required; others are optional.
    ///
    /// # Arguments
    /// * `path` - Path to the CSV file
    ///
    /// # Returns
    /// A new `CsvDataSource` with the loaded data.
    ///
    /// # Errors
    /// Returns error if file cannot be read, CSV is malformed, or no data found.
    pub fn from_file(path: impl AsRef<Path>) -> DataSourceResult<Self> {
        let mut reader = csv::Reader::from_path(path)?;
        let mut ticks = Vec::new();

        for result in reader.deserialize() {
            let record: CsvTickRecord = result?;
            let timestamp = parse_timestamp(&record.timestamp)?;

            ticks.push(HistoricalTick {
                timestamp,
                price: record.price,
                bid: record.bid,
                ask: record.ask,
                volume: record.volume,
            });
        }

        // Sort by timestamp
        ticks.sort_by_key(|t| t.timestamp);

        if ticks.is_empty() {
            return Err(DataSourceError::NoData);
        }

        Ok(Self {
            ticks,
            candles: Vec::new(),
        })
    }

    /// Loads OHLCV candle data from a CSV file.
    ///
    /// Candles are automatically converted to ticks for simulation.
    ///
    /// # CSV Format
    /// ```csv
    /// timestamp,open,high,low,close,volume
    /// 1700000000,42000,42500,41800,42300,50000
    /// ```
    ///
    /// # Arguments
    /// * `path` - Path to the CSV file
    ///
    /// # Returns
    /// A new `CsvDataSource` with candles converted to ticks.
    ///
    /// # Errors
    /// Returns error if file cannot be read, CSV is malformed, or no data found.
    pub fn from_candles_file(path: impl AsRef<Path>) -> DataSourceResult<Self> {
        let mut reader = csv::Reader::from_path(path)?;
        let mut candles = Vec::new();

        for result in reader.deserialize() {
            let record: CsvCandleRecord = result?;
            let timestamp = parse_timestamp(&record.timestamp)?;

            candles.push(Candle {
                timestamp,
                open: record.open,
                high: record.high,
                low: record.low,
                close: record.close,
                volume: record.volume,
            });
        }

        // Sort by timestamp
        candles.sort_by_key(|c| c.timestamp);

        if candles.is_empty() {
            return Err(DataSourceError::NoData);
        }

        // Convert candles to ticks
        let ticks: Vec<_> = candles.iter().flat_map(|c| c.to_ticks()).collect();

        Ok(Self { ticks, candles })
    }

    /// Creates a data source from in-memory tick data.
    ///
    /// Useful for testing or when data comes from a non-file source.
    ///
    /// # Arguments
    /// * `ticks` - Vector of historical ticks (will be sorted by timestamp)
    ///
    /// # Returns
    /// A new `CsvDataSource` with the provided ticks.
    ///
    /// # Errors
    /// Returns error if the tick vector is empty.
    pub fn from_ticks(ticks: Vec<HistoricalTick>) -> DataSourceResult<Self> {
        if ticks.is_empty() {
            return Err(DataSourceError::NoData);
        }

        let mut ticks = ticks;
        ticks.sort_by_key(|t| t.timestamp);

        Ok(Self {
            ticks,
            candles: Vec::new(),
        })
    }

    /// Returns all ticks in the data source.
    ///
    /// Ticks are sorted by timestamp.
    pub fn all_ticks(&self) -> &[HistoricalTick] {
        &self.ticks
    }

    /// Returns all candles in the data source.
    ///
    /// Only populated if loaded via [`from_candles_file`](Self::from_candles_file).
    pub fn all_candles(&self) -> &[Candle] {
        &self.candles
    }
}

impl HistoricalDataSource for CsvDataSource {
    fn load_ticks(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> DataSourceResult<Vec<HistoricalTick>> {
        let filtered: Vec<_> = self
            .ticks
            .iter()
            .filter(|t| t.timestamp >= start && t.timestamp <= end)
            .cloned()
            .collect();

        if filtered.is_empty() {
            return Err(DataSourceError::NoData);
        }

        Ok(filtered)
    }

    fn load_candles(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> DataSourceResult<Vec<Candle>> {
        let filtered: Vec<_> = self
            .candles
            .iter()
            .filter(|c| c.timestamp >= start && c.timestamp <= end)
            .cloned()
            .collect();

        if filtered.is_empty() {
            return Err(DataSourceError::NoData);
        }

        Ok(filtered)
    }

    fn time_range(&self) -> DataSourceResult<(DateTime<Utc>, DateTime<Utc>)> {
        if self.ticks.is_empty() {
            return Err(DataSourceError::NoData);
        }

        let start = self.ticks.first().unwrap().timestamp;
        let end = self.ticks.last().unwrap().timestamp;
        Ok((start, end))
    }

    fn len(&self) -> usize {
        self.ticks.len()
    }
}

/// Internal struct for deserializing CSV tick records.
#[derive(Debug, Deserialize)]
struct CsvTickRecord {
    timestamp: String,
    price: Decimal,
    bid: Option<Decimal>,
    ask: Option<Decimal>,
    volume: Option<Decimal>,
}

/// Internal struct for deserializing CSV candle records.
#[derive(Debug, Deserialize)]
struct CsvCandleRecord {
    timestamp: String,
    open: Decimal,
    high: Decimal,
    low: Decimal,
    close: Decimal,
    volume: Decimal,
}

/// Parses a timestamp string in various formats.
///
/// Supported formats:
/// - Unix epoch seconds (e.g., `1700000000`)
/// - ISO 8601 / RFC 3339 (e.g., `2024-01-15T10:30:00Z`)
/// - Common datetime formats (`YYYY-MM-DD HH:MM:SS`, etc.)
fn parse_timestamp(s: &str) -> DataSourceResult<DateTime<Utc>> {
    // Try Unix epoch first
    if let Ok(epoch) = s.parse::<i64>() {
        return DateTime::from_timestamp(epoch, 0)
            .ok_or_else(|| DataSourceError::InvalidData(format!("invalid epoch: {}", s)));
    }

    // Try ISO 8601
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }

    // Try common datetime formats
    let formats = [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
    ];

    for fmt in formats {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(naive.and_utc());
        }
    }

    Err(DataSourceError::InvalidData(format!(
        "cannot parse timestamp: {}",
        s
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Datelike;
    use rust_decimal_macros::dec;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_parse_timestamp_epoch() {
        let ts = parse_timestamp("1700000000").unwrap();
        assert_eq!(ts.timestamp(), 1700000000);
    }

    #[test]
    fn test_parse_timestamp_iso8601() {
        let ts = parse_timestamp("2024-01-15T10:30:00Z").unwrap();
        assert_eq!(ts.year(), 2024);
        assert_eq!(ts.month(), 1);
        assert_eq!(ts.day(), 15);
    }

    #[test]
    fn test_parse_timestamp_datetime() {
        let ts = parse_timestamp("2024-01-15 10:30:00").unwrap();
        assert_eq!(ts.year(), 2024);
    }

    #[test]
    fn test_candle_to_ticks_up() {
        let candle = Candle {
            timestamp: Utc::now(),
            open: dec!(100),
            high: dec!(110),
            low: dec!(95),
            close: dec!(105),
            volume: dec!(1000),
        };

        let ticks = candle.to_ticks();
        assert_eq!(ticks.len(), 4);
        assert_eq!(ticks[0].price, dec!(100)); // open
        assert_eq!(ticks[1].price, dec!(95)); // low (goes to low first when going up)
        assert_eq!(ticks[2].price, dec!(110)); // high
        assert_eq!(ticks[3].price, dec!(105)); // close
    }

    #[test]
    fn test_candle_to_ticks_down() {
        let candle = Candle {
            timestamp: Utc::now(),
            open: dec!(100),
            high: dec!(105),
            low: dec!(90),
            close: dec!(92),
            volume: dec!(1000),
        };

        let ticks = candle.to_ticks();
        assert_eq!(ticks.len(), 4);
        assert_eq!(ticks[0].price, dec!(100)); // open
        assert_eq!(ticks[1].price, dec!(105)); // high (goes to high first when going down)
        assert_eq!(ticks[2].price, dec!(90)); // low
        assert_eq!(ticks[3].price, dec!(92)); // close
    }

    #[test]
    fn test_csv_data_source_from_file() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "timestamp,price,bid,ask,volume").unwrap();
        writeln!(file, "1700000000,100.50,100.40,100.60,1000").unwrap();
        writeln!(file, "1700000060,101.00,100.90,101.10,1500").unwrap();

        let source = CsvDataSource::from_file(file.path()).unwrap();
        assert_eq!(source.len(), 2);

        let ticks = source.all_ticks();
        assert_eq!(ticks[0].price, dec!(100.50));
        assert_eq!(ticks[1].price, dec!(101.00));
    }

    #[test]
    fn test_csv_data_source_time_range() {
        let ticks = vec![
            HistoricalTick::simple(DateTime::from_timestamp(1700000000, 0).unwrap(), dec!(100)),
            HistoricalTick::simple(DateTime::from_timestamp(1700003600, 0).unwrap(), dec!(105)),
        ];

        let source = CsvDataSource::from_ticks(ticks).unwrap();
        let (start, end) = source.time_range().unwrap();

        assert_eq!(start.timestamp(), 1700000000);
        assert_eq!(end.timestamp(), 1700003600);
    }

    #[test]
    fn test_csv_data_source_load_ticks_filtered() {
        let ticks = vec![
            HistoricalTick::simple(DateTime::from_timestamp(1700000000, 0).unwrap(), dec!(100)),
            HistoricalTick::simple(DateTime::from_timestamp(1700001000, 0).unwrap(), dec!(101)),
            HistoricalTick::simple(DateTime::from_timestamp(1700002000, 0).unwrap(), dec!(102)),
            HistoricalTick::simple(DateTime::from_timestamp(1700003000, 0).unwrap(), dec!(103)),
        ];

        let source = CsvDataSource::from_ticks(ticks).unwrap();

        let start = DateTime::from_timestamp(1700001000, 0).unwrap();
        let end = DateTime::from_timestamp(1700002000, 0).unwrap();
        let filtered = source.load_ticks(start, end).unwrap();

        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].price, dec!(101));
        assert_eq!(filtered[1].price, dec!(102));
    }

    #[test]
    fn test_historical_tick_simple() {
        let ts = Utc::now();
        let tick = HistoricalTick::simple(ts, dec!(100));
        assert_eq!(tick.price, dec!(100));
        assert!(tick.bid.is_none());
        assert!(tick.ask.is_none());
    }

    #[test]
    fn test_historical_tick_with_book() {
        let ts = Utc::now();
        let tick = HistoricalTick::with_book(ts, dec!(100), dec!(99.9), dec!(100.1));
        assert_eq!(tick.price, dec!(100));
        assert_eq!(tick.bid, Some(dec!(99.9)));
        assert_eq!(tick.ask, Some(dec!(100.1)));
    }
}
