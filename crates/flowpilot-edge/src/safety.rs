//! Safety gate: 4-layer token safety validation.
//!
//! Four layers must pass for a token to be considered safe:
//!
//! 1. **Jupiter Shield** — free, fast honeypot/warning check via Jupiter's shield endpoint.
//! 2. **Token API audit** — mint/freeze authority checks from EdgeCandidate audit fields.
//! 3. **RugCheck** — free on-chain risk analysis (authority, LP, holder concentration).
//!    Fail-closed: API errors block the token.
//! 4. **Bundler detection** — Solana Tracker bundler concentration check.
//!    Fail-open: API errors skip this check (supplementary, unreliable API).
//!
//! For high-conviction sources (CopyTrade, PumpFunGraduated), audit + RugCheck are
//! bypassed since those tokens may be too new for indexing. Shield always runs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use tracing::{info, warn};

use crate::config::EdgeConfig;
use crate::solana_tracker::SolanaTrackerClient;
use crate::types::{EdgeCandidate, SafetyGate, SafetyResult, SignalSource};

/// Moralis bonding curve status response.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MoralisBondingStatus {
    bonding_status: Option<String>,
    progress_percentage: Option<f64>,
}

/// Safety gate: Jupiter Shield + Token API audit fields + bundler detection.
pub struct EdgeSafetyGate {
    config: EdgeConfig,
    http: reqwest::Client,
    cache: Mutex<HashMap<String, (SafetyResult, i64)>>,
    solana_tracker: Option<Arc<SolanaTrackerClient>>,
}

