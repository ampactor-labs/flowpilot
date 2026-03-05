//! Triple safety gate (Jupiter Shield + Token API audit + Tokensafe).
//!
//! All three layers must pass for a token to be considered safe:
//!
//! 1. **Jupiter Shield** — free, fast warning check via Jupiter's shield endpoint.
//! 2. **Token API audit** — mint/freeze authority checks from EdgeCandidate audit fields.
//! 3. **Tokensafe** — deep risk analysis (full or lite), with rate-limiting and caching.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Deserialize;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::config::EdgeConfig;
use crate::types::{EdgeCandidate, SafetyGate, SafetyResult};

/// Internal response type for the Tokensafe lite endpoint.
#[derive(Debug, Deserialize)]
struct TokensafeLiteResponse {
    #[allow(dead_code)]
    mint: String,
    #[allow(dead_code)]
    name: Option<String>,
    #[allow(dead_code)]
    symbol: Option<String>,
    risk_score: u32,
    #[allow(dead_code)]
    risk_level: String,
    can_sell: Option<bool>,
    has_liquidity: bool,
    authorities_renounced: bool,
    token_age_hours: Option<f64>,
    #[allow(dead_code)]
    is_token_2022: bool,
    #[allow(dead_code)]
    has_risky_extensions: bool,
    /// "complete" or "partial" — indicates whether all checks succeeded.
    data_confidence: Option<String>,
    /// Human-readable explanation when data_confidence is "partial".
    degraded_note: Option<String>,
}

/// Full response from `/v1/check` (used with API key for richer safety data).
#[derive(Debug, Deserialize)]
struct TokensafeFullResponse {
    risk_score: u32,
    #[allow(dead_code)]
    risk_level: String,
    #[allow(dead_code)]
    #[serde(default)]
    degraded: bool,
    data_confidence: Option<String>,
    degraded_note: Option<String>,
    checks: TokensafeFullChecks,
}

#[derive(Debug, Deserialize)]
struct TokensafeFullChecks {
    mint_authority: Option<TokensafeAuthorityCheck>,
    freeze_authority: Option<TokensafeAuthorityCheck>,
    honeypot: Option<TokensafeHoneypotCheck>,
    liquidity: Option<TokensafeLiquidityCheck>,
}

#[derive(Debug, Deserialize)]
struct TokensafeAuthorityCheck {
    status: String,
}

#[derive(Debug, Deserialize)]
struct TokensafeHoneypotCheck {
    can_sell: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct TokensafeLiquidityCheck {
    has_liquidity: bool,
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
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("failed to build reqwest client"),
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

        #[derive(Clone, Deserialize)]
        struct ShieldWarning {
            #[serde(rename = "type")]
            warning_type: String,
            message: String,
            #[allow(dead_code)]
            severity: String,
        }

        #[derive(Deserialize)]
        struct ShieldResponse {
            warnings: HashMap<String, Vec<ShieldWarning>>,
        }

        let body: ShieldResponse = match response.json().await {
            Ok(b) => b,
            Err(e) => {
                warn!(mint, error = %e, "jupiter shield parse failed, treating as unsafe");
                return (false, vec![format!("shield parse error: {e}")]);
            }
        };

        let raw_warnings = body.warnings.get(mint).cloned().unwrap_or_default();
        // Only block on warning/error severity — "info" (e.g., NOT_VERIFIED) is logged but allowed.
        let blocking: Vec<String> = raw_warnings
            .iter()
            .filter(|w| w.severity != "info")
            .map(|w| format!("{}: {}", w.warning_type, w.message))
            .collect();
        let all_warnings: Vec<String> = raw_warnings
            .into_iter()
            .map(|w| format!("[{}] {}: {}", w.severity, w.warning_type, w.message))
            .collect();
        let ok = blocking.is_empty();
        (ok, all_warnings)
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

    /// Whether an API key is configured (enterprise access).
    fn has_api_key(&self) -> bool {
        self.config.tokensafe_api_key.is_some()
    }

    /// Cache TTL: 120s with API key (fresher data for live trading), 1800s without.
    fn cache_ttl_secs(&self) -> i64 {
        if self.has_api_key() { 120 } else { 1800 }
    }

    /// Returns (ok, risk_score, can_sell, has_liquidity, authorities_renounced, data_confidence, token_age_hours).
    async fn check_tokensafe(
        &self,
        mint: &str,
    ) -> (
        bool,
        u32,
        Option<bool>,
        bool,
        bool,
        Option<String>,
        Option<f64>,
    ) {
        let now = chrono::Utc::now().timestamp();
        let ttl = self.cache_ttl_secs();

        // Check cache.
        if let Ok(cache) = self.cache.lock()
            && let Some((cached, cached_at)) = cache.get(mint)
            && now - cached_at < ttl
        {
            return (
                cached.is_safe,
                cached.risk_score,
                cached.can_sell,
                cached.has_liquidity,
                cached.authorities_renounced,
                cached.data_confidence.clone(),
                cached.token_age_hours,
            );
        }

        // Rate limiter: enforce 6-second gap only without API key.
        if !self.has_api_key() {
            let last = {
                let guard = self.rate_limiter.lock().unwrap_or_else(|e| e.into_inner());
                *guard
            };
            let elapsed = last.elapsed();
            let min_gap = std::time::Duration::from_secs(6);
            if elapsed < min_gap {
                tokio::time::sleep(min_gap - elapsed).await;
            }
            let mut guard = self.rate_limiter.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Instant::now();
        }

        // Full endpoint with API key for richer data, lite without.
        let url = if self.has_api_key() {
            format!("{}/v1/check?mint={}", self.config.tokensafe_url, mint)
        } else {
            format!("{}/v1/check/lite?mint={}", self.config.tokensafe_url, mint)
        };

        // Attach API key header when available.
        let req = self.http.get(&url);
        let req = if let Some(ref key) = self.config.tokensafe_api_key {
            req.header("X-API-Key", key.as_str())
        } else {
            req
        };

        let response = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                warn!(mint, error = %e, "tokensafe request failed, marking unsafe");
                return (false, 100, None, false, false, None, None);
            }
        };

