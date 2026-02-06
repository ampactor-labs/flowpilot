//! State tracking for the DCA strategy.
//!
//! This module defines [`DcaState`] and [`DcaPurchase`] which track the history
//! of DCA purchases and compute running statistics like average price.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// A single DCA purchase record.
///
/// Stores all relevant data for a completed purchase including the transaction
/// signature for on-chain verification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DcaPurchase {
    /// When the purchase was executed.
    pub timestamp: DateTime<Utc>,
    /// Price at which the asset was purchased (quote per base).
    pub price: Decimal,
    /// Quantity of base asset acquired.
    pub quantity: Decimal,
    /// Total cost in quote currency (price * quantity + fees).
    pub cost: Decimal,
    /// Solana transaction signature (if applicable).
    pub tx_signature: Option<String>,
}

impl DcaPurchase {
    /// Create a new purchase record.
    pub fn new(
        price: Decimal,
        quantity: Decimal,
        cost: Decimal,
        tx_signature: Option<String>,
    ) -> Self {
        Self {
            timestamp: Utc::now(),
            price,
            quantity,
            cost,
            tx_signature,
        }
    }
}

/// Persistent state for the DCA strategy.
///
/// Tracks all purchases made, total amounts spent and acquired, and computes
/// the running average purchase price.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DcaState {
    /// History of all DCA purchases, oldest first.
    /// Using VecDeque for efficient front/back operations if we need to
    /// limit history size in the future.
    pub purchases: VecDeque<DcaPurchase>,
    /// Total amount spent in quote currency across all purchases.
    pub total_spent: Decimal,
    /// Total quantity of base asset acquired across all purchases.
    pub total_acquired: Decimal,
    /// Volume-weighted average purchase price.
    /// Computed as total_spent / total_acquired.
    pub average_price: Decimal,
    /// Timestamp of the most recent purchase.
    pub last_purchase: Option<DateTime<Utc>>,
    /// Number of purchases skipped due to price limits.
    pub skipped_count: u32,
}

impl DcaState {
    /// Create a new empty DCA state.
    pub fn new() -> Self {
        Self {
            purchases: VecDeque::new(),
            total_spent: Decimal::ZERO,
            total_acquired: Decimal::ZERO,
            average_price: Decimal::ZERO,
            last_purchase: None,
            skipped_count: 0,
        }
    }

    /// Record a completed purchase and update running statistics.
    ///
    /// ## Parameters
    /// - `purchase`: The purchase record to add
    ///
    /// ## Side Effects
    /// - Updates total_spent, total_acquired, average_price, and last_purchase
    pub fn record_purchase(&mut self, purchase: DcaPurchase) {
        self.total_spent += purchase.cost;
        self.total_acquired += purchase.quantity;
        self.last_purchase = Some(purchase.timestamp);

        // Update VWAP (Volume Weighted Average Price)
        if !self.total_acquired.is_zero() {
            self.average_price = self.total_spent / self.total_acquired;
        }

        self.purchases.push_back(purchase);
    }

    /// Record a skipped purchase (price outside limits).
    pub fn record_skip(&mut self) {
        self.skipped_count += 1;
    }

    /// Get the number of completed purchases.
    pub fn purchase_count(&self) -> usize {
        self.purchases.len()
    }

    /// Calculate remaining budget given original total budget.
    ///
    /// ## Parameters
    /// - `total_budget`: Original total budget in quote currency
    ///
    /// ## Returns
    /// Remaining budget (total_budget - total_spent), clamped to >= 0.
    pub fn remaining_budget(&self, total_budget: Decimal) -> Decimal {
        (total_budget - self.total_spent).max(Decimal::ZERO)
    }

    /// Check if budget is exhausted.
    ///
    /// ## Parameters
    /// - `total_budget`: Original total budget
    /// - `next_purchase_amount`: Amount needed for next purchase
    ///
    /// ## Returns
    /// True if remaining budget is less than the next purchase amount.
    pub fn is_budget_exhausted(
        &self,
        total_budget: Decimal,
        next_purchase_amount: Decimal,
    ) -> bool {
        self.remaining_budget(total_budget) < next_purchase_amount
    }

    /// Calculate unrealized P&L given current price.
    ///
    /// ## Parameters
    /// - `current_price`: Current market price (quote per base)
    ///
    /// ## Returns
    /// Unrealized profit/loss in quote currency.
    /// Positive = profit, negative = loss.
    pub fn unrealized_pnl(&self, current_price: Decimal) -> Decimal {
        let current_value = self.total_acquired * current_price;
        current_value - self.total_spent
    }

    /// Calculate unrealized P&L as a percentage.
    ///
    /// ## Parameters
    /// - `current_price`: Current market price
    ///
    /// ## Returns
    /// Percentage change from cost basis.
    /// E.g., 0.10 = 10% profit, -0.05 = 5% loss.
    /// Returns 0 if no purchases have been made.
    pub fn unrealized_pnl_pct(&self, current_price: Decimal) -> Decimal {
        if self.total_spent.is_zero() {
            return Decimal::ZERO;
        }
        self.unrealized_pnl(current_price) / self.total_spent
    }

