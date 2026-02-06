//! Configuration types for the DCA strategy.
//!
//! This module defines [`DcaConfig`] which controls all parameters for
//! dollar-cost averaging execution including purchase intervals, budget limits,
//! and price boundaries.

use rust_decimal::Decimal;
use serde::Deserialize;

/// Configuration for Dollar-Cost Averaging (DCA) strategy.
///
/// DCA spreads investment over time by making regular purchases at fixed intervals,
/// reducing the impact of volatility on the average purchase price.
///
/// ## Parameters
/// - `pair`: Trading pair (e.g., "SOL/USDC"). Required.
/// - `purchase_amount`: Amount in quote currency to spend per purchase. Required.
/// - `interval_secs`: Seconds between purchases. Range: 60 to 86400. Required.
/// - `total_budget`: Maximum total to spend in quote currency. Required.
/// - `max_price`: Skip purchase if price exceeds this. Optional.
/// - `min_price`: Skip purchase if price is below this. Optional.
/// - `use_jito`: Use Jito bundles for MEV protection. Default: false.
/// - `jito_tip_lamports`: Tip for Jito bundles if enabled. Default: 10000.
///
/// ## Validation
/// - purchase_amount must be > 0
/// - interval_secs must be >= 60
/// - total_budget must be >= purchase_amount
/// - max_price must be > min_price if both are specified
///
/// ## Example TOML
/// ```toml
/// [dca]
/// enabled = true
/// pair = "SOL/USDC"
/// purchase_amount = "10.00"
/// interval_secs = 3600
/// total_budget = "1000.00"
/// max_price = "200.00"
/// use_jito = true
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct DcaConfig {
    /// Whether this strategy is enabled.
    pub enabled: bool,
    /// Trading pair in "BASE/QUOTE" format (e.g., "SOL/USDC").
    pub pair: String,
    /// Amount in quote currency to purchase each interval.
    /// Must be positive.
    pub purchase_amount: Decimal,
    /// Seconds between each DCA purchase.
    /// Minimum is 60 seconds.
    pub interval_secs: u64,
    /// Total budget in quote currency.
    /// Strategy stops when this is exhausted.
    pub total_budget: Decimal,
    /// Maximum price to execute a purchase.
    /// If current price exceeds this, the purchase is skipped.
    pub max_price: Option<Decimal>,
    /// Minimum price to execute a purchase.
    /// If current price is below this, the purchase is skipped.
    pub min_price: Option<Decimal>,
    /// Whether to use Jito bundles for MEV protection.
    #[serde(default)]
    pub use_jito: bool,
    /// Tip amount in lamports when using Jito bundles.
    #[serde(default = "default_jito_tip")]
    pub jito_tip_lamports: u64,
}

fn default_jito_tip() -> u64 {
    10_000
}

impl DcaConfig {
    /// Validate the DCA configuration.
    ///
    /// Returns an error message if validation fails, otherwise None.
    pub fn validate(&self) -> Option<&'static str> {
        if self.purchase_amount <= Decimal::ZERO {
            return Some("purchase_amount must be positive");
        }
        if self.interval_secs < 60 {
            return Some("interval_secs must be at least 60");
        }
        if self.total_budget < self.purchase_amount {
            return Some("total_budget must be >= purchase_amount");
        }
        if let (Some(min), Some(max)) = (self.min_price, self.max_price)
            && min >= max
        {
            return Some("min_price must be less than max_price");
        }
        None
    }

    /// Calculate the maximum number of purchases possible given the budget.
    pub fn max_purchases(&self) -> u64 {
        if self.purchase_amount.is_zero() {
            return 0;
        }
        (self.total_budget / self.purchase_amount)
            .floor()
            .to_string()
            .parse()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn valid_config() -> DcaConfig {
        DcaConfig {
            enabled: true,
            pair: "SOL/USDC".into(),
            purchase_amount: dec!(10),
            interval_secs: 3600,
            total_budget: dec!(1000),
            max_price: Some(dec!(200)),
            min_price: Some(dec!(50)),
            use_jito: false,
            jito_tip_lamports: 10_000,
        }
    }

    #[test]
    fn test_valid_config() {
        let config = valid_config();
        assert!(config.validate().is_none());
    }

    #[test]
    fn test_invalid_purchase_amount() {
        let mut config = valid_config();
        config.purchase_amount = dec!(0);
        assert_eq!(config.validate(), Some("purchase_amount must be positive"));

        config.purchase_amount = dec!(-10);
        assert_eq!(config.validate(), Some("purchase_amount must be positive"));
    }

    #[test]
    fn test_invalid_interval() {
        let mut config = valid_config();
        config.interval_secs = 30;
        assert_eq!(config.validate(), Some("interval_secs must be at least 60"));
    }

    #[test]
    fn test_invalid_budget() {
        let mut config = valid_config();
        config.total_budget = dec!(5);
        assert_eq!(
            config.validate(),
            Some("total_budget must be >= purchase_amount")
        );
    }

    #[test]
    fn test_invalid_price_range() {
        let mut config = valid_config();
        config.min_price = Some(dec!(100));
        config.max_price = Some(dec!(50));
        assert_eq!(
            config.validate(),
            Some("min_price must be less than max_price")
        );
    }

    #[test]
    fn test_max_purchases() {
        let config = valid_config();
        assert_eq!(config.max_purchases(), 100);

        let mut small_budget = valid_config();
        small_budget.total_budget = dec!(25);
        assert_eq!(small_budget.max_purchases(), 2);
    }

    #[test]
    fn test_max_purchases_zero_amount() {
        let mut config = valid_config();
        config.purchase_amount = dec!(0);
        assert_eq!(config.max_purchases(), 0);
    }
}
