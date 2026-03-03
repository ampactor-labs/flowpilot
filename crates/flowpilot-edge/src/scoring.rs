//! Multi-factor signal scoring for edge candidates.
//!
//! Computes a composite score (0.0 - 1.0) based on seven weighted factors:
//! source quality, momentum, organic score, volume/liquidity ratio,
//! liquidity depth, holder count, and audit cleanliness.
//!
//! Anti-chase multipliers penalize parabolic movers to avoid buying tops.

use crate::types::{EdgeCandidate, SignalSource};

/// Compute multi-factor signal score for a candidate (0.0 - 1.0).
pub fn score_candidate(candidate: &EdgeCandidate) -> f64 {
    let source = source_quality_score(&candidate.source);
    let momentum = momentum_score(candidate);
    let organic = organic_score_factor(candidate.organic_score);
    let vol_liq = vol_liq_ratio_score(candidate.volume_24h, candidate.liquidity_usd);
    let depth = liquidity_depth_score(candidate.liquidity_usd);
    let holders = holder_count_score(candidate.holder_count);
    let audit = audit_score(
        candidate.audit_mint_disabled,
        candidate.audit_freeze_disabled,
    );

    let mut score = source * 0.15
        + momentum * 0.25
        + organic * 0.20
        + vol_liq * 0.15
        + depth * 0.10
        + holders * 0.05
        + audit * 0.10;

    // Anti-chase multipliers
    if candidate.price_change_1h > 100.0 {
        score *= 0.2;
    }
    if candidate.price_change_24h > 500.0 {
        score *= 0.1;
    }
    if candidate.organic_score.is_none() && candidate.source == SignalSource::JupiterRecent {
        score *= 0.5;
    }

    score.clamp(0.0, 1.0)
}

/// Source quality: higher-conviction sources score higher.
fn source_quality_score(source: &SignalSource) -> f64 {
    match source {
        SignalSource::CopyTrade { .. } => 1.0,
        SignalSource::JupiterOrganicScore => 0.9,
        SignalSource::JupiterTrending => 0.8,
        SignalSource::DexScreenerBoosted => 0.7,
        SignalSource::JupiterTopTraded => 0.6,
        SignalSource::JupiterRecent => 0.5,
    }
}

/// Momentum: sweet spot is 5-30% 1h change. Penalize very low and very high.
/// Bonus for multi-timeframe alignment (5m AND 1h both positive).
fn momentum_score(candidate: &EdgeCandidate) -> f64 {
    let change_1h = candidate.price_change_1h;

    let base = if change_1h < 2.0 {
        0.3
    } else if (5.0..=30.0).contains(&change_1h) {
        1.0
    } else if change_1h > 50.0 {
        0.5
    } else if change_1h < 5.0 {
        // Linear interpolation from 0.3 at 2% to 1.0 at 5%
        0.3 + (change_1h - 2.0) / 3.0 * 0.7
    } else {
        // 30% to 50%: linear interpolation from 1.0 to 0.5
        1.0 - (change_1h - 30.0) / 20.0 * 0.5
    };

    // Multi-timeframe alignment bonus: 5m AND 1h both positive
    let bonus = if candidate.price_change_5m > 0.0 && candidate.price_change_1h > 0.0 {
        0.2
    } else {
        0.0
    };

    (base + bonus).min(1.0)
}

/// Organic score factor: organic_score / 100, fallback 0.5 if None.
fn organic_score_factor(organic_score: Option<f64>) -> f64 {
    match organic_score {
        Some(s) => (s / 100.0).clamp(0.0, 1.0),
        None => 0.5,
    }
}

