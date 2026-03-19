//! Edge trading strategy configuration.
//!
//! Contains [`EdgeConfig`] with all fields for on-chain limit orders
//! (Jupiter Trigger API), multi-source signal scoring, triple safety gate,
//! graduated take-profit tiers, and optional copy trading.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Configuration for the edge trading strategy.
///
/// On-chain limit orders (Jupiter Trigger API) for exits, multi-source signal
/// scoring, triple safety gate, graduated take-profit tiers, and optional
/// copy trading from smart-money wallets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EdgeConfig {
    /// Whether the edge strategy is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,

    // ── Scanning ──
    /// Seconds between scanning cycles.
    #[serde(default = "default_edge_scan_interval")]
    pub scan_interval_secs: u64,
    /// Seconds between fast ticks (price updates, trailing stops, trigger fills).
    #[serde(default = "default_edge_fast_tick_secs")]
    pub fast_tick_secs: u64,
    /// Fast ticks between Telegram portfolio summaries. 0 = disabled.
    #[serde(default = "default_edge_telegram_summary_ticks")]
    pub telegram_summary_interval_ticks: u64,
    /// Maximum simultaneous open positions (legacy; prefer target_position_usd + min/max caps).
    #[serde(default = "default_edge_max_positions")]
    pub max_positions: usize,
    /// Seed USD budget.
    #[serde(default = "default_edge_seed_budget")]
    pub seed_budget_usd: Decimal,

    // ── Dynamic Sizing ──
    /// Reinvest realized profits into effective budget.
    #[serde(default = "default_true")]
    pub compound_profits: bool,
    /// Minimum position size in USD (Jupiter Trigger API minimum is $5).
    #[serde(default = "default_edge_min_position_usd")]
    pub min_position_usd: Decimal,
    /// Maximum position size in USD.
    #[serde(default = "default_edge_max_position_usd")]
    pub max_position_usd: Decimal,
    /// Maximum percentage of pool liquidity for a single position.
    #[serde(default = "default_edge_max_position_liquidity_pct")]
    pub max_position_liquidity_pct: f64,
    /// Target USD per position; when > 0, dynamically computes max_positions.
    #[serde(default)]
    pub target_position_usd: Decimal,
    /// Minimum number of concurrent positions (floor for dynamic sizing).
    #[serde(default = "default_edge_min_positions")]
    pub min_positions: usize,
    /// Maximum number of concurrent positions (cap for dynamic sizing).
    #[serde(default = "default_edge_max_positions_cap")]
    pub max_positions_cap: usize,
    /// Minimum exit order size in USD (Jupiter Trigger API minimum).
    #[serde(default = "default_edge_min_exit_order_usd")]
    pub min_exit_order_usd: Decimal,

    // ── Signal quality ──
    /// Minimum multi-factor signal score (0.0 - 1.0) to consider a candidate.
    #[serde(default = "default_edge_min_signal_score")]
    pub min_signal_score: f64,
    /// Minimum signal score for scanner/noise sources (JupiterRecent, JupiterTopTraded,
    /// DexScreenerNewListing, DexScreenerBoosted). Higher bar than min_signal_score
    /// since these are lagging indicators that frequently surface low-quality tokens.
    #[serde(default = "default_scanner_min_signal_score")]
    pub scanner_min_signal_score: f64,
    /// Minimum liquidity in USD.
    #[serde(default = "default_edge_min_liquidity")]
    pub min_liquidity_usd: Decimal,
    /// Minimum 24h volume in USD.
    #[serde(default = "default_edge_min_volume")]
    pub min_volume_24h: Decimal,
    /// Minimum 1h price change (%).
    #[serde(default = "default_edge_min_price_change")]
    pub min_price_change_1h: f64,
    /// Maximum Tokensafe risk score (0-100).
    #[serde(default = "default_edge_max_risk_score")]
    pub max_risk_score: u32,

    // ── Exit strategy (on-chain Trigger orders) ──
    /// Trailing stop-loss percentage from peak.
    #[serde(default = "default_edge_trailing_stop")]
    pub trailing_stop_pct: Decimal,
    /// Wider trailing stop for PumpFunGraduated positions (post-graduation dump tolerance).
    #[serde(default = "default_edge_pumpfun_trailing_stop")]
    pub pumpfun_trailing_stop_pct: Decimal,
    /// Take-profit tier 1: sell 33% at this % gain.
    #[serde(default = "default_edge_tp1")]
    pub take_profit_tier1_pct: Decimal,
    /// Take-profit tier 2: sell 50% of remainder at this % gain.
    #[serde(default = "default_edge_tp2")]
    pub take_profit_tier2_pct: Decimal,
    /// Take-profit tier 3: sell all remaining at this % gain.
    #[serde(default = "default_edge_tp3")]
    pub take_profit_tier3_pct: Decimal,
    /// Pump.fun token TP tier 1 — faster profit-locking for volatile pump graduates.
    #[serde(default = "default_pump_tp1")]
    pub pump_take_profit_tier1_pct: Decimal,
    /// Pump.fun token TP tier 2.
    #[serde(default = "default_pump_tp2")]
    pub pump_take_profit_tier2_pct: Decimal,
    /// Pump.fun token TP tier 3.
    #[serde(default = "default_pump_tp3")]
    pub pump_take_profit_tier3_pct: Decimal,
    /// Fee buffer percentage added to TP thresholds to ensure net profit after fees.
    #[serde(default = "default_tp_fee_buffer_pct")]
    pub tp_fee_buffer_pct: Decimal,
    /// Maximum hours to hold a position before force-closing.
    #[serde(default = "default_edge_max_age")]
    pub max_position_age_hours: u64,
    /// Hard stop-loss: force-sell if price drops this % below entry. 0 = disabled.
    #[serde(default = "default_edge_hard_stop_loss")]
    pub hard_stop_loss_pct: Decimal,
    /// Hour (0-23 UTC) to send daily P&L summary. Set to 255 to disable.
    #[serde(default = "default_edge_daily_summary_hour")]
    pub daily_summary_hour_utc: u8,

    // ── Risk ──
    /// Circuit breaker: halt new entries at this % portfolio drawdown.
    #[serde(default = "default_edge_circuit_breaker")]
    pub circuit_breaker_pct: Decimal,
    /// Slippage for normal entries and take-profit exits (bps).
    #[serde(default = "default_edge_slippage_entry")]
    pub slippage_entry_bps: u16,
    /// Slippage for trailing stop and normal exits (bps).
    #[serde(default = "default_edge_slippage_exit")]
    pub slippage_exit_bps: u16,
    /// Slippage for emergency exits: hard stop, age expired, force-sell, gas topup (bps).
    #[serde(default = "default_edge_slippage_emergency")]
    pub slippage_emergency_bps: u16,
    /// Slippage for on-chain trigger orders (Jupiter Trigger API) in bps.
    #[serde(default = "default_edge_trigger_slippage")]
    pub trigger_slippage_bps: u16,
    /// Hours until trigger orders auto-expire. 0 = never expire.
    #[serde(default = "default_edge_trigger_expiry")]
    pub trigger_order_expiry_hours: u64,
    /// Minimum Shield severity that blocks entry: "warn", "error", or "danger".
    #[serde(default = "default_edge_shield_block_severity")]
    pub shield_block_severity: String,

    // ── Copy trading ──
    /// Enable copy trading from smart-money wallets.
    #[serde(default)]
    pub copy_trade_enabled: bool,
    /// Smart-money wallet addresses to copy.
    #[serde(default)]
    pub copy_wallets: Vec<String>,
    /// Fixed USD amount per copy-trade signal.
    #[serde(default = "default_edge_copy_amount")]
    pub copy_fixed_amount_usd: Decimal,
    /// Enable dynamic wallet discovery from kolscan.io leaderboard.
    #[serde(default)]
    pub wallet_discovery_enabled: bool,
    /// Number of top KOL wallets to follow from the leaderboard.
    #[serde(default = "default_wallet_discovery_top_n")]
    pub wallet_discovery_top_n: usize,
    /// How often (hours) to refresh the wallet list from kolscan.io.
    #[serde(default = "default_wallet_discovery_refresh_hours")]
    pub wallet_discovery_refresh_hours: u64,

    // ── Safety ──
    /// Minimum token age in hours (reject tokens younger than this).
    #[serde(default = "default_edge_min_token_age_hours")]
    pub min_token_age_hours: f64,
    /// Absolute floor SOL balance — halt everything if below this.
    #[serde(default = "default_edge_min_sol_reserve")]
    pub min_sol_reserve: Decimal,
    /// Enable automatic USDC → SOL gas top-up when balance drops below dynamic threshold.
    #[serde(default)]
    pub gas_topup_enabled: bool,
    /// Estimated SOL cost per swap transaction (base + priority fees).
    #[serde(default = "default_edge_est_sol_per_trade")]
    pub est_sol_per_trade: Decimal,
    /// Number of trades' worth of SOL to trigger gas topup.
    /// Topup fires when balance < est_sol_per_trade * this value.
    #[serde(default = "default_edge_gas_topup_runway")]
    pub gas_topup_runway_trades: u32,

    // ── Mode ──
    /// Paper trading mode — derived from top-level `mode` field.
    ///
    /// Do NOT set this in `[edge]` TOML — it is overwritten by
    /// `AppConfig::sync_paper_mode()` during config load. The top-level
    /// `mode = "paper"` or `mode = "live"` is the single source of truth.
    /// Default: true (safe fallback if sync is somehow skipped).
    #[serde(default = "default_true")]
    pub paper_mode: bool,

    // ── APIs ──
    /// Jupiter API key (optional; uses lite-api without).
    pub jupiter_api_key: Option<String>,
    /// Helius API key (for copy trading / enhanced transactions).
    pub helius_api_key: Option<String>,
    /// Position data directory.
    #[serde(default = "default_edge_data_dir")]
    pub data_dir: String,

    // ── Jito + Speed Layer ──
    /// Whether Jito bundle execution is enabled for pump.fun entries.
    #[serde(default)]
    pub jito_enabled: bool,
    /// Base Jito tip in lamports (0.0001 SOL = 100_000 lamports).
    #[serde(default = "default_jito_tip_lamports")]
    pub jito_tip_lamports: u64,
    /// Maximum Jito retries before falling back to Jupiter Ultra.
    #[serde(default = "default_jito_max_retries")]
    pub jito_max_retries: u32,
    /// Scout buy amount in USD for pump.fun candidates.
    #[serde(default = "default_scout_buy_usd")]
    pub scout_buy_usd: Decimal,

    // ── On-Chain Intelligence ──
    /// Whether dev wallet intelligence is enabled.
    #[serde(default = "default_true")]
    pub dev_intel_enabled: bool,
    /// Whether holder concentration analysis is enabled.
    #[serde(default = "default_true")]
    pub holder_intel_enabled: bool,
    /// Maximum creator deployments in 24h before rejecting.
    #[serde(default = "default_max_creator_deploys")]
    pub max_creator_deploys_24h: u32,
    /// Maximum top-1 holder percentage before rejecting.
    #[serde(default = "default_max_top1_holder_pct")]
    pub max_top1_holder_pct: f64,

    // ── Smart exits ──
    /// Minutes without reaching stagnation_exit_threshold_pct before force-exit. 0 = disabled.
    #[serde(default = "default_edge_stagnation_after_mins")]
    pub stagnation_exit_after_mins: u64,
    /// Minimum P&L% required to avoid stagnation exit.
    #[serde(default = "default_edge_stagnation_threshold")]
    pub stagnation_exit_threshold_pct: Decimal,
    /// Fast stagnation for PumpFunGraduated positions (seconds). 0 = use normal timer.
    /// Pump tokens that haven't gained `stagnation_exit_threshold_pct` within this window
    /// are statistically dead. Default: 180 (3 minutes).
    #[serde(default = "default_scout_stagnation_secs")]
    pub scout_stagnation_secs: u64,

    // ── Quick profit exit ──
    /// Minimum % gain to trigger immediate exit. 0 = disabled (default: 15.0).
    #[serde(default = "default_quick_profit_pct")]
    pub quick_profit_pct: Decimal,
    /// Minimum position age (seconds) before quick profit activates (default: 120).
    #[serde(default = "default_quick_profit_min_age_secs")]
    pub quick_profit_min_age_secs: u64,

    // ── Helius Enhanced WebSocket ──
    /// Enable Helius Enhanced WS for real-time copy wallet monitoring (default: false).
    #[serde(default)]
    pub helius_ws_enabled: bool,

    // ── Capital deployment ──
    /// Percentage of effective budget to keep liquid (not deployed). 0 = fully deploy.
    #[serde(default = "default_edge_deploy_reserve")]
    pub deploy_reserve_pct: Decimal,
    /// Maximum new entries per scan cycle.
    #[serde(default = "default_edge_max_entries")]
    pub max_entries_per_scan: usize,
    /// Cooldown (seconds) after a loss exit before dropping signal bar back to normal.
    #[serde(default = "default_edge_loss_cooldown")]
    pub loss_cooldown_secs: u64,

    // ── Fee economics ──
    /// Estimated round-trip fee in USD (entry + exit swaps). Entries where
    /// fees exceed 40% of position size are skipped. Default: $1.50.
    #[serde(default = "default_edge_est_round_trip_fee")]
    pub est_round_trip_fee_usd: Decimal,

    // ── Smart money confirmation ──
    /// Score multiplier when scanner + smart money agree. Default: 1.5.
    #[serde(default = "default_smart_money_multiplier")]
    pub smart_money_confirmation_multiplier: f64,
    /// TTL seconds for smart money cache. Default: 600 (10 min).
    #[serde(default = "default_smart_money_cache_ttl")]
    pub smart_money_cache_ttl_secs: u64,

    // ── Wallet discovery quality ──
    /// Kolscan timeframe in days (1 or 7). Default: 7 (weekly performers).
    #[serde(default = "default_wallet_discovery_timeframe")]
    pub wallet_discovery_timeframe: u32,
    /// Minimum win rate (0.0-1.0) for discovered wallets. Default: 0.50.
    #[serde(default = "default_wallet_min_win_rate")]
    pub wallet_min_win_rate: f64,

    // ── APIs (external data) ──
    /// Solana Tracker API key for structured wallet discovery.
    pub solana_tracker_api_key: Option<String>,
    /// Moralis API key for bonding curve status checks.
    pub moralis_api_key: Option<String>,

    // ── Bonding curve trading ──
    /// Enable pre-graduation bonding curve trading via PumpPortal.
    #[serde(default)]
    pub curve_trading_enabled: bool,
    /// Scout buy amount in SOL for bonding curve entries.
    #[serde(default = "default_curve_scout_buy_sol")]
    pub curve_scout_buy_sol: Decimal,
    /// Scale-in amount in SOL for confirmed bonding curve winners.
    #[serde(default = "default_curve_scale_in_sol")]
    pub curve_scale_in_sol: Decimal,
    /// Minimum buy volume (SOL) in 5-minute window to trigger entry.
    #[serde(default = "default_curve_min_velocity")]
    pub curve_min_velocity_sol_5m: f64,
    /// Minimum unique buyers in tracking window.
    #[serde(default = "default_curve_min_buyers")]
    pub curve_min_unique_buyers: u32,
    /// Maximum tokens to track simultaneously on the bonding curve.
    #[serde(default = "default_curve_max_tracked")]
    pub curve_max_tracked_tokens: usize,
    /// Tracking window in seconds for velocity computation.
    #[serde(default = "default_curve_tracking_window")]
    pub curve_tracking_window_secs: u64,
    /// Minimum bonding progress (%) to enter. Below = too early.
    #[serde(default = "default_curve_min_bonding_pct")]
    pub curve_min_bonding_pct: f64,
    /// Maximum bonding progress (%) to enter. Above = wait for Jupiter.
    #[serde(default = "default_curve_max_bonding_pct")]
    pub curve_max_bonding_pct: f64,

    // ── Bundler detection ──
    /// Maximum bundler holding percentage before rejecting a token.
    #[serde(default = "default_max_bundler_pct")]
    pub max_bundler_pct: f64,

    // ── Copy trade tuning ──
    /// Seconds between copy trade wallet polls (separate from scan interval).
    #[serde(default = "default_copy_trade_poll_interval")]
    pub copy_trade_poll_interval_secs: u64,
    /// Maximum wallets to poll per copy trade cycle (rate limit protection).
    #[serde(default = "default_copy_trade_max_wallets")]
    pub copy_trade_max_wallets_per_cycle: usize,

    // ── Dump detection ──
    /// Enable real-time dump detection on held positions.
    #[serde(default = "default_true")]
    pub dump_detect_enabled: bool,
    /// Single sell > this % of pool liquidity triggers emergency exit.
    #[serde(default = "default_dump_sell_threshold")]
    pub dump_sell_threshold_pct: f64,
    /// Window (seconds) for dump pattern detection (3+ sells from same wallet).
    #[serde(default = "default_dump_pattern_window")]
    pub dump_pattern_window_secs: u64,

    // ── Scout hardening ──
    /// Pre-screen scout entries with intel before buying (default: true).
    /// Set false at Tier 2+ budgets where speed > accuracy.
    #[serde(default = "default_true")]
    pub scout_pre_screen: bool,

    // ── Adaptive feedback ──
    /// Progressive position reduction during session drawdowns (default: true).
    #[serde(default = "default_true")]
    pub adaptive_drawdown_scaling: bool,
    /// Kelly criterion position sizing from rolling trade history (default: true).
    /// Safety guard: only activates after `kelly_min_trades` closed trades.
    #[serde(default = "default_true")]
    pub kelly_enabled: bool,
    /// Minimum closed trades before Kelly activates (default: 10).
    #[serde(default = "default_kelly_min_trades")]
    pub kelly_min_trades: u32,
    /// Adaptive wallet ranking by cumulative P&L (default: true).
    /// Safety guard: only activates after `adaptive_wallet_min_entries` entries per wallet.
    #[serde(default = "default_true")]
    pub adaptive_wallets: bool,
    /// Minimum wallet entries before ranking applies (default: 3).
    #[serde(default = "default_adaptive_wallet_min_entries")]
    pub adaptive_wallet_min_entries: u32,
    /// Adaptive source quality weighting (default: true).
    /// Safety guard: only activates after `adaptive_source_min_trades` trades per source.
    #[serde(default = "default_true")]
    pub adaptive_source_weights: bool,
    /// Minimum trades per source before weight adjusts (default: 20).
    #[serde(default = "default_adaptive_source_min_trades")]
    pub adaptive_source_min_trades: u32,

    // ── Wave analysis ──
    /// Enable trade-stream wave analysis for entry timing and exit tightening (default: true).
    ///
    /// When enabled, the strategy subscribes to PumpPortal token trade streams per
    /// mint, observes buyer cohort composition and volume acceleration, and uses
    /// that signal to gate entries and tighten trailing stops. Graceful degradation:
    /// if PumpPortal disconnects, trailing stop continues at time-decay tiers.
    #[serde(default)]
    pub wave_analysis_enabled: bool,
    /// Seconds to observe the trade stream before making an entry decision (default: 5).
    ///
    /// Two 2.5-second samples measure volume acceleration. Short enough to not
    /// miss the pump; long enough to see initial sniper vs organic cohort split.
    #[serde(default = "default_wave_observation_secs")]
    pub wave_observation_secs: u64,
    /// Minimum KOL percentage to allow entry (default: 15.0).
    ///
    /// If fewer than this percentage of observed buyers are classified as smart money
    /// (known copy-wallets or proven winners), the entry is skipped.
    #[serde(default = "default_wave_min_kol_pct")]
    pub wave_min_kol_pct: f64,
    /// Maximum sniper percentage before skipping entry (default: 60.0).
    ///
    /// If more than this percentage of observed buyers are classified as snipers
    /// (first 10 buyers in the buy sequence), the entry is skipped.
    #[serde(default = "default_wave_max_sniper_pct")]
    pub wave_max_sniper_pct: f64,

    // ── Micro-budget scanner mode ──
    /// Skip established-token endpoints (Jupiter organic/top/recent), focus on
    /// fresh micro-cap tokens with high upside potential (default: false).
    #[serde(default)]
    pub scanner_micro_mode: bool,
    /// Maximum market cap (USD) for scanner candidates in micro mode (default: 500K).
    #[serde(default = "default_scanner_max_mcap")]
    pub scanner_max_mcap_usd: f64,
    /// Maximum token age (hours) for scanner candidates in micro mode (default: 2.0).
    #[serde(default = "default_scanner_max_age_hours")]
    pub scanner_max_age_hours: f64,
    /// Slots exclusively reserved for Tier 1 signals (graduates + copy trades).
    /// Scanner candidates can only fill slots beyond this reservation (default: 3).
    #[serde(default = "default_tier1_reserved_slots")]
    pub tier1_reserved_slots: usize,

    // ── Seconds-granularity stagnation (research: tokens show hand in <5 min) ──
    /// Stagnation exit window in seconds. When set, overrides `stagnation_exit_after_mins`.
    /// Research: pump tokens die or run within 5 minutes. Default: None (use mins field).
    #[serde(default)]
    pub stagnation_exit_secs: Option<u64>,

    // ── Software take-profit sell percentages ──
    /// Percentage of remaining tokens to sell at TP tier 1 (default: 40).
    /// Must be large enough that sell_amount * tp1_price >= min_exit_order_usd.
    #[serde(default = "default_tp_sell_pct_tier1")]
    pub tp_sell_pct_tier1: u32,
    /// Percentage of remaining tokens to sell at TP tier 2 (default: 30).
    #[serde(default = "default_tp_sell_pct_tier2")]
    pub tp_sell_pct_tier2: u32,
    /// Percentage of remaining tokens to sell at TP tier 3 (default: 30).
    #[serde(default = "default_tp_sell_pct_tier3")]
    pub tp_sell_pct_tier3: u32,

    // ── Volume-decay stagnation ──
    /// Exit if 5-minute volume drops this % below volume at entry. 0 = disabled.
    /// Research: "Volume decay is a better stagnation signal than price alone."
    #[serde(default = "default_stagnation_volume_decay_pct")]
    pub stagnation_volume_decay_pct: f64,

    // ── Percentage-based scaling (auto-scales with bankroll) ──
    /// Daily loss limit as percentage of effective budget. Overrides RiskConfig's
    /// fixed `daily_loss_limit_usd` when set. At $50 budget with 20% = $10 limit.
    #[serde(default)]
    pub daily_loss_limit_pct: Option<Decimal>,
    /// Scout buy amount as percentage of effective budget. Floor: $5 (Jupiter minimum).
    /// When set, overrides fixed `scout_buy_usd`. At $50 budget with 10% = $5.
    #[serde(default)]
    pub scout_buy_pct: Option<f64>,

    // ── Sniper detection ──
    /// Maximum 5-minute price increase (%) for PumpFunGraduated tokens before
    /// rejecting as sniper-inflated. Research: snipers drive 30-40% in first minutes.
    #[serde(default = "default_max_sniper_markup_pct")]
    pub max_sniper_markup_pct: f64,
}

