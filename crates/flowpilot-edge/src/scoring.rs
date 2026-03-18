//! Multi-factor signal scoring for edge candidates.
//!
//! Computes a composite score (0.0 - 1.0) based on eight weighted factors:
//! source quality, momentum, organic score, buy pressure, volume/liquidity ratio,
//! liquidity depth, holder count, and audit cleanliness.
//!
//! Scoring curves are peaked (not flat plateaus) to create meaningful spread
//! between candidates: a "perfect" candidate scores ~0.75–0.80, a mediocre one ~0.45–0.55.
//!
//! Anti-chase multipliers penalize parabolic movers to avoid buying tops.

use std::collections::HashMap;
use tracing::debug;

use crate::types::{EdgeCandidate, SignalSource};

/// Compute multi-factor signal score for a candidate (0.0 - 1.0).
pub fn score_candidate(candidate: &EdgeCandidate) -> f64 {
    let source = source_quality_score(&candidate.source);
    let momentum = momentum_score(candidate);
    let organic = organic_score_factor(candidate.organic_score);
    let buy_pressure = buy_pressure_score(candidate.buy_pressure_1h);
    let vol_liq = vol_liq_ratio_score(candidate.volume_24h, candidate.liquidity_usd);
    let depth = liquidity_depth_score(candidate.liquidity_usd);
    let holders = holder_count_score(candidate.holder_count);
    let audit = audit_score(
        candidate.audit_mint_disabled,
        candidate.audit_freeze_disabled,
    );

    let mut score = source * 0.15
        + momentum * 0.20
        + organic * 0.20
        + buy_pressure * 0.10
        + vol_liq * 0.10
        + depth * 0.10
        + holders * 0.05
        + audit * 0.10;

    // Anti-chase multipliers — age-aware to avoid penalizing fresh post-graduation momentum
    // Prefer creation_timestamp (absolute on-chain age) over discovered_at (relative)
    let now_ts = chrono::Utc::now().timestamp();
    let token_age_secs = if let Some(ct) = candidate.creation_timestamp {
        (now_ts - ct).max(0)
    } else {
        (now_ts - candidate.discovered_at).max(0)
    };
    let is_fresh_source = matches!(
        candidate.source,
        SignalSource::PumpFunGraduated | SignalSource::BondingCurveEntry | SignalSource::Graduating
    );
    let effective_age_mins = if is_fresh_source {
        // Fresh sources: use discovered_at directly
        token_age_secs as f64 / 60.0
    } else {
        // Scanner sources: treat as mature (30+ min)
        30.0_f64.max(token_age_secs as f64 / 60.0)
    };

    // 1h price change penalty: age-aware
    if candidate.price_change_1h > 200.0 {
        if effective_age_mins < 30.0 {
            // Tokens < 30min: no penalty — post-graduation momentum is expected
        } else if effective_age_mins < 120.0 {
            // Tokens 30min–2h: mild penalty above 300%
            if candidate.price_change_1h > 300.0 {
                score *= 0.7;
            }
        } else {
            // Tokens > 2h: harsh penalty — chasing IS dangerous for older tokens
            score *= 0.2;
        }
    }
    // 24h anti-chase: age-aware like 1h penalty. Fresh graduates can legitimately show
    // >500% 24h change because the "24h" window IS the token's entire lifetime.
    if candidate.price_change_24h > 500.0 && effective_age_mins >= 30.0 {
        score *= 0.1;
    }
    if candidate.organic_score.is_none() && candidate.source == SignalSource::JupiterRecent {
        score *= 0.7;
    }

    let final_score = score.clamp(0.0, 1.0);

    debug!(
        mint = %candidate.mint,
        symbol = %candidate.symbol,
        source_q = format_args!("{source:.2}"),
        momentum = format_args!("{momentum:.2}"),
        organic = format_args!("{organic:.2}"),
        buy_pressure = format_args!("{buy_pressure:.2}"),
        vol_liq = format_args!("{vol_liq:.2}"),
        depth = format_args!("{depth:.2}"),
        holders = format_args!("{holders:.2}"),
        audit = format_args!("{audit:.2}"),
        composite = format_args!("{final_score:.3}"),
        "score breakdown"
    );

    final_score
}

/// Score a candidate with adaptive source weight overrides applied.
/// Calls the base `score_candidate()` then multiplies by the source override.
pub fn score_candidate_with_overrides(
    candidate: &EdgeCandidate,
    source_overrides: &HashMap<String, f64>,
) -> f64 {
    let base = score_candidate(candidate);
    let source_key = candidate.source.source_key();
    let multiplier = source_overrides.get(source_key).copied().unwrap_or(1.0);
    (base * multiplier).clamp(0.0, 1.0)
}

