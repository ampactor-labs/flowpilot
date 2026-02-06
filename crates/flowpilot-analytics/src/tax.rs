//! Tax lot tracking and cost basis calculation.
//!
//! Supports FIFO, LIFO, HIFO, and Specific ID methods for determining
//! which lots are disposed when selling assets.

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;
use uuid::Uuid;

/// Errors that can occur during tax calculations.
#[derive(Debug, Error)]
pub enum TaxError {
    #[error("insufficient quantity: have {available}, need {requested}")]
    InsufficientQuantity {
        available: Decimal,
        requested: Decimal,
    },
    #[error("lot not found: {0}")]
    LotNotFound(String),
    #[error("no lots available for asset: {0}")]
    NoLotsAvailable(String),
}

/// Method for selecting which tax lots to dispose.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum TaxMethod {
    /// First In, First Out - oldest lots sold first.
    #[default]
    Fifo,
    /// Last In, First Out - newest lots sold first.
    Lifo,
    /// Highest In, First Out - highest cost basis lots sold first (minimizes gains).
    Hifo,
    /// Specific identification - caller specifies which lot to sell.
    SpecificId,
}

/// A tax lot representing an acquisition of an asset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxLot {
    /// Unique identifier for this lot.
    pub id: String,
    /// Asset symbol (e.g., "SOL", "BTC").
    pub asset: String,
    /// Quantity acquired.
    pub quantity: Decimal,
    /// Remaining quantity (after partial disposals).
    pub remaining: Decimal,
    /// Cost basis per unit in quote currency.
    pub cost_basis: Decimal,
    /// Total cost basis (quantity * cost_basis + fees).
    pub total_cost: Decimal,
    /// Acquisition timestamp.
    pub acquired_at: DateTime<Utc>,
    /// Source of acquisition (e.g., "trade", "transfer", "airdrop").
    pub source: String,
    /// Associated trade ID if from a trade.
    pub trade_id: Option<String>,
}

impl TaxLot {
    /// Create a new tax lot from an acquisition.
    pub fn new(
        asset: impl Into<String>,
        quantity: Decimal,
        cost_per_unit: Decimal,
        fee: Decimal,
        acquired_at: DateTime<Utc>,
        source: impl Into<String>,
        trade_id: Option<String>,
    ) -> Self {
        let total_cost = quantity * cost_per_unit + fee;
        Self {
            id: Uuid::new_v4().to_string(),
            asset: asset.into(),
            quantity,
            remaining: quantity,
            cost_basis: cost_per_unit,
            total_cost,
            acquired_at,
            source: source.into(),
            trade_id,
        }
    }

    /// Check if this lot is fully disposed.
    pub fn is_exhausted(&self) -> bool {
        self.remaining.is_zero()
    }

    /// Get the cost basis for the remaining quantity.
    pub fn remaining_cost(&self) -> Decimal {
        if self.quantity.is_zero() {
            return Decimal::ZERO;
        }
        self.total_cost * self.remaining / self.quantity
    }
}

/// Record of a disposal (sale) matched against tax lots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Disposal {
    /// Unique identifier.
    pub id: String,
    /// Asset sold.
    pub asset: String,
    /// Quantity sold.
    pub quantity: Decimal,
    /// Proceeds per unit.
    pub proceeds_per_unit: Decimal,
    /// Total proceeds (after fees).
    pub total_proceeds: Decimal,
    /// Disposal timestamp.
    pub disposed_at: DateTime<Utc>,
    /// Associated trade ID.
    pub trade_id: Option<String>,
    /// Lot matches showing which lots were used.
    pub lot_matches: Vec<LotMatch>,
    /// Realized gain/loss.
    pub realized_gain: Decimal,
    /// Whether this is a short-term gain (held < 1 year).
    pub short_term: bool,
}