impl EdgeConfig {
    /// Compute optimal position sizing based on available budget.
    /// Returns (target_position_usd, max_positions).
    ///
    /// When `target_position_usd > 0`, uses that directly (explicit override).
    /// Otherwise falls back to budget-based tiers:
    /// - <$100: target = min_position_usd ($5), slots = budget / target
    /// - $100-$500: target = $10, slots = budget / target
    /// - $500-$2000: target = $20, slots = budget / target
    /// - $2000+: target = $50, slots = budget / target
    ///
    /// Slots are clamped to \[min_positions, max_positions_cap\].
    /// Deploy reserve is subtracted before calculating slots.
    pub fn auto_scale_positions(&self, budget_usd: Decimal) -> (Decimal, usize) {
        use rust_decimal::prelude::ToPrimitive;

        let target = if self.target_position_usd > Decimal::ZERO {
            self.target_position_usd
        } else if budget_usd < dec!(100) {
            // D4 fix: ensure fee-viable positions. At $50: $45/$10 = 4 positions
            // at $11.25 (fee drag 13%) vs 7 × $6.43 (fee drag 23%) with min_position_usd.
            self.min_position_usd.max(dec!(10))
        } else if budget_usd < dec!(500) {
            dec!(10)
        } else if budget_usd < dec!(2000) {
            dec!(20)
        } else {
            dec!(50)
        };

        // Ensure worst-case exit (hard stop) still clears min_exit_order_usd.
        // E.g. hard_stop=15%, min_exit=$5 → min entry = $5 / 0.85 = $5.88
        let worst_case_pct = dec!(1) - self.hard_stop_loss_pct / dec!(100);
        let min_viable_entry = if worst_case_pct > Decimal::ZERO {
            (self.min_exit_order_usd / worst_case_pct).ceil()
        } else {
            self.min_exit_order_usd
        };
        let target = target.max(min_viable_entry);

        let reserve = budget_usd * self.deploy_reserve_pct / dec!(100);
        let deployable = (budget_usd - reserve).max(Decimal::ZERO);
        let raw_slots = if target > Decimal::ZERO {
            (deployable / target).to_u64().unwrap_or(1) as usize
        } else {
            1
        };
        let slots = raw_slots.clamp(self.min_positions, self.max_positions_cap);

        (target, slots)
    }