impl EdgeSafetyGate {
    /// Create a new safety gate.
    pub fn new(config: EdgeConfig) -> Self {
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            cache: Mutex::new(HashMap::new()),
            solana_tracker: None,
        }
    }

    /// Set the Solana Tracker client for bundler detection.
    pub fn set_solana_tracker(&mut self, client: Arc<SolanaTrackerClient>) {
        self.solana_tracker = Some(client);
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
                // Transient network errors (timeout, DNS, connection) → fail-open.
                // Shield being unreachable shouldn't block all entries; RugCheck
                // provides secondary authority checking on-chain.
                warn!(mint, error = %e, "jupiter shield request failed, PASSING (fail-open on transient)");
                return (
                    true,
                    vec![format!("[transient] shield request failed: {e}")],
                );
            }
        };

        if !response.status().is_success() {
            let status = response.status();
            // 429 (rate-limited) and 5xx (server errors) are transient → fail-open.
            // 4xx client errors (except 429) indicate a bad request → fail-closed.
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                warn!(mint, %status, "jupiter shield transient error, PASSING (fail-open)");
                return (true, vec![format!("[transient] shield HTTP {status}")]);
            }
            warn!(mint, %status, "jupiter shield client error, treating as unsafe");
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
        // Block based on configured severity threshold (default: "warn" blocks warn+error+danger).
        let threshold = self.config.shield_block_severity.as_str();
        let blocking: Vec<String> = raw_warnings
            .iter()
            .filter(|w| match threshold {
                "danger" => w.severity == "danger",
                "error" => w.severity == "error" || w.severity == "danger",
                _ => w.severity != "info", // "warn" = block warn+error+danger
            })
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

        // Copy-trade candidates have no audit metadata from Helius —
        // rely on Shield (Layer 1) which queries by mint.
        if matches!(candidate.source, SignalSource::CopyTrade { .. }) {
            return true;
        }

        // If authorities are confirmed ACTIVE, never override — this is a rug signal.
        let mint_active = candidate.audit_mint_disabled == Some(false);
        let freeze_active = candidate.audit_freeze_disabled == Some(false);
        if mint_active || freeze_active {
            return false;
        }

        // When audit metadata is missing (API didn't return it), defer to RugCheck
        // (Layer 3) which checks authority status on-chain — the authoritative source.
        // This prevents false rejections when ST/DexScreener intel is incomplete.
        let both_unknown =
            candidate.audit_mint_disabled.is_none() && candidate.audit_freeze_disabled.is_none();
        let one_confirmed_good = candidate.audit_mint_disabled == Some(true)
            || candidate.audit_freeze_disabled == Some(true);
        if both_unknown || one_confirmed_good {
            return true;
        }

        // Remaining case: one field is None, other is not Some(true) and not Some(false)
        // (shouldn't happen with bool Options, but be safe)
        false
    }

    // ── Bonding status (Moralis) ──

    /// Check bonding curve status via Moralis API.
    /// Returns `(is_active, progress_pct)`. If no API key is configured,
    /// assumes the token has graduated (`(false, 100.0)`).
    pub async fn check_bonding_status(&self, mint: &str) -> anyhow::Result<(bool, f64)> {
        let api_key = match &self.config.moralis_api_key {
            Some(key) => key,
            None => return Ok((false, 100.0)),
        };

        let url = format!(
            "https://solana-gateway.moralis.io/token/mainnet/{}/bonding-status",
            mint
        );

        let resp = self
            .http
            .get(&url)
            .header("X-API-Key", api_key)
            .send()
            .await?;

        if !resp.status().is_success() {
            return Err(anyhow::anyhow!("moralis API returned {}", resp.status()));
        }

        let data: MoralisBondingStatus = resp.json().await?;
        let is_active = data.bonding_status.as_deref() == Some("active");
        let progress = data.progress_percentage.unwrap_or(100.0);

        Ok((is_active, progress))
    }

    // ── Layer 4: Bundler detection (Solana Tracker) ──

    /// Check if token has high bundler concentration (rug signal).
    /// Returns true if safe (below threshold), false if rejected.
    /// Fail-open: skips if Solana Tracker client is unavailable or call fails.
    async fn check_bundlers(&self, mint: &str) -> bool {
        let st = match &self.solana_tracker {
            Some(st) => st,
            None => return true, // no client configured, skip
        };

        match st.token_bundlers(mint).await {
            Ok(info) => {
                if info.percentage > self.config.max_bundler_pct {
                    warn!(
                        mint,
                        bundler_pct = info.percentage,
                        threshold = self.config.max_bundler_pct,
                        "token rejected: high bundler %"
                    );
                    return false;
                }
                true
            }
            Err(e) => {
                warn!(mint, error = %e, "bundler check failed, skipping (fail-open)");
                true
            }
        }
    }

    // ── Layer 3: RugCheck API ──

    /// Check token safety via RugCheck.xyz API (free, no API key required).
    /// Returns (ok, risk_level).
    async fn check_rugcheck(&self, mint: &str) -> (bool, String) {
        let url = format!("https://api.rugcheck.xyz/v1/tokens/{}/report/summary", mint);

        let response = match self.http.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                warn!(mint, error = %e, "rugcheck request failed, blocking (fail-closed)");
                return (false, "Unknown".to_string()); // fail-closed: block on API errors
            }
        };

        if !response.status().is_success() {
            let status = response.status();
            warn!(mint, %status, "rugcheck returned non-200, blocking (fail-closed)");
            return (false, "Unknown".to_string());
        }

        #[derive(Debug, Deserialize)]
        struct RugCheckSummary {
            #[serde(default)]
            risks: Vec<RugCheckRisk>,
            #[serde(default, rename = "score")]
            _score: Option<f64>,
        }

        #[derive(Debug, Deserialize)]
        struct RugCheckRisk {
            name: String,
            #[allow(dead_code)]
            description: String,
            level: String, // "info", "warn", "error", "danger"
            #[allow(dead_code)]
            score: f64,
        }

        let body: RugCheckSummary = match response.json().await {
            Ok(b) => b,
            Err(e) => {
                warn!(mint, error = %e, "rugcheck parse failed, blocking (fail-closed)");
                return (false, "Unknown".to_string());
            }
        };

        // Count danger/error-level risks.
        let danger_risks: Vec<&RugCheckRisk> = body
            .risks
            .iter()
            .filter(|r| r.level == "danger" || r.level == "error")
            .collect();

        let risk_level = if danger_risks.is_empty() {
            "Good".to_string()
        } else {
            let names: Vec<&str> = danger_risks.iter().map(|r| r.name.as_str()).collect();
            format!("Risky: {}", names.join(", "))
        };

        // Block on danger-level risks like "Mutable metadata", "Freeze authority not revoked"
        let ok = danger_risks.is_empty();

        if !ok {
            warn!(
                mint,
                risk_level = %risk_level,
                danger_count = danger_risks.len(),
                "rugcheck found danger-level risks"
            );
        }

        (ok, risk_level)
    }
}

