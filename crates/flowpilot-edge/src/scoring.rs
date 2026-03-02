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