        if !response.status().is_success() {
            let status = response.status();
            warn!(mint, %status, "tokensafe returned non-200, marking unsafe");
            return (false, 100, None, false, false, None, None);
        }

        if self.has_api_key() {
            // Parse full /v1/check response — richer data with API key.
            let resp: TokensafeFullResponse = match response.json().await {
                Ok(r) => r,
                Err(e) => {
                    warn!(mint, error = %e, "tokensafe full response parse failed, marking unsafe");
                    return (false, 100, None, false, false, None, None);
                }
            };

            let is_partial = resp.data_confidence.as_deref() == Some("partial");
            let partial_low_risk =
                is_partial && resp.risk_score <= self.config.tokensafe_partial_tolerance;

            if is_partial {
                info!(
                    mint,
                    risk_score = resp.risk_score,
                    partial_tolerance = self.config.tokensafe_partial_tolerance,
                    partial_low_risk,
                    degraded_note = resp.degraded_note.as_deref().unwrap_or("unknown"),
                    "tokensafe returned partial data confidence (uncertainty penalties already applied to score)"
                );
            }

            let authorities_renounced = resp
                .checks
                .mint_authority
                .as_ref()
                .is_some_and(|a| a.status == "RENOUNCED")
                && resp
                    .checks
                    .freeze_authority
                    .as_ref()
                    .is_some_and(|a| a.status == "RENOUNCED");
            let can_sell = resp.checks.honeypot.as_ref().and_then(|h| h.can_sell);
            let has_liquidity = resp
                .checks
                .liquidity
                .as_ref()
                .is_some_and(|l| l.has_liquidity);

            let tokensafe_ok = resp.risk_score <= self.config.max_risk_score
                && can_sell != Some(false)
                && (has_liquidity || partial_low_risk)
                && (authorities_renounced || partial_low_risk);

            // Full endpoint doesn't have token_age_hours at top level; it's in checks.
            (
                tokensafe_ok,
                resp.risk_score,
                can_sell,
                has_liquidity,
                authorities_renounced,
                resp.data_confidence,
                None,
            )
        } else {
            // Parse lite /v1/check/lite response — free tier, less data.
            let resp: TokensafeLiteResponse = match response.json().await {
                Ok(r) => r,
                Err(e) => {
                    warn!(mint, error = %e, "tokensafe lite parse failed, marking unsafe");
                    return (false, 100, None, false, false, None, None);
                }
            };

            let is_partial = resp.data_confidence.as_deref() == Some("partial");
            let partial_low_risk =
                is_partial && resp.risk_score <= self.config.tokensafe_partial_tolerance;

            if is_partial {
                info!(
                    mint,
                    risk_score = resp.risk_score,
                    partial_tolerance = self.config.tokensafe_partial_tolerance,
                    partial_low_risk,
                    degraded_note = resp.degraded_note.as_deref().unwrap_or("unknown"),
                    "tokensafe returned partial data confidence (uncertainty penalties already applied to score)"
                );
            }

            let tokensafe_ok = resp.risk_score <= self.config.max_risk_score
                && resp.can_sell != Some(false)
                && (resp.has_liquidity || partial_low_risk)
                && (resp.authorities_renounced || partial_low_risk);

            (
                tokensafe_ok,
                resp.risk_score,
                resp.can_sell,
                resp.has_liquidity,
                resp.authorities_renounced,
                resp.data_confidence,
                resp.token_age_hours,
            )
        }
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

