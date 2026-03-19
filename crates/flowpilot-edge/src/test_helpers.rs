//! Test helpers and mock infrastructure for the edge strategy crate.
#![allow(dead_code)]
//!
//! Provides configurable mock implementations for the four core traits
//! (`SwapExecutor`, `TriggerManager`, `TokenScanner`, `SafetyGate`) used
//! throughout entry and exit path testing.
//!
//! `SwapExecutor`, `TriggerManager`, and `TokenScanner` already have auto-mocks
//! via `mockall::automock` on their trait definitions (see `types.rs`). This
//! module adds a hand-written `MockSafetyGate` because `SafetyGate` has default
//! method implementations that `automock` cannot handle cleanly, plus a
//! `make_test_config` factory for building minimal `EdgeConfig` values.

use std::sync::Mutex;

use async_trait::async_trait;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::config::EdgeConfig;
use crate::types::{EdgeCandidate, SafetyGate, SafetyResult, SignalSource};

// ── EdgeConfig factory ──

/// Construct a minimal `EdgeConfig` suitable for unit tests.
///
/// Uses a temporary data directory so tests never touch the filesystem under
/// `data/`. Caller can override individual fields after construction.
pub(crate) fn make_test_config() -> EdgeConfig {
    EdgeConfig {
        enabled: true,
        scan_interval_secs: 300,
        fast_tick_secs: 2,
        telegram_summary_interval_ticks: 20,
        max_positions: 4,
        seed_budget_usd: dec!(100.00),
        compound_profits: false,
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
        copy_trade_enabled: false,
        copy_wallets: vec![],
        copy_fixed_amount_usd: dec!(10.0),
        wallet_discovery_enabled: false,
        wallet_discovery_top_n: 10,
        wallet_discovery_refresh_hours: 4,
        min_token_age_hours: 1.0,
        min_sol_reserve: dec!(0.01),
        gas_topup_enabled: false,
        est_sol_per_trade: dec!(0.005),
        gas_topup_runway_trades: 5,
        paper_mode: true,
        jupiter_api_key: None,
        helius_api_key: None,
        data_dir: "data/edge-test".to_string(),
        jito_enabled: false,
        jito_tip_lamports: 100_000,
        jito_max_retries: 3,
        scout_buy_usd: dec!(2.0),
        dev_intel_enabled: false,
        holder_intel_enabled: false,
        max_creator_deploys_24h: 5,
        max_top1_holder_pct: 30.0,
        stagnation_exit_after_mins: 120,
        stagnation_exit_threshold_pct: dec!(5.0),
        scout_stagnation_secs: 180,
        quick_profit_pct: dec!(15.0),
        quick_profit_min_age_secs: 120,
        helius_ws_enabled: false,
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
        dump_detect_enabled: false,
        dump_sell_threshold_pct: 5.0,
        dump_pattern_window_secs: 60,
        max_bundler_pct: 30.0,
        copy_trade_poll_interval_secs: 60,
        copy_trade_max_wallets_per_cycle: 5,
        adaptive_drawdown_scaling: false,
        kelly_enabled: false,
        kelly_min_trades: 10,
        adaptive_wallets: false,
        adaptive_wallet_min_entries: 3,
        adaptive_source_weights: false,
        adaptive_source_min_trades: 20,
        scout_pre_screen: false,
        wave_analysis_enabled: false,
        wave_observation_secs: 5,
        wave_min_kol_pct: 15.0,
        wave_max_sniper_pct: 60.0,
        scanner_micro_mode: false,
        scanner_max_mcap_usd: 500_000.0,
        scanner_max_age_hours: 2.0,
        tier1_reserved_slots: 1,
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

// ── MockSafetyGate ──

/// Result mode for `MockSafetyGate`.
#[derive(Debug, Clone)]
pub(crate) enum SafetyMode {
    /// Always return `is_safe = true`.
    AlwaysPass,
    /// Always return `is_safe = false`.
    AlwaysFail,
    /// Pass for mints in the list, fail for all others.
    PassForMints(Vec<String>),
    /// Fail for mints in the list, pass for all others.
    FailForMints(Vec<String>),
}

/// Configurable `SafetyGate` mock.
///
/// Records every mint checked and returns results according to the configured
/// `SafetyMode`. No network calls are made.
pub(crate) struct MockSafetyGate {
    mode: SafetyMode,
    /// Sorted list of mints that were checked (for assertion in tests).
    pub checked_mints: Mutex<Vec<String>>,
}

impl MockSafetyGate {
    /// Create a new mock in the given mode.
    pub(crate) fn new(mode: SafetyMode) -> Self {
        Self {
            mode,
            checked_mints: Mutex::new(Vec::new()),
        }
    }

    fn make_result(&self, mint: &str, is_safe: bool) -> SafetyResult {
        SafetyResult {
            mint: mint.to_string(),
            risk_score: if is_safe { 5 } else { 80 },
            shield_warnings: vec![],
            can_sell: Some(is_safe),
            has_liquidity: is_safe,
            authorities_renounced: is_safe,
            is_safe,
            data_confidence: Some("mock".to_string()),
            token_age_hours: Some(2.0),
            checked_at: chrono::Utc::now().timestamp(),
            rejected_by: if is_safe {
                vec![]
            } else {
                vec!["MockSafetyGate".to_string()]
            },
        }
    }
}

#[async_trait]
impl SafetyGate for MockSafetyGate {
    async fn check(
        &self,
        mint: &str,
        _candidate: Option<&EdgeCandidate>,
    ) -> anyhow::Result<SafetyResult> {
        self.checked_mints.lock().unwrap().push(mint.to_string());
        let is_safe = match &self.mode {
            SafetyMode::AlwaysPass => true,
            SafetyMode::AlwaysFail => false,
            SafetyMode::PassForMints(mints) => mints.iter().any(|m| m == mint),
            SafetyMode::FailForMints(mints) => !mints.iter().any(|m| m == mint),
        };
        Ok(self.make_result(mint, is_safe))
    }
}

// ── EdgeCandidate factory ──

/// Build a minimal `EdgeCandidate` for unit tests.
///
/// Defaults to JupiterOrganicScore source with score 0.8 and healthy liquidity.
/// Caller can override fields as needed.
pub(crate) fn make_candidate(mint: &str, symbol: &str, score: f64) -> EdgeCandidate {
    EdgeCandidate {
        mint: mint.to_string(),
        symbol: symbol.to_string(),
        name: format!("{symbol} Token"),
        price_usd: 1.0,
        price_change_5m: 3.0,
        price_change_1h: 10.0,
        price_change_24h: 25.0,
        volume_24h: 100_000.0,
        liquidity_usd: 500_000.0,
        market_cap: Some(2_000_000.0),
        organic_score: Some(70.0),
        holder_count: Some(500),
        audit_mint_disabled: Some(true),
        audit_freeze_disabled: Some(true),
        source: SignalSource::JupiterOrganicScore,
        signal_score: score,
        discovered_at: chrono::Utc::now().timestamp(),
        decimals: 9,
        buy_pressure_1h: Some(0.65),
        creation_timestamp: None,
    }
}