/// A match between a disposal and a specific tax lot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LotMatch {
    /// ID of the tax lot used.
    pub lot_id: String,
    /// Quantity taken from this lot.
    pub quantity: Decimal,
    /// Cost basis for this portion.
    pub cost_basis: Decimal,
    /// Holding period in days.
    pub holding_days: i64,
}

/// Annual tax report summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxReport {
    /// Tax year.
    pub year: i32,
    /// Total short-term gains (held < 1 year).
    pub short_term_gains: Decimal,
    /// Total short-term losses.
    pub short_term_losses: Decimal,
    /// Total long-term gains (held >= 1 year).
    pub long_term_gains: Decimal,
    /// Total long-term losses.
    pub long_term_losses: Decimal,
    /// Net gain/loss.
    pub net_gain: Decimal,
    /// All disposals in the year.
    pub disposals: Vec<Disposal>,
    /// Remaining unrealized lots.
    pub open_lots: Vec<TaxLot>,
}

impl TaxReport {
    /// Calculate totals from disposals.
    pub fn calculate_totals(&mut self) {
        self.short_term_gains = Decimal::ZERO;
        self.short_term_losses = Decimal::ZERO;
        self.long_term_gains = Decimal::ZERO;
        self.long_term_losses = Decimal::ZERO;

        for disposal in &self.disposals {
            if disposal.short_term {
                if disposal.realized_gain >= Decimal::ZERO {
                    self.short_term_gains += disposal.realized_gain;
                } else {
                    self.short_term_losses += disposal.realized_gain.abs();
                }
            } else if disposal.realized_gain >= Decimal::ZERO {
                self.long_term_gains += disposal.realized_gain;
            } else {
                self.long_term_losses += disposal.realized_gain.abs();
            }
        }

        self.net_gain = self.short_term_gains - self.short_term_losses + self.long_term_gains
            - self.long_term_losses;
    }
}

/// Calculator for tax lot tracking and cost basis.
pub struct TaxCalculator {
    method: TaxMethod,
    /// Tax lots by asset symbol.
    lots: HashMap<String, Vec<TaxLot>>,
    /// All disposals recorded.
    disposals: Vec<Disposal>,
}

impl TaxCalculator {
    /// Create a new tax calculator with the specified method.
    pub fn new(method: TaxMethod) -> Self {
        Self {
            method,
            lots: HashMap::new(),
            disposals: Vec::new(),
        }
    }

    /// Get the current tax method.
    pub fn method(&self) -> TaxMethod {
        self.method
    }

    /// Set the tax method.
    pub fn set_method(&mut self, method: TaxMethod) {
        self.method = method;
    }

    /// Record an acquisition (buy, transfer in, airdrop, etc.).
    #[allow(clippy::too_many_arguments)]
    pub fn record_acquisition(
        &mut self,
        asset: &str,
        quantity: Decimal,
        cost_per_unit: Decimal,
        fee: Decimal,
        timestamp: DateTime<Utc>,
        source: &str,
        trade_id: Option<String>,
    ) -> String {
        let lot = TaxLot::new(
            asset,
            quantity,
            cost_per_unit,
            fee,
            timestamp,
            source,
            trade_id,
        );
        let lot_id = lot.id.clone();
        self.lots.entry(asset.to_string()).or_default().push(lot);
        lot_id
    }

    /// Record a disposal (sale, transfer out) and calculate realized gain/loss.
    pub fn record_disposal(
        &mut self,
        asset: &str,
        quantity: Decimal,
        proceeds_per_unit: Decimal,
        fee: Decimal,
        timestamp: DateTime<Utc>,
        trade_id: Option<String>,
    ) -> Result<Disposal, TaxError> {
        self.record_disposal_with_lot(
            asset,
            quantity,
            proceeds_per_unit,
            fee,
            timestamp,
            trade_id,
            None,
        )
    }