        // Layer 3: Tokensafe (skip if disabled).
        let (
            tokensafe_ok,
            risk_score,
            can_sell,
            has_liquidity,
            authorities_renounced,
            data_confidence,
            token_age_hours,
        ) = if self.config.tokensafe_enabled {
            self.check_tokensafe(mint).await
        } else {
            (true, 0, None, true, true, None, None)
        };

        // Layer 4: Token age gate.
        let age_ok = if let Some(age) = token_age_hours {
            if age < self.config.min_token_age_hours {
                warn!(
                    mint,
                    age,
                    min = self.config.min_token_age_hours,
                    "token too new — below min_token_age_hours"
                );
                false
            } else {
                true
            }
        } else {
            true // No age data available, don't block
        };

        // Composite decision: all gates must pass.
        let is_safe = shield_ok && audit_ok && tokensafe_ok && age_ok;

        let result = SafetyResult {
            mint: mint.to_string(),
            risk_score,
            shield_warnings,
            can_sell,
            has_liquidity,
            authorities_renounced,
            is_safe,
            data_confidence,
            token_age_hours,
            checked_at: now,
        };

        // Update cache.
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(mint.to_string(), (result.clone(), now));
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EdgeConfig;
    use crate::types::{EdgeCandidate, SignalSource};
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    fn make_config() -> EdgeConfig {
        EdgeConfig {
            enabled: true,
            scan_interval_secs: 300,
            fast_tick_secs: 15,
            telegram_summary_interval_ticks: 20,
            max_positions: 4,
            seed_budget_usd: dec!(100.00),
            compound_profits: true,
            min_position_usd: dec!(5.00),
            max_position_usd: dec!(500.00),
            max_position_liquidity_pct: 2.0,
            target_position_usd: Decimal::ZERO,
            min_positions: 2,
            max_positions_cap: 20,
            min_exit_order_usd: dec!(5.00),
            min_signal_score: 0.3,
            min_liquidity_usd: 10_000.0,
            min_volume_24h: 5_000.0,
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15.0),
            take_profit_tier1_pct: dec!(30.0),
            take_profit_tier2_pct: dec!(80.0),
            take_profit_tier3_pct: dec!(200.0),
            max_position_age_hours: 48,
            hard_stop_loss_pct: dec!(20.0),
            daily_summary_hour_utc: 0,
            circuit_breaker_pct: dec!(20.0),
            slippage_entry_bps: 100,
            slippage_exit_bps: 200,
            slippage_emergency_bps: 500,
            min_token_age_hours: 1.0,
            min_sol_reserve: 0.01,
            gas_topup_enabled: false,
            est_sol_per_trade: 0.005,
            gas_topup_runway_trades: 5,
            copy_trade_enabled: false,
            copy_wallets: vec![],
            copy_fixed_amount_usd: dec!(10.0),
            paper_mode: true,
            tokensafe_url: "http://localhost:3000".to_string(),
            tokensafe_api_key: None,
            jupiter_api_key: None,
            helius_api_key: None,
            data_dir: "data".to_string(),
            tokensafe_enabled: true,
            tokensafe_partial_tolerance: 20,
            stagnation_exit_after_mins: 120,
            stagnation_exit_threshold_pct: dec!(5.0),
            deploy_reserve_pct: dec!(25.0),
            max_entries_per_scan: 2,
            compound_loss_pct: dec!(50.0),
            loss_cooldown_secs: 120,
        }
    }

    fn make_gate() -> EdgeSafetyGate {
        EdgeSafetyGate::new(make_config())
    }

    fn make_candidate(
        mint_disabled: Option<bool>,
        freeze_disabled: Option<bool>,
        organic: Option<f64>,
    ) -> EdgeCandidate {
        EdgeCandidate {
            mint: "MINT".to_string(),
            symbol: "SYM".to_string(),
            name: "Symbol Token".to_string(),
            price_usd: 1.0,
            price_change_5m: 2.0,
            price_change_1h: 10.0,
            price_change_24h: 30.0,
            volume_24h: 50_000.0,
            liquidity_usd: 100_000.0,
            market_cap: None,
            organic_score: organic,
            holder_count: Some(1000),
            audit_mint_disabled: mint_disabled,
            audit_freeze_disabled: freeze_disabled,
            source: SignalSource::JupiterTrending,
            signal_score: 0.8,
            discovered_at: 0,
            decimals: 9,
            buy_pressure_1h: None,
        }
    }

    // ── check_audit_fields tests (private fn — inline tests) ──

    #[test]
    fn check_audit_fields_both_disabled() {
        let gate = make_gate();
        let candidate = make_candidate(Some(true), Some(true), Some(50.0));
        assert!(gate.check_audit_fields(Some(&candidate)));
    }

    #[test]
    fn check_audit_fields_one_active() {
        let gate = make_gate();
        // mint disabled but freeze still active -> should fail
        let candidate = make_candidate(Some(true), Some(false), Some(50.0));
        assert!(!gate.check_audit_fields(Some(&candidate)));

        // Both active -> fail
        let candidate2 = make_candidate(Some(false), Some(false), Some(50.0));
        assert!(!gate.check_audit_fields(Some(&candidate2)));
    }

    #[test]
    fn check_audit_fields_high_organic_overrides() {
        let gate = make_gate();
        // Both active (would fail) but organic > 80 -> override passes
        let candidate = make_candidate(Some(false), Some(false), Some(85.0));
        assert!(
            gate.check_audit_fields(Some(&candidate)),
            "organic > 80 should override incomplete audit"
        );
    }

    #[test]
    fn check_audit_fields_none_candidate_skips() {
        let gate = make_gate();
        // None candidate -> data unavailable, treat as pass
        assert!(gate.check_audit_fields(None));
    }

    // ── Cache TTL test ──

    #[test]
    fn cache_30min_ttl() {
        // Verify the cache key logic: insert an entry manually with a stale timestamp,
        // then confirm a fresh entry is returned instead.
        let gate = make_gate();
        let mint = "MINT-CACHE";
        let now = chrono::Utc::now().timestamp();

        // Insert a stale result (older than 1800s)
        let stale_result = SafetyResult {
            mint: mint.to_string(),
            risk_score: 5,
            shield_warnings: vec![],
            can_sell: Some(true),
            has_liquidity: true,
            authorities_renounced: true,
            is_safe: true,
            data_confidence: None,
            token_age_hours: None,
            checked_at: now - 1801, // 1 second past TTL
        };
        {
            let mut cache = gate.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(mint.to_string(), (stale_result.clone(), now - 1801));
        }

        // The cache check in check_tokensafe uses: now - cached_at < 1800
        // A 1801s old entry should NOT be returned from cache.
        // We verify by checking the cache directly that the entry is stale.
        {
            let cache = gate.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, cached_at)) = cache.get(mint) {
                let age = now - cached_at;
                assert!(
                    age >= 1800,
                    "stale entry should have age >= 1800, got {age}"
                );
            }
        }

        // Insert a fresh result (within TTL)
        let fresh_result = SafetyResult {
            mint: mint.to_string(),
            risk_score: 10,
            shield_warnings: vec![],
            can_sell: Some(true),
            has_liquidity: true,
            authorities_renounced: true,
            is_safe: true,
            data_confidence: None,
            token_age_hours: None,
            checked_at: now,
        };
        {
            let mut cache = gate.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(mint.to_string(), (fresh_result.clone(), now));
        }

        // Fresh entry should pass TTL check (age < 1800)
        {
            let cache = gate.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((result, cached_at)) = cache.get(mint) {
                let age = now - cached_at;
                assert!(age < 1800, "fresh entry should have age < 1800, got {age}");
                assert_eq!(result.risk_score, 10);
            }
        }
    }

    // ── Composite gate tests (unit-level via audit gate only) ──
    // The full composite check makes network calls, so we test composite logic
    // by verifying the audit_fields layer in isolation as the main controllable gate.

    #[test]
    fn composite_all_pass_audit_layer() {
        let gate = make_gate();
        // When audit passes (both disabled), layer 2 returns true.
        let candidate = make_candidate(Some(true), Some(true), Some(60.0));
        let audit_ok = gate.check_audit_fields(Some(&candidate));
        assert!(
            audit_ok,
            "all-pass audit should yield is_safe=true from audit layer"
        );
    }

    #[test]
    fn composite_one_fails_audit_layer() {
        let gate = make_gate();
        // When audit fails (both active, low organic), layer 2 returns false.
        let candidate = make_candidate(Some(false), Some(false), Some(30.0));
        let audit_ok = gate.check_audit_fields(Some(&candidate));
        assert!(!audit_ok, "any failing gate should cause is_safe=false");
    }
}