/// Source quality: higher-conviction sources score higher.
fn source_quality_score(source: &SignalSource) -> f64 {
    match source {
        SignalSource::CopyTrade { .. } => 1.0,
        SignalSource::PumpFunGraduated => 0.95,
        SignalSource::JupiterOrganicScore => 0.9,
        SignalSource::DexScreenerNewListing => 0.65,
        SignalSource::JupiterTrending => 0.0, // Deprecated: no longer fetched by scanner
        SignalSource::DexScreenerBoosted => 0.7,
        SignalSource::JupiterTopTraded => 0.6,
        SignalSource::JupiterRecent => 0.5,
        SignalSource::BondingCurveEntry => 0.95,
        SignalSource::Graduating => 0.9,
    }
}

/// Momentum: peaked curve peaking at 5–15% 1h change.
/// <2%: too slow. 5–15%: ideal entry. 15–30%: late to move. >30%: chasing.
/// Multi-timeframe bonus: +0.1 when both 5m and 1h positive.
fn momentum_score(candidate: &EdgeCandidate) -> f64 {
    let change_1h = candidate.price_change_1h;
    if !change_1h.is_finite() {
        return 0.3; // NaN/Inf → unknown momentum, neutral
    }

    let base = if change_1h < -10.0 {
        0.05 // actively crashing
    } else if change_1h < 0.0 {
        0.15 // declining
    } else if change_1h < 2.0 {
        0.3 // flat/barely moving
    } else if change_1h < 5.0 {
        // Linear: 0.4 at 2% to 0.7 at 5% — early mover bonus
        0.4 + (change_1h - 2.0) / 3.0 * 0.3
    } else if change_1h <= 15.0 {
        // Linear: 0.7 at 5% to 1.0 at 15%
        0.7 + (change_1h - 5.0) / 10.0 * 0.3
    } else if change_1h <= 40.0 {
        // Sustained peak: 1.0 at 15% to 0.85 at 40% — pump.fun momentum stays high
        1.0 - (change_1h - 15.0) / 25.0 * 0.15
    } else if change_1h <= 80.0 {
        // Linear decay: 0.85 at 40% to 0.5 at 80%
        0.85 - (change_1h - 40.0) / 40.0 * 0.35
    } else {
        // >80%: 0.5 to 0.2 — chasing territory
        (0.5 - (change_1h - 80.0) / 120.0 * 0.3).max(0.2)
    };

    // Multi-timeframe alignment bonus: 5m AND 1h both positive
    let bonus = if candidate.price_change_5m > 0.0 && candidate.price_change_1h > 0.0 {
        0.1
    } else {
        0.0
    };

    (base + bonus).min(1.0)
}

/// Organic score factor: organic_score / 100, fallback 0.3 if None (unknown = suspicious).
/// DexScreener-sourced tokens always have None — safety gate handles scam detection.
fn organic_score_factor(organic_score: Option<f64>) -> f64 {
    match organic_score {
        Some(s) if s.is_finite() => (s / 100.0).clamp(0.0, 1.0),
        Some(_) => 0.3, // NaN/Inf → treat as unknown
        None => 0.3,
    }
}

/// Buy pressure: buy_volume / (buy_volume + sell_volume) for 1h.
/// >0.65 = strong accumulation, <0.35 = distribution (bearish). None = suspicious.
fn buy_pressure_score(buy_pressure: Option<f64>) -> f64 {
    match buy_pressure {
        None => 0.3, // unknown = suspicious
        Some(p) if p >= 0.7 => 1.0,
        Some(p) if p >= 0.55 => 0.6 + (p - 0.55) / 0.15 * 0.4,
        Some(p) if p >= 0.45 => 0.5,
        Some(p) if p >= 0.3 => 0.5 - (0.45 - p) / 0.15 * 0.3,
        Some(_) => 0.1, // heavy selling — avoid
    }
}

