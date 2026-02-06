use rust_decimal::Decimal;

/// The minimum tick value for concentrated liquidity pools (Uniswap V3 style).
pub const MIN_TICK: i32 = -887272;

/// The maximum tick value for concentrated liquidity pools.
pub const MAX_TICK: i32 = 887272;

/// Base for tick calculations: 1.0001
const TICK_BASE: f64 = 1.0001;

/// Convert a price to the nearest tick index.
///
/// For concentrated liquidity pools (Uniswap V3, Orca Whirlpool, Raydium CLMM),
/// price = 1.0001^tick, so tick = log(price) / log(1.0001).
///
/// Returns the tick rounded down to the nearest valid tick for the given spacing.
pub fn price_to_tick(price: Decimal, tick_spacing: i32) -> i32 {
    if price.is_zero() || price.is_sign_negative() {
        return MIN_TICK;
    }

    let price_f64 = decimal_to_f64(price);
    if price_f64 <= 0.0 {
        return MIN_TICK;
    }

    let raw_tick = price_f64.ln() / TICK_BASE.ln();
    let tick = raw_tick.floor() as i32;

    // Round down to nearest tick spacing
    let aligned = (tick / tick_spacing) * tick_spacing;
    aligned.clamp(MIN_TICK, MAX_TICK)
}

/// Convert a tick index to the corresponding price.
///
/// price = 1.0001^tick
pub fn tick_to_price(tick: i32) -> Decimal {
    let tick = tick.clamp(MIN_TICK, MAX_TICK);
    let price_f64 = TICK_BASE.powi(tick);

    // Convert back to Decimal with reasonable precision
    Decimal::try_from(price_f64).unwrap_or(Decimal::ONE)
}

/// Get the standard tick spacing for a given fee tier (in basis points).
///
/// Common fee tiers and their tick spacings:
/// - 1 bps (0.01%): tick spacing 1
/// - 5 bps (0.05%): tick spacing 10
/// - 30 bps (0.30%): tick spacing 60
/// - 100 bps (1.00%): tick spacing 200
pub fn tick_spacing_for_fee(fee_bps: u32) -> i32 {
    match fee_bps {
        1 => 1,
        5 => 10,
        30 => 60,
        100 => 200,
        _ => {
            // Default to fee/5 with minimum of 1
            (fee_bps as i32 / 5).max(1)
        }
    }
}

/// Calculate the tick for a price that is offset by a percentage from the current price.
///
/// Returns the tick for price * (1 + offset_pct/100), aligned to tick spacing.
pub fn offset_tick(current_price: Decimal, offset_pct: Decimal, tick_spacing: i32) -> i32 {
    let multiplier = Decimal::ONE + offset_pct / Decimal::ONE_HUNDRED;
    let target_price = current_price * multiplier;
    price_to_tick(target_price, tick_spacing)
}

/// Calculate the number of ticks in a range.
pub fn ticks_in_range(lower_tick: i32, upper_tick: i32, tick_spacing: i32) -> u32 {
    if upper_tick <= lower_tick || tick_spacing <= 0 {
        return 0;
    }
    ((upper_tick - lower_tick) / tick_spacing) as u32
}

fn decimal_to_f64(d: Decimal) -> f64 {
    use std::str::FromStr;
    f64::from_str(&d.to_string()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_price_to_tick_basic() {
        // At price = 1.0, tick should be 0
        let tick = price_to_tick(dec!(1.0), 1);
        assert_eq!(tick, 0);
    }

    #[test]
    fn test_price_to_tick_higher_price() {
        // At price = 1.0001, tick should be 1
        let tick = price_to_tick(dec!(1.0001), 1);
        assert_eq!(tick, 1);
    }

    #[test]
    fn test_price_to_tick_lower_price() {
        // At price < 1, tick should be negative
        let tick = price_to_tick(dec!(0.9999), 1);
        assert!(tick < 0);
    }

    #[test]
    fn test_tick_to_price_zero() {
        let price = tick_to_price(0);
        // 1.0001^0 = 1.0
        assert!((price - dec!(1.0)).abs() < dec!(0.0001));
    }

    #[test]
    fn test_tick_to_price_positive() {
        let price = tick_to_price(10000);
        // 1.0001^10000 ~= 2.718 (approximately e)
        assert!(price > dec!(2.5));
        assert!(price < dec!(3.0));
    }

    #[test]
    fn test_tick_to_price_negative() {
        let price = tick_to_price(-10000);
        // 1.0001^-10000 ~= 0.368
        assert!(price > dec!(0.3));
        assert!(price < dec!(0.4));
    }

    #[test]
    fn test_roundtrip() {
        let original_price = dec!(100.0);
        let tick = price_to_tick(original_price, 1);
        let recovered_price = tick_to_price(tick);
        // Should be within 0.01% due to tick discretization
        let diff_pct = ((recovered_price - original_price) / original_price).abs();
        assert!(diff_pct < dec!(0.0001));
    }

    #[test]
    fn test_tick_spacing_alignment() {
        let price = dec!(1500.0);
        let tick_60 = price_to_tick(price, 60);
        // Tick should be divisible by 60
        assert_eq!(tick_60 % 60, 0);
    }

    #[test]
    fn test_tick_spacing_for_fee() {
        assert_eq!(tick_spacing_for_fee(1), 1);
        assert_eq!(tick_spacing_for_fee(5), 10);
        assert_eq!(tick_spacing_for_fee(30), 60);
        assert_eq!(tick_spacing_for_fee(100), 200);
    }

    #[test]
    fn test_offset_tick() {
        let current = dec!(100.0);
        let tick_spacing = 60;

        // +5% should give a higher tick
        let upper = offset_tick(current, dec!(5), tick_spacing);
        let lower = offset_tick(current, dec!(-5), tick_spacing);

        assert!(upper > lower);
    }

    #[test]
    fn test_ticks_in_range() {
        assert_eq!(ticks_in_range(0, 600, 60), 10);
        assert_eq!(ticks_in_range(-300, 300, 60), 10);
        assert_eq!(ticks_in_range(100, 100, 60), 0);
        assert_eq!(ticks_in_range(200, 100, 60), 0);
    }

    #[test]
    fn test_price_to_tick_edge_cases() {
        // Zero price
        assert_eq!(price_to_tick(dec!(0), 1), MIN_TICK);

        // Negative price
        assert_eq!(price_to_tick(dec!(-1), 1), MIN_TICK);

        // Very small price
        let tick = price_to_tick(dec!(0.000001), 1);
        assert!(tick < -100000);

        // Very large price
        let tick = price_to_tick(dec!(1000000), 1);
        assert!(tick > 100000);
    }

    #[test]
    fn test_tick_to_price_clamping() {
        // Beyond min tick should clamp
        let price_min = tick_to_price(MIN_TICK - 1000);
        let price_at_min = tick_to_price(MIN_TICK);
        assert_eq!(price_min, price_at_min);

        // Beyond max tick should clamp
        let price_max = tick_to_price(MAX_TICK + 1000);
        let price_at_max = tick_to_price(MAX_TICK);
        assert_eq!(price_max, price_at_max);
    }
}
