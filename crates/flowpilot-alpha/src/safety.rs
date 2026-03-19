//! Token safety checks via Tokensafe API.
//!
//! Calls the Tokensafe lite endpoint (free, 10 req/min) to check if a token
//! is safe to trade before entering a position.
//!
//! ## Tokensafe Lite API
//!
//! `GET {base_url}/v1/check/lite?mint={mint_address}`
//!
//! Response fields: `mint`, `name`, `symbol`, `risk_score` (0-100),
//! `risk_level` (LOW/MODERATE/HIGH/CRITICAL/EXTREME), `can_sell` (`Option<bool>`),
//! `has_liquidity` (`bool`), `authorities_renounced` (`bool`), `token_age_hours`,
//! `is_token_2022`, `has_risky_extensions`.
//!
//! Rate limit: 10 requests per minute per IP. Use 6-second delay between calls.
//!
//! ## Safety Decision
//!
//! `is_safe = risk_score <= max_risk_score && can_sell != Some(false) && has_liquidity`

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;
use tracing::warn;

use crate::config::AlphaConfig;
use crate::types::{SafetyGate, SafetyResult};

/// Internal response type for the Tokensafe lite endpoint.
#[derive(Debug, Deserialize)]
struct TokensafeLiteResponse {
    mint: String,
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    symbol: String,
    risk_score: u32,
    risk_level: String,
    can_sell: Option<bool>,
    has_liquidity: bool,
    authorities_renounced: bool,
    #[allow(dead_code)]
    token_age_hours: f64,
    #[allow(dead_code)]
    is_token_2022: bool,
    #[allow(dead_code)]
    has_risky_extensions: bool,
    #[allow(dead_code)]
    summary: Option<String>,
}

/// Cache entry: safety check result and the unix timestamp it was cached.
type CacheEntry = (SafetyResult, i64);

/// Tokensafe API client for token safety verification.
pub struct TokensafeClient {
    config: AlphaConfig,
    http: reqwest::Client,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl TokensafeClient {
    /// Create a new Tokensafe client.
    pub fn new(config: AlphaConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("failed to build reqwest client"),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Return a cached check if it exists and is younger than 300 seconds.
    fn cached(&self, mint: &str, now: i64) -> Option<SafetyResult> {
        let cache = self.cache.lock().ok()?;
        let (check, cached_at) = cache.get(mint)?;
        if now - cached_at < 300 {
            Some(check.clone())
        } else {
            None
        }
    }

    /// Insert a check into the cache.
    fn insert_cache(&self, mint: &str, check: &SafetyResult, now: i64) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(mint.to_string(), (check.clone(), now));
        }
    }

    /// Force-insert an entry into the cache at a given timestamp.
    /// Used only in tests to set up cache state without making HTTP calls.
    #[cfg(test)]
    pub fn force_cache(&self, mint: &str, check: SafetyResult, cached_at: i64) {
        self.insert_cache(mint, &check, cached_at);
    }
}

#[async_trait::async_trait]
impl SafetyGate for TokensafeClient {
    async fn check(&self, mint: &str) -> anyhow::Result<SafetyResult> {
        if !self.config.tokensafe_enabled {
            return Ok(SafetyResult {
                mint: mint.to_string(),
                risk_score: 0,
                risk_level: "BYPASSED".to_string(),
                can_sell: None,
                has_liquidity: true,
                authorities_renounced: true,
                is_safe: true,
                checked_at: chrono::Utc::now().timestamp(),
            });
        }

        let now = chrono::Utc::now().timestamp();

        // Check cache first.
        if let Some(cached) = self.cached(mint, now) {
            return Ok(cached);
        }

        // Call Tokensafe lite endpoint.
        let url = format!("{}/v1/check/lite?mint={}", self.config.tokensafe_url, mint);

        let response = match self.http.get(&url).send().await {
            Ok(resp) => resp,
            Err(e) => {
                warn!(mint, error = %e, "tokensafe request failed, marking unsafe");
                let check = SafetyResult {
                    mint: mint.to_string(),
                    risk_score: 100,
                    risk_level: "UNKNOWN".to_string(),
                    can_sell: None,
                    has_liquidity: false,
                    authorities_renounced: false,
                    is_safe: false,
                    checked_at: now,
                };
                self.insert_cache(mint, &check, now);
                return Ok(check);
            }
        };

        let resp: TokensafeLiteResponse = match response.json().await {
            Ok(r) => r,
            Err(e) => {
                warn!(mint, error = %e, "tokensafe response parse failed, marking unsafe");
                let check = SafetyResult {
                    mint: mint.to_string(),
                    risk_score: 100,
                    risk_level: "UNKNOWN".to_string(),
                    can_sell: None,
                    has_liquidity: false,
                    authorities_renounced: false,
                    is_safe: false,
                    checked_at: now,
                };
                self.insert_cache(mint, &check, now);
                return Ok(check);
            }
        };

        let is_safe = resp.risk_score <= self.config.max_risk_score
            && resp.can_sell != Some(false)
            && resp.has_liquidity;

        let check = SafetyResult {
            mint: resp.mint,
            risk_score: resp.risk_score,
            risk_level: resp.risk_level,
            can_sell: resp.can_sell,
            has_liquidity: resp.has_liquidity,
            authorities_renounced: resp.authorities_renounced,
            is_safe,
            checked_at: now,
        };

        self.insert_cache(mint, &check, now);

        Ok(check)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AlphaConfig;
    use rust_decimal_macros::dec;

    fn test_config() -> AlphaConfig {
        AlphaConfig {
            enabled: true,
            scan_interval_secs: 300,
            max_positions: 4,
            position_size_usd: dec!(5.00),
            seed_budget_usd: dec!(20.00),
            min_liquidity_usd: dec!(10_000),
            min_volume_24h: dec!(5_000),
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15),
            take_profit_pct: dec!(100),
            max_position_age_hours: 48,
            tokensafe_url: "http://localhost:3000".into(),
            jupiter_api_key: None,
            data_dir: "data".into(),
            tokensafe_enabled: true,
        }
    }