/// Volume/Liquidity ratio: peaked at ~3–3.5x. <0.5x = dead. >15x = wash trading.
fn vol_liq_ratio_score(volume_24h: f64, liquidity_usd: f64) -> f64 {
    if liquidity_usd <= 0.0 {
        return 0.0;
    }
    let ratio = volume_24h / liquidity_usd;

    if ratio < 0.5 {
        0.2
    } else if ratio < 2.0 {
        // 0.5–2x: ramp 0.4→0.7 — values early accumulation
        0.4 + (ratio - 0.5) / 1.5 * 0.3
    } else if ratio <= 3.5 {
        // 2–3.5x: rise 0.7→1.0
        0.7 + (ratio - 2.0) / 1.5 * 0.3
    } else if ratio <= 5.0 {
        // 3.5–5x: decay 1.0→0.8
        1.0 - (ratio - 3.5) / 1.5 * 0.2
    } else if ratio <= 15.0 {
        // 5–15x: decay 0.8→0.3
        0.8 - (ratio - 5.0) / 10.0 * 0.5
    } else if ratio <= 30.0 {
        // 15–30x: wash trading likely
        0.15
    } else {
        0.05 // >30x: near-certain wash trading / bot farming
    }
}

/// Liquidity depth: $10k=0.3, $50k=0.7, $500k+=1.0 with linear interpolation.
fn liquidity_depth_score(liquidity_usd: f64) -> f64 {
    if liquidity_usd >= 500_000.0 {
        1.0
    } else if liquidity_usd >= 50_000.0 {
        // Linear interpolation from 0.7 at $50k to 1.0 at $500k
        0.7 + (liquidity_usd - 50_000.0) / 450_000.0 * 0.3
    } else if liquidity_usd >= 10_000.0 {
        // Linear interpolation from 0.3 at $10k to 0.7 at $50k
        0.3 + (liquidity_usd - 10_000.0) / 40_000.0 * 0.4
    } else if liquidity_usd > 0.0 {
        // Below $10k: linear from 0.0 to 0.3
        (liquidity_usd / 10_000.0) * 0.3
    } else {
        0.0
    }
}

/// Holder count: <100=0.2, 100-500=0.5, 500-5000=0.8, 5000+=1.0.
fn holder_count_score(holder_count: Option<u64>) -> f64 {
    match holder_count {
        None => 0.3,
        Some(c) if c < 100 => 0.2,
        Some(c) if c < 500 => 0.5,
        Some(c) if c < 5000 => 0.8,
        Some(_) => 1.0,
    }
}

/// Audit cleanliness: both disabled = 1.0, one disabled + unknown = 0.7,
/// any active authority = 0.1, both unknown = 0.3.
fn audit_score(mint_disabled: Option<bool>, freeze_disabled: Option<bool>) -> f64 {
    match (mint_disabled, freeze_disabled) {
        (Some(true), Some(true)) => 1.0,
        // One confirmed disabled, other unknown — decent
        (Some(true), None) | (None, Some(true)) => 0.7,
        // Any authority confirmed ACTIVE — rug lever, heavily penalize
        (Some(false), _) | (_, Some(false)) => 0.1,
        // Both unknown
        _ => 0.3,
    }
}

// ── Pump.fun-specific scoring model ──

use crate::intel::IntelReport;

/// Score a pump.fun graduated token based on structural quality factors.
/// Unlike `score_candidate` which uses price momentum, this scorer evaluates
/// the fundamentals that predict whether a pump.fun token will pump or rug.
///
/// 99.99% of pump.fun tokens are bot-deployed bundled Jito launches with fake
/// multi-wallet buyers. Social presence (twitter, website, telegram) is the
/// primary discriminator — bots don't create real social accounts.
///
/// Returns 0.0 - 1.0 where:
/// - 0.0 - 0.15: bot garbage, no social, serial deployer
/// - 0.15 - 0.35: suspicious, some metrics OK but no social proof
/// - 0.35 - 0.55: marginal, has some social but weak fundamentals
/// - 0.55 - 0.80: real project with community — worth a scout buy
pub fn score_pumpfun_candidate(report: &IntelReport) -> f64 {
    // Hard-reject gates removed — entry_manager.rs applies config-driven gates
    // (max_creator_deploys_24h, max_top1_holder_pct) before calling this scorer.
    // The scorer produces graduated penalties so the composite score expresses
    // quality differences rather than collapsing everything to 0.0.

    let dev = dev_quality_score(report);
    let holder = holder_fairness_score(report);
    let liq = pumpfun_liquidity_score(report);
    let social = social_presence_score(report);
    let time = time_of_week_score();

    // Social-dominant weighting (sum = 1.0).
    // Social is THE primary filter: bots don't create twitter/website/telegram.
    // Holder count and wallet age are trivially gamed with bundled Jito wallets.
    // Liquidity is similar across all graduates (~$12K). Time is noise.
    let score = social * 0.35 + dev * 0.20 + holder * 0.20 + liq * 0.15 + time * 0.10;

    // No-social floor: zero social presence = almost certainly a bot deploy.
    // Even with perfect dev/holder/liq/time, max possible without social is
    // ~0.61 * 0.25 = 0.15 — can never pass min_signal_score.
    if !report.has_website && !report.has_twitter && !report.has_telegram {
        return (score * 0.25).clamp(0.0, 1.0);
    }

    score.clamp(0.0, 1.0)
}