    /// Stagnation exit window in seconds.
    ///
    /// Returns `stagnation_exit_secs` if set, otherwise converts
    /// `stagnation_exit_after_mins` to seconds for backward compatibility.
    pub fn effective_stagnation_secs(&self) -> u64 {
        self.stagnation_exit_secs
            .unwrap_or(self.stagnation_exit_after_mins * 60)
    }

    /// Budget-proportional daily loss limit.
    ///
    /// Returns `Some(budget * pct / 100)` when `daily_loss_limit_pct` is set,
    /// `None` otherwise (caller should use RiskConfig's fixed value).
    pub fn effective_daily_loss_limit(&self, budget: Decimal) -> Option<Decimal> {
        self.daily_loss_limit_pct
            .map(|pct| budget * pct / dec!(100))
    }

    /// Budget-proportional scout buy amount.
    ///
    /// When `scout_buy_pct` is set: `max($5, budget * pct / 100)`.
    /// Otherwise: `scout_buy_usd` (fixed value from config).
    /// Floor is $5 — Jupiter Ultra minimum swap size.
    pub fn effective_scout_buy_usd(&self, budget: Decimal) -> Decimal {
        if let Some(pct) = self.scout_buy_pct {
            let proportional = budget * Decimal::try_from(pct).unwrap_or(dec!(10)) / dec!(100);
            proportional.max(dec!(5))
        } else {
            self.scout_buy_usd
        }
    }
}

