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
/// - `purchase_amount_usd`: Amount in USD to spend per purchase. Required.
/// - `interval_secs`: Seconds between purchases. Range: 60 to 86400. Required.
/// - `total_budget_usd`: Maximum total to spend in USD. Required.
/// - `max_price_usd`: Skip purchase if price exceeds this. Optional.
/// - `min_price_usd`: Skip purchase if price is below this. Optional.
/// - `use_jito`: Use Jito bundles for MEV protection. Default: false.
/// - `jito_tip_lamports`: Tip for Jito bundles if enabled. Default: 10000.
///
/// ## Validation
/// - purchase_amount_usd must be > 0
/// - interval_secs must be >= 60
/// - total_budget_usd must be >= purchase_amount_usd
/// - max_price_usd must be > min_price_usd if both are specified
///
/// ## Example TOML
/// ```toml
/// [dca]
/// enabled = true
/// pair = "SOL/USDC"
/// purchase_amount_usd = "10.00"
/// interval_secs = 3600
/// total_budget_usd = "1000.00"
/// max_price_usd = "200.00"
/// use_jito = true
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct DcaConfig {
    /// Whether this strategy is enabled.
    pub enabled: bool,
    /// Trading pair in "BASE/QUOTE" format (e.g., "SOL/USDC").
    pub pair: String,
    /// Amount in USD to purchase each interval.
    /// Must be positive.
    pub purchase_amount_usd: Decimal,
    /// Seconds between each DCA purchase.
    /// Minimum is 60 seconds.
    pub interval_secs: u64,
    /// Total budget in USD.
    /// Strategy stops when this is exhausted.
    pub total_budget_usd: Decimal,
    /// Maximum price (USD) to execute a purchase.
    /// If current price exceeds this, the purchase is skipped.
    pub max_price_usd: Option<Decimal>,
    /// Minimum price (USD) to execute a purchase.
    /// If current price is below this, the purchase is skipped.
    pub min_price_usd: Option<Decimal>,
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
        if self.purchase_amount_usd <= Decimal::ZERO {
            return Some("purchase_amount_usd must be positive");
        }
        if self.interval_secs < 60 {
            return Some("interval_secs must be at least 60");
        }
        if self.total_budget_usd < self.purchase_amount_usd {
            return Some("total_budget_usd must be >= purchase_amount_usd");
        }
        if let (Some(min), Some(max)) = (self.min_price_usd, self.max_price_usd)
            && min >= max
        {
            return Some("min_price_usd must be less than max_price_usd");
        }
        None
    }

    /// Calculate the maximum number of purchases possible given the budget.
    pub fn max_purchases(&self) -> u64 {
        if self.purchase_amount_usd.is_zero() {
            return 0;
        }
        (self.total_budget_usd / self.purchase_amount_usd)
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
            purchase_amount_usd: dec!(10),
            interval_secs: 3600,
            total_budget_usd: dec!(1000),
            max_price_usd: Some(dec!(200)),
            min_price_usd: Some(dec!(50)),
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
        config.purchase_amount_usd = dec!(0);
        assert_eq!(
            config.validate(),
            Some("purchase_amount_usd must be positive")
        );

        config.purchase_amount_usd = dec!(-10);
        assert_eq!(
            config.validate(),
            Some("purchase_amount_usd must be positive")
        );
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
        config.total_budget_usd = dec!(5);
        assert_eq!(
            config.validate(),
            Some("total_budget_usd must be >= purchase_amount_usd")
        );
    }

    #[test]
    fn test_invalid_price_range() {
        let mut config = valid_config();
        config.min_price_usd = Some(dec!(100));
        config.max_price_usd = Some(dec!(50));
        assert_eq!(
            config.validate(),
            Some("min_price_usd must be less than max_price_usd")
        );
    }

    #[test]
    fn test_max_purchases() {
        let config = valid_config();
        assert_eq!(config.max_purchases(), 100);

        let mut small_budget = valid_config();
        small_budget.total_budget_usd = dec!(25);
        assert_eq!(small_budget.max_purchases(), 2);
    }

    #[test]
    fn test_max_purchases_zero_amount() {
        let mut config = valid_config();
        config.purchase_amount_usd = dec!(0);
        assert_eq!(config.max_purchases(), 0);
    }
}