/// Dev wallet quality (0.0 - 1.0).
/// - Previous rugs detected = 0.0
/// - New wallet (< 24h) = 0.3
/// - Clean wallet (< 3 deploys, no rugs, > 24h old) = 1.0
/// - Deploy count has graduated penalty (entry_manager has config-driven hard gate)
fn dev_quality_score(report: &IntelReport) -> f64 {
    // Previous rug patterns.
    if report.creator_prev_rug_count > 0 {
        return 0.0;
    }

    // Wallet age scoring.
    // f64::MAX means dev_intel couldn't determine wallet age — treat as neutral.
    // NaN guard: NaN fails all comparisons, would fall through to else (1.0). Catch it early.
    let age_score =
        if !report.creator_wallet_age_hours.is_finite() || report.creator_wallet_age_hours > 1e18 {
            0.5 // unknown — neutral
        } else if report.creator_wallet_age_hours < 1.0 {
            0.2 // brand new wallet — very suspicious
        } else if report.creator_wallet_age_hours < 24.0 {
            0.4 // less than a day old — mildly suspicious
        } else if report.creator_wallet_age_hours < 168.0 {
            0.7 // less than a week old — somewhat new
        } else {
            1.0 // established wallet
        };

    // Deploy count graduated penalty.
    // Entry_manager's config gate (max_creator_deploys_24h) catches truly excessive deployers.
    // The scorer produces meaningful non-zero scores for tokens that pass the gate.
    let deploy_penalty = match report.creator_deploy_count_24h {
        0 => 1.0,
        1 => 0.9,
        2 => 0.7,
        3 => 0.5,
        4 => 0.3,
        5..=10 => 0.15,
        11..=25 => 0.08,
        _ => 0.03, // >25 deploys — near-zero but scored, not hard-zero
    };

    age_score * deploy_penalty
}

/// Holder fairness (0.0 - 1.0).
/// Fair distribution = stronger community signal, but bundlers trivially fake this.
/// - holder_count==0 = 0.3 (RPC failure → suspicious, not neutral)
/// - Graduated penalties for concentration (entry_manager has config-driven hard gates)
/// - Holder count capped by getTokenLargestAccounts API (max 20 results)
fn holder_fairness_score(report: &IntelReport) -> f64 {
    // RPC failure: holder_count==0 with top1==100% is a data gap, not a real whale.
    // Fresh pump.fun graduates may not have indexed holders yet. Treat as suspicious.
    if report.holder_count == 0 {
        return 0.3;
    }

    // Graduated concentration penalty.
    // Entry_manager's config gate (max_top1_holder_pct) catches extreme concentration.
    let top1_score = if report.top1_holder_pct < 5.0 {
        1.0
    } else if report.top1_holder_pct < 15.0 {
        0.8
    } else if report.top1_holder_pct < 25.0 {
        0.5
    } else if report.top1_holder_pct < 40.0 {
        0.2
    } else {
        0.05 // extreme concentration — near-zero but not hard-zero
    };

    let top5_score = if report.top5_holder_pct < 20.0 {
        1.0
    } else if report.top5_holder_pct < 35.0 {
        0.8
    } else if report.top5_holder_pct < 50.0 {
        0.5
    } else {
        0.2 // top 5 hold >50% — very concentrated
    };

    // Holder count bonus — conservative because bundlers trivially create 20+ wallets.
    // getTokenLargestAccounts caps at 20 results, so 20+ just means "hit API limit."
    let count_bonus = if report.holder_count >= 20 {
        0.8 // hit API cap — can't distinguish 20 from 200, don't over-reward
    } else if report.holder_count >= 15 {
        0.5
    } else if report.holder_count >= 10 {
        0.3
    } else {
        0.1 // <10 holders on a graduate = bonding curve leftovers only
    };

    top1_score * 0.4 + top5_score * 0.3 + count_bonus * 0.3
}