    /// Record a disposal with optional specific lot ID (for SpecificId method).
    #[allow(clippy::too_many_arguments)]
    pub fn record_disposal_with_lot(
        &mut self,
        asset: &str,
        quantity: Decimal,
        proceeds_per_unit: Decimal,
        fee: Decimal,
        timestamp: DateTime<Utc>,
        trade_id: Option<String>,
        specific_lot_id: Option<&str>,
    ) -> Result<Disposal, TaxError> {
        let lots = self
            .lots
            .get_mut(asset)
            .ok_or_else(|| TaxError::NoLotsAvailable(asset.to_string()))?;

        // Check total available
        let available: Decimal = lots.iter().map(|l| l.remaining).sum();
        if available < quantity {
            return Err(TaxError::InsufficientQuantity {
                available,
                requested: quantity,
            });
        }

        // Sort lots based on method - clone the indices to avoid borrow issues
        let lot_order = get_lot_order_indices(self.method, lots, specific_lot_id)?;

        let mut remaining_to_dispose = quantity;
        let mut lot_matches = Vec::new();
        let mut total_cost_basis = Decimal::ZERO;

        for idx in lot_order {
            if remaining_to_dispose.is_zero() {
                break;
            }

            let lot = &mut lots[idx];
            if lot.remaining.is_zero() {
                continue;
            }

            let take_quantity = remaining_to_dispose.min(lot.remaining);
            let lot_cost = if lot.quantity.is_zero() {
                Decimal::ZERO
            } else {
                lot.total_cost * take_quantity / lot.quantity
            };

            let holding_days = (timestamp - lot.acquired_at).num_days();

            lot_matches.push(LotMatch {
                lot_id: lot.id.clone(),
                quantity: take_quantity,
                cost_basis: lot_cost,
                holding_days,
            });

            total_cost_basis += lot_cost;
            lot.remaining -= take_quantity;
            remaining_to_dispose -= take_quantity;
        }

        let total_proceeds = quantity * proceeds_per_unit - fee;
        let realized_gain = total_proceeds - total_cost_basis;

        // Determine if short-term (any lot held < 365 days makes it mixed, use weighted)
        let short_term = lot_matches.iter().any(|m| m.holding_days < 365);

        let disposal = Disposal {
            id: Uuid::new_v4().to_string(),
            asset: asset.to_string(),
            quantity,
            proceeds_per_unit,
            total_proceeds,
            disposed_at: timestamp,
            trade_id,
            lot_matches,
            realized_gain,
            short_term,
        };

        self.disposals.push(disposal.clone());
        Ok(disposal)
    }

    /// Get all open (non-exhausted) lots for an asset.
    pub fn get_open_lots(&self, asset: &str) -> Vec<&TaxLot> {
        self.lots
            .get(asset)
            .map(|lots| lots.iter().filter(|l| !l.is_exhausted()).collect())
            .unwrap_or_default()
    }

    /// Get all open lots across all assets.
    pub fn get_all_open_lots(&self) -> Vec<&TaxLot> {
        self.lots
            .values()
            .flat_map(|lots| lots.iter().filter(|l| !l.is_exhausted()))
            .collect()
    }

    /// Get total cost basis for open positions in an asset.
    pub fn get_cost_basis(&self, asset: &str) -> Decimal {
        self.get_open_lots(asset)
            .iter()
            .map(|l| l.remaining_cost())
            .sum()
    }

    /// Get total quantity held for an asset.
    pub fn get_quantity(&self, asset: &str) -> Decimal {
        self.get_open_lots(asset).iter().map(|l| l.remaining).sum()
    }

