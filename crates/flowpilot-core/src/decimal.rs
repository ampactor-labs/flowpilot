use rust_decimal::Decimal;

/// Round a quantity down to a given number of decimal places.
/// Used to ensure order quantities match exchange precision requirements.
pub fn floor_to_precision(value: Decimal, decimals: u32) -> Decimal {
    let factor = ten_pow(decimals);
    (value * factor).floor() / factor
}

fn ten_pow(n: u32) -> Decimal {
    let mut result = Decimal::ONE;
    for _ in 0..n {
        result *= Decimal::TEN;
    }
    result
}

/// Round a price to a given number of decimal places (standard rounding).
pub fn round_to_precision(value: Decimal, decimals: u32) -> Decimal {
    value.round_dp(decimals)
}

/// Calculate the quantity per grid level given total investment, grid count, and average price.
pub fn quantity_per_grid(
    total_investment_usd: Decimal,
    grid_count: u32,
    avg_price: Decimal,
    quantity_precision: u32,
) -> Decimal {
    let raw = total_investment_usd / Decimal::from(grid_count) / avg_price;
    floor_to_precision(raw, quantity_precision)
}

/// Calculate basis points between two values: (a - b) / b * 10000
pub fn spread_bps(a: Decimal, b: Decimal) -> Decimal {
    if b.is_zero() {
        return Decimal::ZERO;
    }
    (a - b) / b * Decimal::from(10_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_floor_to_precision() {
        assert_eq!(floor_to_precision(dec!(1.23456), 2), dec!(1.23));
        assert_eq!(floor_to_precision(dec!(1.999), 2), dec!(1.99));
        assert_eq!(floor_to_precision(dec!(0.001), 2), dec!(0.00));
    }

    #[test]
    fn test_round_to_precision() {
        assert_eq!(round_to_precision(dec!(1.235), 2), dec!(1.24));
        assert_eq!(round_to_precision(dec!(1.234), 2), dec!(1.23));
    }

    #[test]
    fn test_quantity_per_grid() {
        let qty = quantity_per_grid(dec!(200), 10, dec!(100), 4);
        assert_eq!(qty, dec!(0.2000));
    }

    #[test]
    fn test_spread_bps() {
        assert_eq!(spread_bps(dec!(101), dec!(100)), dec!(100));
        assert_eq!(spread_bps(dec!(100), dec!(100)), dec!(0));
    }

    #[test]
    fn test_spread_bps_zero_denom() {
        assert_eq!(spread_bps(dec!(100), dec!(0)), dec!(0));
    }
}