/// Volume/Liquidity ratio: sweet spot 2-10x = 1.0, <1 = 0.3, >20 = 0.5.
fn vol_liq_ratio_score(volume_24h: f64, liquidity_usd: f64) -> f64 {
    if liquidity_usd <= 0.0 {
        return 0.0;
    }
    let ratio = volume_24h / liquidity_usd;

    if ratio < 1.0 {
        0.3
    } else if (2.0..=10.0).contains(&ratio) {
        1.0
    } else if ratio > 20.0 {
        0.5
    } else if ratio < 2.0 {
        // Linear interpolation from 0.3 at 1.0 to 1.0 at 2.0
        0.3 + (ratio - 1.0) * 0.7
    } else {
        // 10 to 20: linear interpolation from 1.0 to 0.5
        1.0 - (ratio - 10.0) / 10.0 * 0.5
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
    } else {
        // Below $10k: linear from 0.0 to 0.3
        (liquidity_usd / 10_000.0) * 0.3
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

/// Audit cleanliness: both disabled = 1.0, one missing = 0.5, both active = 0.1.
fn audit_score(mint_disabled: Option<bool>, freeze_disabled: Option<bool>) -> f64 {
    match (mint_disabled, freeze_disabled) {
        (Some(true), Some(true)) => 1.0,
        (Some(true), _) | (_, Some(true)) => 0.5,
        (Some(false), Some(false)) => 0.1,
        _ => 0.5, // Unknown / None treated as "one missing"
    }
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
            price_change_1h: 15.0,
            price_change_24h: 40.0,
            volume_24h: 500_000.0,
            liquidity_usd: 100_000.0,
            market_cap: None,
            organic_score: Some(70.0),
            holder_count: Some(1000),
            audit_mint_disabled: Some(true),
            audit_freeze_disabled: Some(true),
            source: SignalSource::JupiterTrending,
            signal_score: 0.0,
            discovered_at: 0,
            decimals: 9,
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
    fn momentum_sweet_spot_5_to_30() {
        // In sweet spot: both 5m and 1h positive means +0.2 bonus, capped at 1.0
        let mut c = base_candidate();

        // Inside 5-30% sweet spot: score should be 1.0 before bonus
        c.price_change_1h = 20.0;
        c.price_change_5m = 5.0; // positive -> bonus applies
        let score = momentum_score(&c);
        assert_eq!(score, 1.0, "sweet spot should yield 1.0 (bonus capped)");

        // Below 2% -> 0.3 base; bonus still applies if 5m positive
        c.price_change_1h = 1.0;
        c.price_change_5m = 1.0;
        let score_low = momentum_score(&c);
        assert!(
            score_low < 0.55,
            "below 2% 1h should score below 0.55, got {score_low}"
        );

        // Above 50% -> 0.5 base; with positive 5m bonus capped at 1.0
        c.price_change_1h = 60.0;
        c.price_change_5m = 5.0;
        let score_high = momentum_score(&c);
        // 0.5 + 0.2 = 0.7 (not capped)
        assert!(
            (score_high - 0.7).abs() < 1e-9,
            "above 50% with positive 5m should be 0.7, got {score_high}"
        );

        // Above 50% with negative 5m -> 0.5 (no bonus)
        c.price_change_5m = -1.0;
        let score_no_bonus = momentum_score(&c);
        assert!(
            (score_no_bonus - 0.5).abs() < 1e-9,
            "above 50% with negative 5m should be 0.5, got {score_no_bonus}"
        );
    }

    #[test]
    fn multi_timeframe_bonus() {
        let mut c = base_candidate();
        // 5m AND 1h both positive -> +0.2 bonus
        c.price_change_1h = 10.0; // in sweet spot (base=1.0) -> capped at 1.0
        c.price_change_5m = 2.0;
        let score_both_positive = momentum_score(&c);
        assert_eq!(score_both_positive, 1.0);

        // Only 1h positive, 5m negative -> no bonus
        c.price_change_5m = -1.0;
        let score_no_bonus = momentum_score(&c);
        assert_eq!(
            score_no_bonus, 1.0,
            "in sweet spot without bonus still 1.0 base"
        );

        // Use a value below sweet spot so bonus makes a visible difference
        c.price_change_1h = 1.0; // base = 0.3
        c.price_change_5m = 1.0; // positive
        let with_bonus = momentum_score(&c);
        // 0.3 + 0.2 = 0.5
        assert!(
            (with_bonus - 0.5).abs() < 1e-9,
            "bonus should add 0.2, got {with_bonus}"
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
    fn organic_none_fallback_half() {
        assert_eq!(organic_score_factor(None), 0.5);
        assert!((organic_score_factor(Some(100.0)) - 1.0).abs() < 1e-9);
        assert!((organic_score_factor(Some(0.0)) - 0.0).abs() < 1e-9);
        assert!((organic_score_factor(Some(50.0)) - 0.5).abs() < 1e-9);
    }

    // ─── Vol/Liq ratio ───

    #[test]
    fn vol_liq_ratio_sweet_spot() {
        // 2-10x is 1.0
        assert_eq!(vol_liq_ratio_score(200.0, 100.0), 1.0); // ratio = 2.0
        assert_eq!(vol_liq_ratio_score(1000.0, 100.0), 1.0); // ratio = 10.0

        // < 1x -> 0.3
        assert_eq!(vol_liq_ratio_score(50.0, 100.0), 0.3); // ratio = 0.5

        // > 20x -> 0.5
        assert_eq!(vol_liq_ratio_score(2100.0, 100.0), 0.5); // ratio = 21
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
        assert_eq!(audit_score(Some(false), Some(false)), 0.1);
        // One missing -> 0.5
        assert_eq!(audit_score(None, None), 0.5);
        // One true -> 0.5
        assert_eq!(audit_score(Some(true), Some(false)), 0.5);
        assert_eq!(audit_score(Some(false), Some(true)), 0.5);
    }

    // ─── Anti-chase multipliers ───

    #[test]
    fn anti_chase_1h_over_100() {
        let mut c = base_candidate();
        c.price_change_1h = 101.0; // triggers 0.2x multiplier

        let score = score_candidate(&c);
        // Score should be well below what it would be without the penalty
        // Without penalty: roughly 0.15*0.8 + 0.25*(0.5+0.2) + 0.20*0.7 + 0.15*1.0 + 0.10*1.0 + 0.05*0.8 + 0.10*1.0 ~= 0.6625
        // With 0.2x penalty: ~0.1325
        assert!(
            score < 0.25,
            "1h > 100% should apply 0.2x penalty, score={score}"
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
        c.organic_score = None; // triggers 0.5x multiplier

        let score_penalized = score_candidate(&c);

        // Compare: same candidate but with organic score (no penalty)
        let mut c_no_penalty = c.clone();
        c_no_penalty.organic_score = Some(50.0);
        let score_no_penalty = score_candidate(&c_no_penalty);

        // Penalized score should be significantly lower
        assert!(
            score_penalized < score_no_penalty * 0.8,
            "JupiterRecent + None organic should apply 0.5x penalty: penalized={score_penalized}, no_penalty={score_no_penalty}"
        );
    }

    // ─── Clamp test ───

    #[test]
    fn score_always_clamped_0_to_1() {
        // Pathological: all anti-chase multipliers fire simultaneously
        let mut c = base_candidate();
        c.price_change_1h = 200.0;
        c.price_change_24h = 600.0;
        c.source = SignalSource::JupiterRecent;
        c.organic_score = None;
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
        c.holder_count = Some(100_000);
        c.audit_mint_disabled = Some(true);
        c.audit_freeze_disabled = Some(true);
        c.volume_24h = 500_000.0;
        c.liquidity_usd = 100_000.0;
        let score_high = score_candidate(&c);
        assert!(
            (0.0..=1.0).contains(&score_high),
            "score must be in [0,1], got {score_high}"
        );
    }
}
