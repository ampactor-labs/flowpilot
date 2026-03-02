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

use serde::Deserialize;
use tracing::warn;

use crate::config::AlphaConfig;
use crate::types::{SafetyCheck, SafetyGate};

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
type CacheEntry = (SafetyCheck, i64);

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
            http: reqwest::Client::new(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Return a cached check if it exists and is younger than 300 seconds.
    fn get_cached(&self, mint: &str, now: i64) -> Option<SafetyCheck> {
        let cache = self.cache.lock().ok()?;
        let (check, cached_at) = cache.get(mint)?;
        if now - cached_at < 300 {
            Some(check.clone())
        } else {
            None
        }
    }

    /// Insert a check into the cache.
    fn insert_cache(&self, mint: &str, check: &SafetyCheck, now: i64) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(mint.to_string(), (check.clone(), now));
        }
    }
}

#[async_trait::async_trait]
impl SafetyGate for TokensafeClient {
    async fn check_token(&self, mint: &str) -> anyhow::Result<SafetyCheck> {
        let now = chrono::Utc::now().timestamp();

        // Check cache first.
        if let Some(cached) = self.get_cached(mint, now) {
            return Ok(cached);
        }

        // Call Tokensafe lite endpoint.
        let url = format!("{}/v1/check/lite?mint={}", self.config.tokensafe_url, mint);

        let response = match self.http.get(&url).send().await {
            Ok(resp) => resp,
            Err(e) => {
                warn!(mint, error = %e, "tokensafe request failed, marking unsafe");
                let check = SafetyCheck {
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
                let check = SafetyCheck {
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

        let check = SafetyCheck {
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