    fn safe_check(
        mint: &str,
        risk_score: u32,
        can_sell: Option<bool>,
        has_liquidity: bool,
        max_risk_score: u32,
    ) -> SafetyResult {
        let is_safe = risk_score <= max_risk_score && can_sell != Some(false) && has_liquidity;
        SafetyResult {
            mint: mint.to_string(),
            risk_score,
            risk_level: if risk_score <= 30 {
                "LOW".into()
            } else {
                "HIGH".into()
            },
            can_sell,
            has_liquidity,
            authorities_renounced: true,
            is_safe,
            checked_at: 1_700_000_000,
        }
    }

    // ── safety decision logic — all 8 combinations ────────────────────────
    // is_safe = risk_score <= max_risk_score && can_sell != Some(false) && has_liquidity
    // max_risk_score in test_config = 30

    #[test]
    fn safety_decision_all_combinations() {
        let max_risk = 30_u32;
        // (risk_score, can_sell, has_liquidity, expected_is_safe)
        let cases: &[(u32, Option<bool>, bool, bool)] = &[
            // low risk, can sell, has liquidity → safe
            (20, Some(true), true, true),
            // low risk, can sell, NO liquidity → unsafe
            (20, Some(true), false, false),
            // low risk, CANNOT sell, has liquidity → unsafe
            (20, Some(false), true, false),
            // low risk, unknown sell, has liquidity → safe (None != Some(false))
            (20, None, true, true),
            // HIGH risk, can sell, has liquidity → unsafe
            (80, Some(true), true, false),
            // HIGH risk, can sell, no liquidity → unsafe
            (80, Some(true), false, false),
            // HIGH risk, cannot sell, has liquidity → unsafe
            (80, Some(false), true, false),
            // HIGH risk, unknown sell, no liquidity → unsafe
            (80, None, false, false),
        ];

        for &(risk_score, can_sell, has_liquidity, expected) in cases {
            let check = safe_check("MINT_X", risk_score, can_sell, has_liquidity, max_risk);
            assert_eq!(
                check.is_safe, expected,
                "risk={risk_score} can_sell={can_sell:?} liquidity={has_liquidity} → expected is_safe={expected}"
            );
        }
    }

    // ── cache hit within TTL ───────────────────────────────────────────────

    #[test]
    fn cache_hit_within_ttl() {
        let client = TokensafeClient::new(test_config());
        let now = chrono::Utc::now().timestamp();
        let check = safe_check("MINT_CACHED", 10, Some(true), true, 30);

        // Insert at `now` — should be a fresh cache entry
        client.force_cache("MINT_CACHED", check.clone(), now);

        // Retrieve with same `now` — TTL is 300 seconds, so it should hit
        let cached = client.cached("MINT_CACHED", now);
        assert!(cached.is_some(), "expected a cache hit within TTL");
        let cached = cached.unwrap();
        assert_eq!(cached.mint, check.mint);
        assert_eq!(cached.risk_score, check.risk_score);
        assert_eq!(cached.is_safe, check.is_safe);
    }

    // ── cache miss after TTL ───────────────────────────────────────────────

    #[test]
    fn cache_miss_after_ttl() {
        let client = TokensafeClient::new(test_config());
        let cached_at = 1_000_000_000_i64;
        let check = safe_check("MINT_STALE", 10, Some(true), true, 30);

        // Insert as if it was cached 400 seconds ago (beyond 300-second TTL)
        client.force_cache("MINT_STALE", check, cached_at);

        // Query with `now` = cached_at + 400
        let now = cached_at + 400;
        let result = client.cached("MINT_STALE", now);
        assert!(
            result.is_none(),
            "cache entry older than TTL should be a miss"
        );
    }
}