// ── Default functions ──

fn default_true() -> bool {
    true
}

fn default_edge_scan_interval() -> u64 {
    60
}
fn default_edge_max_positions() -> usize {
    4
}
fn default_edge_seed_budget() -> Decimal {
    dec!(50.00)
}
fn default_edge_min_signal_score() -> f64 {
    0.3
}
fn default_scanner_min_signal_score() -> f64 {
    0.70
}
fn default_edge_min_liquidity() -> Decimal {
    dec!(10_000)
}
fn default_edge_min_volume() -> Decimal {
    dec!(5_000)
}
fn default_edge_min_price_change() -> f64 {
    2.0
}
fn default_edge_max_risk_score() -> u32 {
    30
}
fn default_edge_trailing_stop() -> Decimal {
    dec!(10.0)
}
fn default_edge_pumpfun_trailing_stop() -> Decimal {
    dec!(15.0)
}
fn default_edge_tp1() -> Decimal {
    dec!(20.0)
}
fn default_edge_tp2() -> Decimal {
    dec!(50.0)
}
fn default_edge_tp3() -> Decimal {
    dec!(200.0)
}
fn default_pump_tp1() -> Decimal {
    dec!(50)
}
fn default_pump_tp2() -> Decimal {
    dec!(250)
}
fn default_pump_tp3() -> Decimal {
    dec!(700)
}
fn default_tp_fee_buffer_pct() -> Decimal {
    dec!(3)
}
fn default_edge_max_age() -> u64 {
    48
}
fn default_edge_hard_stop_loss() -> Decimal {
    dec!(15.0)
}
fn default_edge_daily_summary_hour() -> u8 {
    0
}
fn default_edge_circuit_breaker() -> Decimal {
    dec!(20.0) // aligns with drawdown_scale_factor 0.0x tier
}
fn default_edge_slippage_entry() -> u16 {
    300 // 3% — conservative for thin memecoin books
}
fn default_edge_slippage_exit() -> u16 {
    500 // 5% — exits must fill
}
fn default_edge_slippage_emergency() -> u16 {
    800 // 8% — hard stop / dump protection
}
fn default_edge_trigger_slippage() -> u16 {
    200
}
fn default_edge_trigger_expiry() -> u64 {
    24
}
fn default_edge_shield_block_severity() -> String {
    "warn".to_string()
}
fn default_edge_copy_amount() -> Decimal {
    dec!(5.00)
}
fn default_wallet_discovery_top_n() -> usize {
    10
}
fn default_wallet_discovery_refresh_hours() -> u64 {
    4
}
fn default_edge_data_dir() -> String {
    "data/edge".into()
}
fn default_edge_fast_tick_secs() -> u64 {
    2
}
fn default_edge_telegram_summary_ticks() -> u64 {
    150 // 150 × 2s = 5 min
}
fn default_edge_min_position_usd() -> Decimal {
    dec!(6.00) // $5 Jupiter min / 0.85 hard stop clearance
}
fn default_edge_max_position_usd() -> Decimal {
    dec!(500.00)
}
fn default_edge_max_position_liquidity_pct() -> f64 {
    2.0
}
fn default_edge_min_positions() -> usize {
    2
}
fn default_edge_max_positions_cap() -> usize {
    8
}
fn default_edge_min_exit_order_usd() -> Decimal {
    dec!(5.00) // matches Jupiter Ultra minimum
}
fn default_edge_min_token_age_hours() -> f64 {
    0.25
}
fn default_edge_min_sol_reserve() -> Decimal {
    dec!(0.01)
}
fn default_edge_est_sol_per_trade() -> Decimal {
    dec!(0.005)
}
fn default_edge_gas_topup_runway() -> u32 {
    5
}
fn default_edge_stagnation_after_mins() -> u64 {
    5
}
fn default_edge_stagnation_threshold() -> Decimal {
    dec!(10.0)
}
fn default_scout_stagnation_secs() -> u64 {
    60
}
fn default_quick_profit_pct() -> Decimal {
    dec!(15.0)
}
fn default_quick_profit_min_age_secs() -> u64 {
    120
}
fn default_edge_deploy_reserve() -> Decimal {
    dec!(10.0)
}
fn default_edge_max_entries() -> usize {
    2
}
fn default_edge_loss_cooldown() -> u64 {
    120
}
fn default_jito_tip_lamports() -> u64 {
    100_000 // 0.0001 SOL
}
fn default_jito_max_retries() -> u32 {
    3
}
fn default_scout_buy_usd() -> Decimal {
    dec!(5.00)
}
fn default_max_creator_deploys() -> u32 {
    25
}
fn default_max_top1_holder_pct() -> f64 {
    40.0
}
fn default_edge_est_round_trip_fee() -> Decimal {
    dec!(1.50)
}
fn default_smart_money_multiplier() -> f64 {
    1.5
}
fn default_smart_money_cache_ttl() -> u64 {
    600
}
fn default_wallet_discovery_timeframe() -> u32 {
    7
}
fn default_wallet_min_win_rate() -> f64 {
    0.50
}
fn default_curve_scout_buy_sol() -> Decimal {
    dec!(0.005)
}
fn default_curve_scale_in_sol() -> Decimal {
    dec!(0.03)
}
fn default_curve_min_velocity() -> f64 {
    0.5
}
fn default_curve_min_buyers() -> u32 {
    3
}
fn default_curve_max_tracked() -> usize {
    50
}
fn default_curve_tracking_window() -> u64 {
    300
}
fn default_curve_min_bonding_pct() -> f64 {
    15.0
}
fn default_curve_max_bonding_pct() -> f64 {
    50.0
}
fn default_dump_sell_threshold() -> f64 {
    5.0
}
fn default_dump_pattern_window() -> u64 {
    60
}
fn default_max_bundler_pct() -> f64 {
    15.0
}
fn default_copy_trade_poll_interval() -> u64 {
    60
}
fn default_copy_trade_max_wallets() -> usize {
    5
}
fn default_kelly_min_trades() -> u32 {
    10
}
fn default_adaptive_wallet_min_entries() -> u32 {
    4
}
fn default_adaptive_source_min_trades() -> u32 {
    20
}
/// 5s observation: two 2.5s samples for acceleration. Short enough to not
/// miss the pump, long enough to see initial cohort composition.
fn default_wave_observation_secs() -> u64 {
    5
}
fn default_wave_min_kol_pct() -> f64 {
    15.0
}
fn default_wave_max_sniper_pct() -> f64 {
    60.0
}
fn default_scanner_max_mcap() -> f64 {
    500_000.0
}
fn default_scanner_max_age_hours() -> f64 {
    2.0
}
fn default_tier1_reserved_slots() -> usize {
    3
}
fn default_tp_sell_pct_tier1() -> u32 {
    40
}
fn default_tp_sell_pct_tier2() -> u32 {
    30
}
fn default_tp_sell_pct_tier3() -> u32 {
    30
}
fn default_stagnation_volume_decay_pct() -> f64 {
    50.0
}
fn default_max_sniper_markup_pct() -> f64 {
    40.0
}