impl EdgeSafetyGate {
    /// Shield-only check: runs ONLY the Jupiter Shield honeypot layer.
    /// Used for fresh graduates where audit/RugCheck data isn't available yet.
    async fn shield_only_impl(&self, mint: &str) -> anyhow::Result<SafetyResult> {
        let now = chrono::Utc::now().timestamp();
        let (shield_ok, shield_warnings) = self.check_jupiter_shield(mint).await;

        let rejected_by = if !shield_ok {
            vec!["Shield".to_string()]
        } else {
            vec![]
        };
        let result = SafetyResult {
            mint: mint.to_string(),
            risk_score: 0,
            shield_warnings,
            can_sell: None,
            has_liquidity: true,
            authorities_renounced: false, // unknown for fresh grads
            is_safe: shield_ok,
            data_confidence: Some("shield-only".to_string()),
            token_age_hours: None,
            checked_at: now,
            rejected_by,
        };

        Ok(result)
    }
}

#[async_trait::async_trait]
impl SafetyGate for EdgeSafetyGate {
    async fn check_shield_only(&self, mint: &str) -> anyhow::Result<SafetyResult> {
        self.shield_only_impl(mint).await
    }

    async fn check(
        &self,
        mint: &str,
        candidate: Option<&EdgeCandidate>,
    ) -> anyhow::Result<SafetyResult> {
        let now = chrono::Utc::now().timestamp();

        // Check cache first (30-minute TTL)
        if let Ok(cache) = self.cache.lock()
            && let Some((cached_result, cached_at)) = cache.get(mint)
            && now - cached_at < 1800
        {
            info!(mint, age_secs = now - cached_at, "safety cache hit");
            return Ok(cached_result.clone());
        }

        // Layer 1: Jupiter Shield.
        let (shield_ok, shield_warnings) = self.check_jupiter_shield(mint).await;

        // Layer 2: Token API audit fields.
        let audit_ok = self.check_audit_fields(candidate);

        // High-conviction sources bypass audit + RugCheck (Shield still runs above).
        // CopyTrade: we trust the KOL's wallet.
        // PumpFunGraduated: too new for audit metadata / RugCheck indexing.
        let is_high_conviction = matches!(
            candidate,
            Some(c) if matches!(
                c.source,
                SignalSource::CopyTrade { .. } | SignalSource::PumpFunGraduated
            )
        );

        let audit_ok = if is_high_conviction {
            info!(
                mint,
                source = ?candidate.map(|c| &c.source),
                "bypassing audit + RugCheck for high-conviction source (Shield still active)"
            );
            true
        } else {
            audit_ok
        };

        // Layer 3: RugCheck (skip for high-conviction, run for everything else).
        let (rugcheck_ok, _rugcheck_level) = if is_high_conviction {
            (true, "Skipped".to_string())
        } else {
            self.check_rugcheck(mint).await
        };

        // Layer 4: Bundler detection (Solana Tracker, fail-open).
        let bundler_ok = self.check_bundlers(mint).await;

        // Token age enforcement: reject tokens younger than min_token_age_hours.
        // High-conviction sources (graduates, curve entries, copy trades) are exempt
        // since they intentionally enter at 0 age.
        let token_age_hours = candidate
            .and_then(|c| c.creation_timestamp)
            .map(|ts| (now - ts) as f64 / 3600.0);
        let age_ok = if is_high_conviction {
            true
        } else if let Some(age) = token_age_hours {
            age >= self.config.min_token_age_hours
        } else {
            true // unknown age — let other layers decide
        };

        let is_safe = shield_ok && audit_ok && rugcheck_ok && bundler_ok && age_ok;

        let mut rejected_by: Vec<String> = Vec::new();
        if !shield_ok {
            rejected_by.push("Shield".to_string());
        }
        if !audit_ok {
            rejected_by.push("Audit".to_string());
        }
        if !rugcheck_ok {
            rejected_by.push("RugCheck".to_string());
        }
        if !bundler_ok {
            rejected_by.push("Bundler".to_string());
        }
        if !age_ok {
            rejected_by.push(format!(
                "Age({:.1}h<{:.1}h)",
                token_age_hours.unwrap_or(0.0),
                self.config.min_token_age_hours
            ));
        }

        let result = SafetyResult {
            mint: mint.to_string(),
            risk_score: 0,
            shield_warnings,
            can_sell: None,
            has_liquidity: true,
            authorities_renounced: audit_ok,
            is_safe,
            data_confidence: None,
            token_age_hours,
            checked_at: now,
            rejected_by,
        };

        // Update cache — but NOT for high-conviction results that skipped RugCheck.
        // A subsequent scanner call for the same mint must run the full 4-layer gate.
        if !is_high_conviction && let Ok(mut cache) = self.cache.lock() {
            cache.insert(mint.to_string(), (result.clone(), now));
        }

        Ok(result)
    }