    /// Generate a tax report for a specific year.
    pub fn generate_tax_report(&self, year: i32) -> TaxReport {
        let start = NaiveDate::from_ymd_opt(year, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc();
        let end = NaiveDate::from_ymd_opt(year, 12, 31)
            .unwrap()
            .and_hms_opt(23, 59, 59)
            .unwrap()
            .and_utc();

        let year_disposals: Vec<Disposal> = self
            .disposals
            .iter()
            .filter(|d| d.disposed_at >= start && d.disposed_at <= end)
            .cloned()
            .collect();

        let open_lots: Vec<TaxLot> = self.get_all_open_lots().into_iter().cloned().collect();

        let mut report = TaxReport {
            year,
            short_term_gains: Decimal::ZERO,
            short_term_losses: Decimal::ZERO,
            long_term_gains: Decimal::ZERO,
            long_term_losses: Decimal::ZERO,
            net_gain: Decimal::ZERO,
            disposals: year_disposals,
            open_lots,
        };

        report.calculate_totals();
        report
    }

    /// Get all disposals.
    pub fn get_disposals(&self) -> &[Disposal] {
        &self.disposals
    }

    /// Clear all data.
    pub fn clear(&mut self) {
        self.lots.clear();
        self.disposals.clear();
    }
}

/// Helper function to determine lot order for disposal.
/// Separated from TaxCalculator to avoid borrow checker issues.
fn get_lot_order_indices(
    method: TaxMethod,
    lots: &[TaxLot],
    specific_lot_id: Option<&str>,
) -> Result<Vec<usize>, TaxError> {
    if let Some(lot_id) = specific_lot_id {
        let idx = lots
            .iter()
            .position(|l| l.id == lot_id)
            .ok_or_else(|| TaxError::LotNotFound(lot_id.to_string()))?;
        return Ok(vec![idx]);
    }

    let mut indexed: Vec<(usize, chrono::DateTime<chrono::Utc>, Decimal)> = lots
        .iter()
        .enumerate()
        .map(|(i, l)| (i, l.acquired_at, l.cost_basis))
        .collect();

    match method {
        TaxMethod::Fifo => indexed.sort_by(|a, b| a.1.cmp(&b.1)),
        TaxMethod::Lifo => indexed.sort_by(|a, b| b.1.cmp(&a.1)),
        TaxMethod::Hifo => {
            indexed.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
        }
        TaxMethod::SpecificId => indexed.sort_by(|a, b| a.1.cmp(&b.1)),
    }

    Ok(indexed.into_iter().map(|(i, _, _)| i).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Duration};
    use rust_decimal_macros::dec;

    fn make_timestamp(days_ago: i64) -> DateTime<Utc> {
        Utc::now() - Duration::days(days_ago)
    }

    #[test]
    fn test_fifo_disposal() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);

