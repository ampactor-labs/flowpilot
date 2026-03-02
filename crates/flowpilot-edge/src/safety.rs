//! Triple safety gate (Jupiter Shield + Token API audit + Tokensafe).
//!
//! All three layers must pass for a token to be considered safe:
//!
//! 1. **Jupiter Shield** — free, fast warning check via Jupiter's shield endpoint.
//! 2. **Token API audit** — mint/freeze authority checks from EdgeCandidate audit fields.
//! 3. **Tokensafe lite** — deep risk analysis with rate-limiting and caching.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Deserialize;
use tokio::time::Instant;
use tracing::warn;

use crate::config::EdgeConfig;
use crate::types::{EdgeCandidate, SafetyGate, SafetyResult};

/// Internal response type for the Tokensafe lite endpoint.
#[derive(Debug, Deserialize)]
struct TokensafeLiteResponse {
    #[allow(dead_code)]
    mint: String,
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    symbol: String,
    risk_score: u32,
    #[allow(dead_code)]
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
}

/// Triple-layer safety gate.
pub struct EdgeSafetyGate {
    config: EdgeConfig,
    http: reqwest::Client,
    rate_limiter: Mutex<Instant>,
    cache: Mutex<HashMap<String, (SafetyResult, i64)>>,
}

impl EdgeSafetyGate {
    /// Create a new safety gate.
    pub fn new(config: EdgeConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::new(),
            // Initialize 10s in the past so the first call isn't delayed.
            rate_limiter: Mutex::new(Instant::now() - std::time::Duration::from_secs(10)),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Jupiter base URL: api.jup.ag with key, lite-api.jup.ag without.
    fn jupiter_base_url(&self) -> &str {
        if self.config.jupiter_api_key.is_some() {
            "https://api.jup.ag"
        } else {
            "https://lite-api.jup.ag"
        }
    }

    /// Attach the Jupiter API key header if configured.
    fn add_api_key(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(ref key) = self.config.jupiter_api_key {
            builder.header("x-api-key", key)
        } else {
            builder
        }
    }

    // ── Layer 1: Jupiter Shield ──

    async fn check_jupiter_shield(&self, mint: &str) -> (bool, Vec<String>) {
        let url = format!("{}/ultra/v1/shield?mints={}", self.jupiter_base_url(), mint);
        let req = self.add_api_key(self.http.get(&url));

        let response = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                warn!(mint, error = %e, "jupiter shield request failed, treating as unsafe");
                return (false, vec![format!("shield request failed: {e}")]);
            }
        };

        if !response.status().is_success() {
            let status = response.status();
            warn!(mint, %status, "jupiter shield returned non-200, treating as unsafe");
            return (false, vec![format!("shield HTTP {status}")]);
        }

        let body: HashMap<String, Vec<String>> = match response.json().await {
            Ok(b) => b,
            Err(e) => {
                warn!(mint, error = %e, "jupiter shield parse failed, treating as unsafe");
                return (false, vec![format!("shield parse error: {e}")]);
            }
        };

        let warnings = body.get(mint).cloned().unwrap_or_default();
        let ok = warnings.is_empty();
        (ok, warnings)
    }

    // ── Layer 2: Token API audit fields ──

    fn check_audit_fields(&self, candidate: Option<&EdgeCandidate>) -> bool {
        let candidate = match candidate {
            Some(c) => c,
            None => return true, // data unavailable, skip
        };

        let mint_ok = candidate.audit_mint_disabled == Some(true);
        let freeze_ok = candidate.audit_freeze_disabled == Some(true);

        if mint_ok && freeze_ok {
            return true;
        }

        // Exception: high organic score overrides incomplete audit data.
        if candidate.organic_score > Some(80.0) {
            return true;
        }

        false
    }

    // ── Layer 3: Tokensafe lite ──

    async fn check_tokensafe(&self, mint: &str) -> (bool, u32, Option<bool>, bool, bool) {
        let now = chrono::Utc::now().timestamp();

        // Check cache (30-minute TTL).
        if let Ok(cache) = self.cache.lock()
            && let Some((cached, cached_at)) = cache.get(mint)
            && now - cached_at < 1800
        {
            return (
                cached.is_safe,
                cached.risk_score,
                cached.can_sell,
                cached.has_liquidity,
                cached.authorities_renounced,
            );
        }

        // Rate limiter: enforce 6-second gap.
        {
            let last = {
                let guard = self.rate_limiter.lock().unwrap();
                *guard
            };
            let elapsed = last.elapsed();
            let min_gap = std::time::Duration::from_secs(6);
            if elapsed < min_gap {
                tokio::time::sleep(min_gap - elapsed).await;
            }
            // Update last-call timestamp.
            let mut guard = self.rate_limiter.lock().unwrap();
            *guard = Instant::now();
        }

        let url = format!("{}/v1/check/lite?mint={}", self.config.tokensafe_url, mint);

        let response = match self.http.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                warn!(mint, error = %e, "tokensafe request failed, marking unsafe");
                return (false, 100, None, false, false);
            }
        };

        if !response.status().is_success() {
            let status = response.status();
            warn!(mint, %status, "tokensafe returned non-200, marking unsafe");
            return (false, 100, None, false, false);
        }

        let resp: TokensafeLiteResponse = match response.json().await {
            Ok(r) => r,
            Err(e) => {
                warn!(mint, error = %e, "tokensafe parse failed, marking unsafe");
                return (false, 100, None, false, false);
            }
        };

        let tokensafe_ok = resp.risk_score <= self.config.max_risk_score
            && resp.can_sell != Some(false)
            && resp.has_liquidity;

        (
            tokensafe_ok,
            resp.risk_score,
            resp.can_sell,
            resp.has_liquidity,
            resp.authorities_renounced,
        )
    }
}

#[async_trait::async_trait]
impl SafetyGate for EdgeSafetyGate {
    async fn check(
        &self,
        mint: &str,
        candidate: Option<&EdgeCandidate>,
    ) -> anyhow::Result<SafetyResult> {
        let now = chrono::Utc::now().timestamp();

        // Layer 1: Jupiter Shield.
        let (shield_ok, shield_warnings) = self.check_jupiter_shield(mint).await;

        // Layer 2: Token API audit fields.
        let audit_ok = self.check_audit_fields(candidate);

        // Layer 3: Tokensafe lite.
        let (tokensafe_ok, risk_score, can_sell, has_liquidity, authorities_renounced) =
            self.check_tokensafe(mint).await;

        // Composite decision: all three gates must pass.
        let is_safe = shield_ok && audit_ok && tokensafe_ok;

        let result = SafetyResult {
            mint: mint.to_string(),
            risk_score,
            shield_warnings,
            can_sell,
            has_liquidity,
            authorities_renounced,
            is_safe,
            checked_at: now,
        };

        // Update cache.
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(mint.to_string(), (result.clone(), now));
        }

        Ok(result)
    }
}