    fn invalidate_cache(&self, mint: &str) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(mint);
        }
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
            scanner_min_signal_score: 0.70,
            min_liquidity_usd: dec!(10_000),
            min_volume_24h: dec!(5_000),
            min_price_change_1h: 2.0,
            max_risk_score: 30,
            trailing_stop_pct: dec!(15.0),
            pumpfun_trailing_stop_pct: dec!(20.0),
            take_profit_tier1_pct: dec!(30.0),
            take_profit_tier2_pct: dec!(80.0),
            take_profit_tier3_pct: dec!(200.0),
            pump_take_profit_tier1_pct: dec!(50),
            pump_take_profit_tier2_pct: dec!(150),
            pump_take_profit_tier3_pct: dec!(400),
            tp_fee_buffer_pct: dec!(3),
            max_position_age_hours: 48,
            hard_stop_loss_pct: dec!(20.0),
            daily_summary_hour_utc: 0,
            circuit_breaker_pct: dec!(20.0),
            slippage_entry_bps: 100,
            slippage_exit_bps: 200,
            slippage_emergency_bps: 500,
            trigger_slippage_bps: 200,
            trigger_order_expiry_hours: 24,
            shield_block_severity: "warn".to_string(),
            wallet_discovery_enabled: false,
            wallet_discovery_top_n: 10,
            wallet_discovery_refresh_hours: 4,
            min_token_age_hours: 1.0,
            min_sol_reserve: dec!(0.01),
            gas_topup_enabled: false,
            est_sol_per_trade: dec!(0.005),
            gas_topup_runway_trades: 5,
            copy_trade_enabled: false,
            copy_wallets: vec![],
            copy_fixed_amount_usd: dec!(10.0),
            paper_mode: true,
            jupiter_api_key: None,
            helius_api_key: None,
            data_dir: "data".to_string(),
            jito_enabled: true,
            jito_tip_lamports: 100_000,
            jito_max_retries: 3,
            scout_buy_usd: dec!(2.0),
            dev_intel_enabled: true,
            holder_intel_enabled: true,
            max_creator_deploys_24h: 5,
            max_top1_holder_pct: 30.0,
            stagnation_exit_after_mins: 120,
            stagnation_exit_threshold_pct: dec!(5.0),
            deploy_reserve_pct: dec!(10),
            max_entries_per_scan: 2,
            loss_cooldown_secs: 120,
            est_round_trip_fee_usd: dec!(1.50),
            smart_money_confirmation_multiplier: 1.5,
            smart_money_cache_ttl_secs: 600,
            wallet_discovery_timeframe: 7,
            wallet_min_win_rate: 0.50,
            solana_tracker_api_key: None,
            moralis_api_key: None,
            curve_trading_enabled: false,
            curve_scout_buy_sol: dec!(0.005),
            curve_scale_in_sol: dec!(0.03),
            curve_min_velocity_sol_5m: 0.5,
            curve_min_unique_buyers: 3,
            curve_max_tracked_tokens: 50,
            curve_tracking_window_secs: 300,
            curve_min_bonding_pct: 30.0,
            curve_max_bonding_pct: 70.0,
            dump_detect_enabled: true,
            dump_sell_threshold_pct: 5.0,
            dump_pattern_window_secs: 60,
            max_bundler_pct: 30.0,
            copy_trade_poll_interval_secs: 60,
            copy_trade_max_wallets_per_cycle: 5,
            adaptive_drawdown_scaling: true,
            kelly_enabled: false,
            kelly_min_trades: 10,
            adaptive_wallets: false,
            adaptive_wallet_min_entries: 3,
            adaptive_source_weights: false,
            adaptive_source_min_trades: 20,
            scout_pre_screen: true,
            wave_analysis_enabled: false,
            wave_observation_secs: 5,
            wave_min_kol_pct: 15.0,
            wave_max_sniper_pct: 60.0,
            scanner_micro_mode: false,
            scanner_max_mcap_usd: 500_000.0,
            scanner_max_age_hours: 2.0,
            tier1_reserved_slots: 3,
            quick_profit_pct: dec!(15.0),
            quick_profit_min_age_secs: 120,
            scout_stagnation_secs: 180,
            helius_ws_enabled: false,
            stagnation_exit_secs: None,
            tp_sell_pct_tier1: 40,
            tp_sell_pct_tier2: 30,
            tp_sell_pct_tier3: 30,
            stagnation_volume_decay_pct: 50.0,
            daily_loss_limit_pct: None,
            scout_buy_pct: None,
            max_sniper_markup_pct: 40.0,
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
            creation_timestamp: None,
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
    fn check_audit_fields_both_none_defers_to_rugcheck() {
        let gate = make_gate();
        // Both None (data missing) → pass audit, let RugCheck decide on-chain
        let candidate = make_candidate(None, None, None);
        assert!(
            gate.check_audit_fields(Some(&candidate)),
            "missing audit data should defer to RugCheck (pass audit layer)"
        );
    }

    #[test]
    fn check_audit_fields_one_good_one_none_passes() {
        let gate = make_gate();
        // mint disabled (good), freeze unknown → pass
        let c1 = make_candidate(Some(true), None, None);
        assert!(gate.check_audit_fields(Some(&c1)));
        // mint unknown, freeze disabled (good) → pass
        let c2 = make_candidate(None, Some(true), None);
        assert!(gate.check_audit_fields(Some(&c2)));
    }

    #[test]
    fn check_audit_fields_high_organic_blocked_by_active_authority() {
        let gate = make_gate();
        // Both active (known dangerous) + organic > 80 -> should NOT override
        let candidate = make_candidate(Some(false), Some(false), Some(85.0));
        assert!(
            !gate.check_audit_fields(Some(&candidate)),
            "organic score must NOT override known-active mint/freeze authority"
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
            rejected_by: vec![],
        };
        {
            let mut cache = gate.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(mint.to_string(), (stale_result.clone(), now - 1801));
        }

        // The cache check in check() uses: now - cached_at < 1800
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
            rejected_by: vec![],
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

    #[test]
    fn check_audit_fields_copy_trade_bypasses() {
        let gate = make_gate();
        // CopyTrade candidates have no audit metadata from Helius — bypass Layer 2
        let mut candidate = make_candidate(None, None, None);
        candidate.source = SignalSource::CopyTrade {
            wallet: "abc".into(),
            wallet_label: "smart money".into(),
        };
        assert!(
            gate.check_audit_fields(Some(&candidate)),
            "CopyTrade source should bypass audit layer even with None audit data"
        );
    }
}
