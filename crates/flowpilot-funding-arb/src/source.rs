//! Funding-rate data source abstraction.
//!
//! The strategy does not depend on any particular perp venue. A real
//! implementation (Drift, Hyperliquid, dYdX, Binance perps…) should live in
//! its own adapter crate and implement [`FundingRateSource`]. Tests and
//! paper-mode runs can use [`StaticFundingRateSource`].

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use flowpilot_core::error::FlowpilotError;
use rust_decimal::Decimal;
use std::sync::Arc;
use tokio::sync::RwLock;

/// A snapshot of funding-rate information for a perp symbol.
#[derive(Debug, Clone)]
pub struct FundingRateSnapshot {
    /// Perp symbol, e.g. `"SOL-PERP"`.
    pub symbol: String,
    /// Current mark price of the perp in USD.
    pub mark_price: Decimal,
    /// Annualised funding rate expressed in **basis points**.
    /// Positive = shorts receive, longs pay.
    pub annualised_bps: i32,
    /// Unix timestamp of the next funding payment, if known.
    pub next_funding_at: Option<DateTime<Utc>>,
    /// Snapshot time.
    pub observed_at: DateTime<Utc>,
}

/// Pluggable funding-rate source.
#[async_trait]
pub trait FundingRateSource: Send + Sync {
    /// Fetch the latest funding snapshot for the given symbol.
    async fn fetch(&self, symbol: &str) -> Result<FundingRateSnapshot, FlowpilotError>;
}

/// Paper-mode / test helper: a [`FundingRateSource`] backed by a mutable
/// snapshot under a lock. Unit tests and paper runs can drive this to
/// exercise entry, holding, and exit logic without any network access.
pub struct StaticFundingRateSource {
    inner: Arc<RwLock<FundingRateSnapshot>>,
}

impl StaticFundingRateSource {
    /// Create a new static source with the given initial snapshot.
    pub fn new(initial: FundingRateSnapshot) -> Self {
        Self {
            inner: Arc::new(RwLock::new(initial)),
        }
    }

    /// Overwrite the snapshot (for tests and paper scenarios).
    pub async fn set(&self, snapshot: FundingRateSnapshot) {
        *self.inner.write().await = snapshot;
    }

    /// Nudge the annualised funding rate without changing anything else.
    pub async fn set_annualised_bps(&self, bps: i32) {
        let mut guard = self.inner.write().await;
        guard.annualised_bps = bps;
        guard.observed_at = Utc::now();
    }
}

#[async_trait]
impl FundingRateSource for StaticFundingRateSource {
    async fn fetch(&self, _symbol: &str) -> Result<FundingRateSnapshot, FlowpilotError> {
        Ok(self.inner.read().await.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn snap(bps: i32) -> FundingRateSnapshot {
        FundingRateSnapshot {
            symbol: "SOL-PERP".into(),
            mark_price: dec!(150),
            annualised_bps: bps,
            next_funding_at: None,
            observed_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn static_source_returns_current_snapshot() {
        let src = StaticFundingRateSource::new(snap(1500));
        let s = src.fetch("SOL-PERP").await.unwrap();
        assert_eq!(s.annualised_bps, 1500);
    }

    #[tokio::test]
    async fn static_source_updates() {
        let src = StaticFundingRateSource::new(snap(1500));
        src.set_annualised_bps(400).await;
        let s = src.fetch("SOL-PERP").await.unwrap();
        assert_eq!(s.annualised_bps, 400);
    }
}