        // Buy 10 SOL at $100
        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(100),
            dec!(0),
            make_timestamp(30),
            "trade",
            None,
        );

        // Buy 10 SOL at $150
        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(150),
            dec!(0),
            make_timestamp(20),
            "trade",
            None,
        );

        // Sell 5 SOL at $200 - should use first lot (FIFO)
        let disposal = calc
            .record_disposal("SOL", dec!(5), dec!(200), dec!(0), Utc::now(), None)
            .unwrap();

        // Cost basis: 5 * $100 = $500
        // Proceeds: 5 * $200 = $1000
        // Gain: $500
        assert_eq!(disposal.realized_gain, dec!(500));
        assert_eq!(disposal.lot_matches.len(), 1);

        // First lot should have 5 remaining
        let lots = calc.get_open_lots("SOL");
        assert_eq!(lots.len(), 2);
        assert_eq!(lots[0].remaining, dec!(5));
        assert_eq!(lots[1].remaining, dec!(10));
    }

    #[test]
    fn test_lifo_disposal() {
        let mut calc = TaxCalculator::new(TaxMethod::Lifo);

        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(100),
            dec!(0),
            make_timestamp(30),
            "trade",
            None,
        );

        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(150),
            dec!(0),
            make_timestamp(20),
            "trade",
            None,
        );

        // Sell 5 SOL - should use second lot (LIFO)
        let disposal = calc
            .record_disposal("SOL", dec!(5), dec!(200), dec!(0), Utc::now(), None)
            .unwrap();

        // Cost basis: 5 * $150 = $750
        // Proceeds: 5 * $200 = $1000
        // Gain: $250
        assert_eq!(disposal.realized_gain, dec!(250));
    }

    #[test]
    fn test_hifo_disposal() {
        let mut calc = TaxCalculator::new(TaxMethod::Hifo);

        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(100),
            dec!(0),
            make_timestamp(30),
            "trade",
            None,
        );

        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(150),
            dec!(0),
            make_timestamp(20),
            "trade",
            None,
        );

        // Sell 5 SOL - should use highest cost lot first (HIFO)
        let disposal = calc
            .record_disposal("SOL", dec!(5), dec!(200), dec!(0), Utc::now(), None)
            .unwrap();

        // Cost basis: 5 * $150 = $750 (highest cost)
        // Proceeds: 5 * $200 = $1000
        // Gain: $250
        assert_eq!(disposal.realized_gain, dec!(250));
    }

    #[test]
    fn test_cross_lot_disposal() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);

        calc.record_acquisition(
            "SOL",
            dec!(5),
            dec!(100),
            dec!(0),
            make_timestamp(30),
            "trade",
            None,
        );

        calc.record_acquisition(
            "SOL",
            dec!(5),
            dec!(150),
            dec!(0),
            make_timestamp(20),
            "trade",
            None,
        );

        // Sell 8 SOL - spans both lots
        let disposal = calc
            .record_disposal("SOL", dec!(8), dec!(200), dec!(0), Utc::now(), None)
            .unwrap();

        // Cost basis: 5 * $100 + 3 * $150 = $500 + $450 = $950
        // Proceeds: 8 * $200 = $1600
        // Gain: $650
        assert_eq!(disposal.realized_gain, dec!(650));
        assert_eq!(disposal.lot_matches.len(), 2);
    }

    #[test]
    fn test_insufficient_quantity() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);

        calc.record_acquisition(
            "SOL",
            dec!(5),
            dec!(100),
            dec!(0),
            Utc::now(),
            "trade",
            None,
        );

        let result = calc.record_disposal("SOL", dec!(10), dec!(200), dec!(0), Utc::now(), None);

        assert!(matches!(result, Err(TaxError::InsufficientQuantity { .. })));
    }

    #[test]
    fn test_tax_report() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);
        let now = Utc::now();

        // Short-term acquisition and sale
        calc.record_acquisition("SOL", dec!(10), dec!(100), dec!(0), now, "trade", None);

        calc.record_disposal("SOL", dec!(5), dec!(150), dec!(0), now, None)
            .unwrap();

        let report = calc.generate_tax_report(now.date_naive().year());

        assert_eq!(report.disposals.len(), 1);
        assert_eq!(report.short_term_gains, dec!(250)); // 5 * (150 - 100)
        assert_eq!(report.long_term_gains, Decimal::ZERO);
        assert_eq!(report.net_gain, dec!(250));
    }

    #[test]
    fn test_fees_affect_cost_and_proceeds() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);

        // Buy with $10 fee
        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(100),
            dec!(10),
            Utc::now(),
            "trade",
            None,
        );

        // Sell with $5 fee
        let disposal = calc
            .record_disposal("SOL", dec!(10), dec!(150), dec!(5), Utc::now(), None)
            .unwrap();

        // Cost basis: 10 * $100 + $10 fee = $1010
        // Proceeds: 10 * $150 - $5 fee = $1495
        // Gain: $485
        assert_eq!(disposal.realized_gain, dec!(485));
    }

    #[test]
    fn test_get_cost_basis() {
        let mut calc = TaxCalculator::new(TaxMethod::Fifo);

        calc.record_acquisition(
            "SOL",
            dec!(10),
            dec!(100),
            dec!(0),
            Utc::now(),
            "trade",
            None,
        );
        calc.record_acquisition(
            "SOL",
            dec!(5),
            dec!(150),
            dec!(0),
            Utc::now(),
            "trade",
            None,
        );

        // Total cost basis: 10 * $100 + 5 * $150 = $1750
        assert_eq!(calc.get_cost_basis("SOL"), dec!(1750));
        assert_eq!(calc.get_quantity("SOL"), dec!(15));
    }
}