    /// Get the most recent purchase, if any.
    pub fn last_purchase_record(&self) -> Option<&DcaPurchase> {
        self.purchases.back()
    }

    /// Calculate seconds since last purchase.
    ///
    /// Returns None if no purchases have been made.
    pub fn seconds_since_last_purchase(&self) -> Option<i64> {
        self.last_purchase.map(|last| {
            let now = Utc::now();
            (now - last).num_seconds()
        })
    }
}

impl Default for DcaState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_new_state() {
        let state = DcaState::new();
        assert!(state.purchases.is_empty());
        assert_eq!(state.total_spent, Decimal::ZERO);
        assert_eq!(state.total_acquired, Decimal::ZERO);
        assert_eq!(state.average_price, Decimal::ZERO);
        assert!(state.last_purchase.is_none());
    }

    #[test]
    fn test_record_single_purchase() {
        let mut state = DcaState::new();
        let purchase = DcaPurchase::new(dec!(100), dec!(1), dec!(100), None);

        state.record_purchase(purchase);

        assert_eq!(state.purchase_count(), 1);
        assert_eq!(state.total_spent, dec!(100));
        assert_eq!(state.total_acquired, dec!(1));
        assert_eq!(state.average_price, dec!(100));
        assert!(state.last_purchase.is_some());
    }

    #[test]
    fn test_record_multiple_purchases_vwap() {
        let mut state = DcaState::new();

        // Buy 1 at 100
        state.record_purchase(DcaPurchase::new(dec!(100), dec!(1), dec!(100), None));
        // Buy 1 at 200
        state.record_purchase(DcaPurchase::new(dec!(200), dec!(1), dec!(200), None));

        assert_eq!(state.purchase_count(), 2);
        assert_eq!(state.total_spent, dec!(300));
        assert_eq!(state.total_acquired, dec!(2));
        // Average = 300 / 2 = 150
        assert_eq!(state.average_price, dec!(150));
    }

    #[test]
    fn test_vwap_with_different_quantities() {
        let mut state = DcaState::new();

        // Buy 2 at 100 = 200 spent
        state.record_purchase(DcaPurchase::new(dec!(100), dec!(2), dec!(200), None));
        // Buy 1 at 400 = 400 spent
        state.record_purchase(DcaPurchase::new(dec!(400), dec!(1), dec!(400), None));

        // Total spent = 600, total acquired = 3
        // VWAP = 600 / 3 = 200
        assert_eq!(state.average_price, dec!(200));
    }

    #[test]
    fn test_remaining_budget() {
        let mut state = DcaState::new();
        state.record_purchase(DcaPurchase::new(dec!(100), dec!(1), dec!(100), None));

        assert_eq!(state.remaining_budget(dec!(1000)), dec!(900));
        assert_eq!(state.remaining_budget(dec!(50)), Decimal::ZERO);
    }

    #[test]
    fn test_is_budget_exhausted() {
        let mut state = DcaState::new();
        state.total_spent = dec!(950);

        assert!(!state.is_budget_exhausted(dec!(1000), dec!(10)));
        assert!(state.is_budget_exhausted(dec!(1000), dec!(100)));
    }

    #[test]
    fn test_unrealized_pnl() {
        let mut state = DcaState::new();
        state.record_purchase(DcaPurchase::new(dec!(100), dec!(10), dec!(1000), None));

        // Price goes up to 120
        assert_eq!(state.unrealized_pnl(dec!(120)), dec!(200));
        // Price goes down to 80
        assert_eq!(state.unrealized_pnl(dec!(80)), dec!(-200));
    }

    #[test]
    fn test_unrealized_pnl_pct() {
        let mut state = DcaState::new();
        state.record_purchase(DcaPurchase::new(dec!(100), dec!(10), dec!(1000), None));

        // 20% profit
        assert_eq!(state.unrealized_pnl_pct(dec!(120)), dec!(0.2));
        // 20% loss
        assert_eq!(state.unrealized_pnl_pct(dec!(80)), dec!(-0.2));
    }

    #[test]
    fn test_unrealized_pnl_pct_no_purchases() {
        let state = DcaState::new();
        assert_eq!(state.unrealized_pnl_pct(dec!(100)), Decimal::ZERO);
    }

    #[test]
    fn test_record_skip() {
        let mut state = DcaState::new();
        state.record_skip();
        state.record_skip();
        assert_eq!(state.skipped_count, 2);
    }

    #[test]
    fn test_last_purchase_record() {
        let mut state = DcaState::new();
        assert!(state.last_purchase_record().is_none());

        state.record_purchase(DcaPurchase::new(dec!(100), dec!(1), dec!(100), None));
        state.record_purchase(DcaPurchase::new(dec!(200), dec!(1), dec!(200), None));

        let last = state.last_purchase_record().unwrap();
        assert_eq!(last.price, dec!(200));
    }

    #[test]
    fn test_purchase_with_tx_signature() {
        let purchase = DcaPurchase::new(
            dec!(100),
            dec!(1),
            dec!(100),
            Some("5eykt4...signature".into()),
        );
        assert_eq!(purchase.tx_signature.as_deref(), Some("5eykt4...signature"));
    }
}
