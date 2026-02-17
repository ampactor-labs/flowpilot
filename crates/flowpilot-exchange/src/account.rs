use rust_decimal::Decimal;
use serde::Deserialize;
use std::collections::HashMap;

/// Balance details for a single asset.
#[derive(Debug, Clone, Deserialize)]
pub struct AssetBalance {
    /// Asset symbol (e.g., "BTC", "USDT").
    pub asset: String,
    /// Available (unlocked) balance.
    pub free: Decimal,
    /// Balance locked in open orders.
    pub locked: Decimal,
}

impl AssetBalance {
    /// Total balance (free + locked).
    pub fn total(&self) -> Decimal {
        self.free + self.locked
    }
}

/// A snapshot of all account balances.
#[derive(Debug, Clone, Default)]
pub struct AccountBalances {
    balances: HashMap<String, AssetBalance>,
}

impl AccountBalances {
    /// Create an empty balance snapshot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get the free (available) balance for an asset.
    pub fn free(&self, asset: &str) -> Decimal {
        self.balances
            .get(asset)
            .map(|b| b.free)
            .unwrap_or(Decimal::ZERO)
    }

    /// Get the locked balance for an asset.
    pub fn locked(&self, asset: &str) -> Decimal {
        self.balances
            .get(asset)
            .map(|b| b.locked)
            .unwrap_or(Decimal::ZERO)
    }

    /// Get total balance (free + locked) for an asset.
    pub fn total(&self, asset: &str) -> Decimal {
        self.balances
            .get(asset)
            .map(|b| b.total())
            .unwrap_or(Decimal::ZERO)
    }

    /// Update or insert a balance entry.
    pub fn update(&mut self, asset: String, free: Decimal, locked: Decimal) {
        self.balances.insert(
            asset.clone(),
            AssetBalance {
                asset,
                free,
                locked,
            },
        );
    }

    /// Get all asset names.
    pub fn assets(&self) -> Vec<&str> {
        self.balances.keys().map(|s| s.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_asset_balance_total() {
        let bal = AssetBalance {
            asset: "BTC".into(),
            free: dec!(1.5),
            locked: dec!(0.3),
        };
        assert_eq!(bal.total(), dec!(1.8));
    }

    #[test]
    fn test_account_balances_empty() {
        let ab = AccountBalances::new();
        assert_eq!(ab.free("BTC"), Decimal::ZERO);
        assert_eq!(ab.locked("BTC"), Decimal::ZERO);
        assert_eq!(ab.total("BTC"), Decimal::ZERO);
    }

    #[test]
    fn test_account_balances_update() {
        let mut ab = AccountBalances::new();
        ab.update("USDT".into(), dec!(1000), dec!(200));

        assert_eq!(ab.free("USDT"), dec!(1000));
        assert_eq!(ab.locked("USDT"), dec!(200));
        assert_eq!(ab.total("USDT"), dec!(1200));
    }

    #[test]
    fn test_account_balances_overwrite() {
        let mut ab = AccountBalances::new();
        ab.update("BTC".into(), dec!(1), dec!(0));
        ab.update("BTC".into(), dec!(2), dec!(0.5));

        assert_eq!(ab.free("BTC"), dec!(2));
        assert_eq!(ab.locked("BTC"), dec!(0.5));
    }

    #[test]
    fn test_account_balances_assets() {
        let mut ab = AccountBalances::new();
        ab.update("BTC".into(), dec!(1), dec!(0));
        ab.update("ETH".into(), dec!(10), dec!(0));

        let mut assets = ab.assets();
        assets.sort();
        assert_eq!(assets, vec!["BTC", "ETH"]);
    }
}