/// Liquidity depth after graduation (0.0 - 1.0).
/// Pump.fun tokens graduate with ~$12k liquidity, then LPs add more.
fn pumpfun_liquidity_score(report: &IntelReport) -> f64 {
    if report.liquidity_usd < 5_000.0 {
        0.1 // very thin
    } else if report.liquidity_usd < 10_000.0 {
        0.4 // below graduation level
    } else if report.liquidity_usd < 30_000.0 {
        0.7 // normal post-graduation
    } else if report.liquidity_usd < 100_000.0 {
        0.9 // strong liquidity
    } else {
        1.0 // deep pool
    }
}

/// Social presence from DexScreener data (0.0 - 1.0).
/// THE primary scam filter. Bundled Jito bots deploy tokens programmatically —
/// they don't create twitter accounts, websites, or telegram groups.
/// A real memecoin project almost always has at least twitter.
fn social_presence_score(report: &IntelReport) -> f64 {
    let mut score = 0.0;
    if report.has_twitter {
        score += 0.45; // Twitter is THE signal — memecoins live or die on CT
    }
    if report.has_website {
        score += 0.30;
    }
    if report.has_telegram {
        score += 0.25;
    }
    score
}

/// Time-of-week bonus (0.0 - 1.0).
/// Data shows Friday-Sunday and 11-14 UTC have the best graduation rates.
fn time_of_week_score() -> f64 {
    let now = chrono::Utc::now();
    let weekday = now.format("%a").to_string();
    let hour = now.format("%H").to_string().parse::<u32>().unwrap_or(12);

    let day_bonus = match weekday.as_str() {
        "Fri" | "Sat" | "Sun" => 0.6,
        "Mon" | "Thu" => 0.5,
        _ => 0.4, // Tue, Wed — slowest days
    };

    let hour_bonus = if (11..=14).contains(&hour) {
        0.6 // US morning + EU afternoon overlap — peak memecoin hours
    } else if (15..=20).contains(&hour) {
        0.5 // US afternoon
    } else if (8..=10).contains(&hour) {
        0.4 // EU morning
    } else {
        0.3 // off-peak
    };

    day_bonus * 0.5 + hour_bonus * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{EdgeCandidate, SignalSource};

    /// Build a minimal EdgeCandidate that scores well in all factors.
    fn base_candidate() -> EdgeCandidate {
        EdgeCandidate {
            mint: "MINT".to_string(),
            symbol: "SYM".to_string(),
            name: "Symbol".to_string(),
            price_usd: 1.0,
            price_change_5m: 3.0,
            price_change_1h: 10.0,
            price_change_24h: 40.0,
            volume_24h: 500_000.0,
            liquidity_usd: 100_000.0,
            market_cap: None,
            organic_score: Some(70.0),
            holder_count: Some(1000),
            audit_mint_disabled: Some(true),
            audit_freeze_disabled: Some(true),
            source: SignalSource::JupiterOrganicScore,
            signal_score: 0.0,
            discovered_at: 0,
            decimals: 9,
            buy_pressure_1h: Some(0.65),
            creation_timestamp: None,
        }
    }

    // ─── Source quality ───

    #[test]
    fn copy_trade_outscores_jupiter_recent() {
        let copy_source = source_quality_score(&SignalSource::CopyTrade {
            wallet: "abc".to_string(),
            wallet_label: "smart money".to_string(),
        });
        let recent_source = source_quality_score(&SignalSource::JupiterRecent);
        assert!(
            copy_source > recent_source,
            "CopyTrade ({copy_source}) should outscore JupiterRecent ({recent_source})"
        );
        assert_eq!(copy_source, 1.0);
        assert_eq!(recent_source, 0.5);
    }

    // ─── Momentum ───

    #[test]
    fn momentum_sweet_spot_5_to_15() {
        let mut c = base_candidate();

        // Peak at 15%: base=1.0
        c.price_change_1h = 15.0;
        c.price_change_5m = 5.0; // positive -> +0.1 bonus, capped at 1.0
        let score_peak = momentum_score(&c);
        assert!(
            (score_peak - 1.0).abs() < 1e-9,
            "peak at 15% should yield 1.0, got {score_peak}"
        );

        // At 10% (in sweet spot): base=0.85, +0.1 bonus = 0.95
        c.price_change_1h = 10.0;
        c.price_change_5m = 5.0;
        let score_sweet = momentum_score(&c);
        assert!(
            (score_sweet - 0.95).abs() < 1e-9,
            "at 10% with bonus should be 0.95, got {score_sweet}"
        );

        // Below 2%: base=0.3, bonus applies if 5m positive
        c.price_change_1h = 1.0;
        c.price_change_5m = 1.0;
        let score_low = momentum_score(&c);
        assert!(
            score_low < 0.45,
            "below 2% 1h should score below 0.45, got {score_low}"
        );

        // Above 80% with positive 5m: base decays from 0.5, +0.1 bonus
        c.price_change_1h = 100.0;
        c.price_change_5m = 5.0;
        let score_high = momentum_score(&c);
        // (0.5 - (100-80)/120*0.3) + 0.1 = 0.45 + 0.1 = 0.55, capped at 1.0 — but actually max(0.2)
        // base = (0.5 - 20/120*0.3).max(0.2) = (0.5-0.05).max(0.2) = 0.45
        // + bonus 0.1 = 0.55
        assert!(
            score_high > 0.5 && score_high < 0.6,
            "at 100% with positive 5m should be ~0.55, got {score_high}"
        );

        // Above 80% with negative 5m: base only
        c.price_change_5m = -1.0;
        let score_no_bonus = momentum_score(&c);
        assert!(
            (score_no_bonus - 0.45).abs() < 1e-9,
            "at 100% with negative 5m should be 0.45, got {score_no_bonus}"
        );

        // At 30% (sustained peak zone): base = 1.0 - (30-15)/25*0.15 = 0.91
        c.price_change_1h = 30.0;
        c.price_change_5m = -1.0; // no bonus
        let score_30 = momentum_score(&c);
        assert!(
            (score_30 - 0.91).abs() < 1e-9,
            "at 30% without bonus should be 0.91, got {score_30}"
        );
    }

    #[test]
    fn multi_timeframe_bonus() {
        let mut c = base_candidate();
        // At 10%: base=0.85; with both positive -> +0.1 = 0.95
        c.price_change_1h = 10.0;
        c.price_change_5m = 2.0;
        let score_both_positive = momentum_score(&c);
        assert!(
            (score_both_positive - 0.95).abs() < 1e-9,
            "10% + bonus should be 0.95, got {score_both_positive}"
        );

        // Same but 5m negative -> no bonus, base=0.85
        c.price_change_5m = -1.0;
        let score_no_bonus = momentum_score(&c);
        assert!(
            (score_no_bonus - 0.85).abs() < 1e-9,
            "10% without bonus should be 0.85, got {score_no_bonus}"
        );

        // Use 1% (below 2%) so bonus makes a visible difference
        c.price_change_1h = 1.0; // base = 0.3
        c.price_change_5m = 1.0; // positive
        let with_bonus = momentum_score(&c);
        // 0.3 + 0.1 = 0.4
        assert!(
            (with_bonus - 0.4).abs() < 1e-9,
            "bonus should add 0.1, got {with_bonus}"
        );

        c.price_change_5m = -1.0; // negative
        let without_bonus = momentum_score(&c);
        assert!(
            (without_bonus - 0.3).abs() < 1e-9,
            "no bonus, got {without_bonus}"
        );
    }

    // ─── Organic score ───

    #[test]
    fn organic_none_fallback_suspicious() {
        assert_eq!(organic_score_factor(None), 0.3);
        assert!((organic_score_factor(Some(100.0)) - 1.0).abs() < 1e-9);
        assert!((organic_score_factor(Some(0.0)) - 0.0).abs() < 1e-9);
        assert!((organic_score_factor(Some(50.0)) - 0.5).abs() < 1e-9);
    }

    // ─── Buy pressure ───

    #[test]
    fn buy_pressure_score_thresholds() {
        // None = suspicious 0.3
        assert_eq!(buy_pressure_score(None), 0.3);
        // Strong accumulation
        assert_eq!(buy_pressure_score(Some(0.7)), 1.0);
        assert_eq!(buy_pressure_score(Some(0.9)), 1.0);
        // Heavy selling
        assert_eq!(buy_pressure_score(Some(0.2)), 0.1);
        assert_eq!(buy_pressure_score(Some(0.0)), 0.1);
        // Neutral zone
        assert_eq!(buy_pressure_score(Some(0.5)), 0.5);
        // Ramping zone (0.55–0.7): at 0.55 = 0.6
        let score_ramp = buy_pressure_score(Some(0.55));
        assert!(
            (score_ramp - 0.6).abs() < 1e-9,
            "at 0.55 should be 0.6, got {score_ramp}"
        );
    }

    // ─── Vol/Liq ratio ───

    #[test]
    fn vol_liq_ratio_peaked_curve() {
        // Peak: ~3-3.5x range
        let peak = vol_liq_ratio_score(350.0, 100.0); // ratio = 3.5 -> 1.0
        assert!((peak - 1.0).abs() < 1e-9, "3.5x should be 1.0, got {peak}");

        // At 2.0x (entering peak zone): 0.7
        let at_2x = vol_liq_ratio_score(200.0, 100.0);
        assert!(
            (at_2x - 0.7).abs() < 1e-9,
            "2.0x should be 0.7, got {at_2x}"
        );

        // At 10x (5–15x decay zone): 0.8 - (10-5)/10*0.5 = 0.55
        let at_10x = vol_liq_ratio_score(1000.0, 100.0);
        assert!(
            (at_10x - 0.55).abs() < 1e-9,
            "10x should be 0.55, got {at_10x}"
        );

        // < 0.5x: 0.2
        assert_eq!(vol_liq_ratio_score(40.0, 100.0), 0.2); // ratio = 0.4

        // 15–30x: 0.15 (wash trading likely)
        assert_eq!(vol_liq_ratio_score(2100.0, 100.0), 0.15); // ratio = 21
    }

    #[test]
    fn vol_liq_zero_liquidity_returns_zero() {
        assert_eq!(vol_liq_ratio_score(100.0, 0.0), 0.0);
        assert_eq!(vol_liq_ratio_score(100.0, -1.0), 0.0);
    }

    // ─── Liquidity depth ───

    #[test]
    fn liquidity_depth_interpolation() {
        // Boundary: exactly $10k -> 0.3
        assert!((liquidity_depth_score(10_000.0) - 0.3).abs() < 1e-9);

        // Boundary: exactly $50k -> 0.7
        assert!((liquidity_depth_score(50_000.0) - 0.7).abs() < 1e-9);

        // Boundary: exactly $500k -> 1.0
        assert!((liquidity_depth_score(500_000.0) - 1.0).abs() < 1e-9);

        // Above $500k -> 1.0
        assert_eq!(liquidity_depth_score(1_000_000.0), 1.0);

        // Between $10k and $50k: midpoint $30k
        // 0.3 + (30000 - 10000) / 40000 * 0.4 = 0.3 + 0.2 = 0.5
        let mid = liquidity_depth_score(30_000.0);
        assert!(
            (mid - 0.5).abs() < 1e-9,
            "midpoint $30k should be 0.5, got {mid}"
        );

        // Below $10k: $5k -> (5000 / 10000) * 0.3 = 0.15
        let low = liquidity_depth_score(5_000.0);
        assert!((low - 0.15).abs() < 1e-9, "$5k should be 0.15, got {low}");
    }

    // ─── Holder count ───

    #[test]
    fn holder_count_thresholds() {
        assert_eq!(holder_count_score(None), 0.3);
        assert_eq!(holder_count_score(Some(50)), 0.2); // < 100
        assert_eq!(holder_count_score(Some(99)), 0.2);
        assert_eq!(holder_count_score(Some(100)), 0.5); // 100-499
        assert_eq!(holder_count_score(Some(499)), 0.5);
        assert_eq!(holder_count_score(Some(500)), 0.8); // 500-4999
        assert_eq!(holder_count_score(Some(4999)), 0.8);
        assert_eq!(holder_count_score(Some(5000)), 1.0); // 5000+
        assert_eq!(holder_count_score(Some(100_000)), 1.0);
    }

    // ─── Audit ───

    #[test]
    fn audit_both_disabled_max_score() {
        assert_eq!(audit_score(Some(true), Some(true)), 1.0);
        // Any active authority → heavily penalized
        assert_eq!(audit_score(Some(false), Some(false)), 0.1);
        assert_eq!(audit_score(Some(true), Some(false)), 0.1);
        assert_eq!(audit_score(Some(false), Some(true)), 0.1);
        // One disabled + unknown → decent
        assert_eq!(audit_score(Some(true), None), 0.7);
        assert_eq!(audit_score(None, Some(true)), 0.7);
        // Both unknown → suspicious
        assert_eq!(audit_score(None, None), 0.3);
    }

    // ─── Anti-chase multipliers (age-aware) ───

    #[test]
    fn anti_chase_fresh_token_no_penalty() {
        // Fresh PumpFunGraduated token (<30min) should NOT be penalized even at 250% 1h
        let mut c = base_candidate();
        c.price_change_1h = 250.0;
        c.source = SignalSource::PumpFunGraduated;
        c.discovered_at = chrono::Utc::now().timestamp() - 600; // 10 min ago

        let score_fresh = score_candidate(&c);

        // Same token but old (>2h) — should get 0.2x penalty
        let mut c_old = c.clone();
        c_old.source = SignalSource::JupiterOrganicScore; // scanner = treated as mature
        c_old.discovered_at = chrono::Utc::now().timestamp() - 7200; // 2h ago

        let score_old = score_candidate(&c_old);
        assert!(
            score_fresh > score_old * 2.0,
            "fresh token should score much higher than old: fresh={score_fresh}, old={score_old}"
        );
    }

    #[test]
    fn anti_chase_mid_age_mild_penalty() {
        // Token 30min-2h old with >300% 1h change gets 0.7x
        let mut c = base_candidate();
        c.price_change_1h = 350.0;
        c.source = SignalSource::PumpFunGraduated;
        c.discovered_at = chrono::Utc::now().timestamp() - 3600; // 60 min ago

        let score_penalized = score_candidate(&c);

        // Same but < 300%: no penalty in 30min-2h bracket
        let mut c_no_penalty = c.clone();
        c_no_penalty.price_change_1h = 250.0;
        let score_no_penalty = score_candidate(&c_no_penalty);

        assert!(
            score_penalized < score_no_penalty,
            "350% should be penalized more than 250% for mid-age token: penalized={score_penalized}, no_penalty={score_no_penalty}"
        );
    }

    #[test]
    fn anti_chase_old_token_harsh_penalty() {
        // Token > 2h old with >200% 1h change gets 0.2x
        let mut c = base_candidate();
        c.price_change_1h = 201.0;
        c.discovered_at = chrono::Utc::now().timestamp() - 86400; // 24h ago

        let score = score_candidate(&c);
        assert!(
            score < 0.25,
            "old token with >200% should get 0.2x penalty, score={score}"
        );
    }

    #[test]
    fn anti_chase_24h_over_500() {
        let mut c = base_candidate();
        c.price_change_24h = 501.0; // triggers 0.1x multiplier

        let score = score_candidate(&c);
        assert!(
            score < 0.15,
            "24h > 500% should apply 0.1x penalty, score={score}"
        );
    }

    #[test]
    fn anti_chase_recent_no_organic() {
        let mut c = base_candidate();
        c.source = SignalSource::JupiterRecent;
        c.organic_score = None; // triggers 0.7x multiplier

        let score_penalized = score_candidate(&c);

        // Compare: same candidate but with organic score (no penalty)
        let mut c_no_penalty = c.clone();
        c_no_penalty.organic_score = Some(50.0);
        let score_no_penalty = score_candidate(&c_no_penalty);

        // Penalized score should be meaningfully lower (0.7x multiplier)
        assert!(
            score_penalized < score_no_penalty * 0.85,
            "JupiterRecent + None organic should apply 0.7x penalty: penalized={score_penalized}, no_penalty={score_no_penalty}"
        );
    }

    // ─── Clamp test ───

    #[test]
    fn score_always_clamped_0_to_1() {
        // Pathological: all anti-chase multipliers fire simultaneously (old token)
        let mut c = base_candidate();
        c.price_change_1h = 200.0;
        c.price_change_24h = 600.0;
        c.source = SignalSource::JupiterRecent;
        c.organic_score = None;
        c.discovered_at = chrono::Utc::now().timestamp() - 86400; // old token
        let score = score_candidate(&c);
        assert!(
            (0.0..=1.0).contains(&score),
            "score must be in [0,1], got {score}"
        );

        // Pathological high: perfect inputs
        c.price_change_1h = 10.0;
        c.price_change_24h = 10.0;
        c.source = SignalSource::CopyTrade {
            wallet: "x".to_string(),
            wallet_label: "y".to_string(),
        };
        c.organic_score = Some(100.0);
        c.buy_pressure_1h = Some(0.8);
        c.holder_count = Some(100_000);
        c.audit_mint_disabled = Some(true);
        c.audit_freeze_disabled = Some(true);
        c.volume_24h = 300_000.0;
        c.liquidity_usd = 100_000.0; // ratio 3x -> near peak
        let score_high = score_candidate(&c);
        assert!(
            (0.0..=1.0).contains(&score_high),
            "score must be in [0,1], got {score_high}"
        );
    }
}
