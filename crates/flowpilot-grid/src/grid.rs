use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use flowpilot_core::config::GridType;
use flowpilot_core::decimal::floor_to_precision;

/// A single grid level with price and quantity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridLevel {
    pub index: u32,
    pub price: Decimal,
    pub quantity: Decimal,
}

/// Compute grid price levels based on configuration.
///
/// For **arithmetic** grids: step = (upper - lower) / count, levels at lower + i*step
/// For **geometric** grids: ratio = (upper/lower)^(1/count), levels at lower * ratio^i
///
/// Returns levels sorted from lowest to highest price.
pub fn calculate_grid_levels(
    lower: Decimal,
    upper: Decimal,
    count: u32,
    grid_type: &GridType,
    total_investment_usd: Decimal,
    quantity_precision: u32,
) -> Vec<GridLevel> {
    let prices = match grid_type {
        GridType::Arithmetic => calculate_arithmetic_prices(lower, upper, count),
        GridType::Geometric => calculate_geometric_prices(lower, upper, count),
    };

    if prices.is_empty() {
        return vec![];
    }

    let avg_price = prices.iter().copied().sum::<Decimal>() / Decimal::from(prices.len() as u32);

    let quantity_per_level = if avg_price.is_zero() || count == 0 {
        Decimal::ZERO
    } else {
        floor_to_precision(
            total_investment_usd / Decimal::from(count) / avg_price,
            quantity_precision,
        )
    };

    prices
        .into_iter()
        .enumerate()
        .map(|(i, price)| GridLevel {
            index: i as u32,
            price,
            quantity: quantity_per_level,
        })
        .collect()
}

fn calculate_arithmetic_prices(lower: Decimal, upper: Decimal, count: u32) -> Vec<Decimal> {
    if count == 0 {
        return vec![];
    }
    let step = (upper - lower) / Decimal::from(count);
    (0..=count)
        .map(|i| lower + step * Decimal::from(i))
        .collect()
}

fn calculate_geometric_prices(lower: Decimal, upper: Decimal, count: u32) -> Vec<Decimal> {
    if count == 0 || lower.is_zero() {
        return vec![];
    }

    // ratio = (upper/lower)^(1/count)
    // We compute this using ln/exp approximation via f64, then convert back.
    // For grid trading the precision loss is acceptable since we round to price precision.
    let lower_f = decimal_to_f64(lower);
    let upper_f = decimal_to_f64(upper);

    if lower_f <= 0.0 || upper_f <= 0.0 {
        return vec![];
    }

    let ratio = (upper_f / lower_f).powf(1.0 / count as f64);

    (0..=count)
        .map(|i| {
            let price_f = lower_f * ratio.powi(i as i32);
            // Convert back to Decimal with 8 decimal places of precision
            Decimal::try_from(price_f).unwrap_or(lower)
        })
        .collect()
}

fn decimal_to_f64(d: Decimal) -> f64 {
    use std::str::FromStr;
    f64::from_str(&d.to_string()).unwrap_or(0.0)
}

/// Calculate the price at which to place a sell order for a given buy level.
/// For arithmetic grids this is buy_price + step.
/// For geometric grids this is buy_price * ratio.
pub fn sell_price_for_level(
    buy_price: Decimal,
    grid_type: &GridType,
    lower: Decimal,
    upper: Decimal,
    count: u32,
    price_precision: u32,
) -> Decimal {
    let raw = match grid_type {
        GridType::Arithmetic => {
            let step = (upper - lower) / Decimal::from(count);
            buy_price + step
        }
        GridType::Geometric => {
            let lower_f = decimal_to_f64(lower);
            let upper_f = decimal_to_f64(upper);
            let ratio = (upper_f / lower_f).powf(1.0 / count as f64);
            let sell_f = decimal_to_f64(buy_price) * ratio;
            Decimal::try_from(sell_f).unwrap_or(buy_price)
        }
    };
    flowpilot_core::decimal::round_to_precision(raw, price_precision)
}

/// Calculate the price at which to place a buy order for a given sell level.
pub fn buy_price_for_level(
    sell_price: Decimal,
    grid_type: &GridType,
    lower: Decimal,
    upper: Decimal,
    count: u32,
    price_precision: u32,
) -> Decimal {
    let raw = match grid_type {
        GridType::Arithmetic => {
            let step = (upper - lower) / Decimal::from(count);
            sell_price - step
        }
        GridType::Geometric => {
            let lower_f = decimal_to_f64(lower);
            let upper_f = decimal_to_f64(upper);
            let ratio = (upper_f / lower_f).powf(1.0 / count as f64);
            let buy_f = decimal_to_f64(sell_price) / ratio;
            Decimal::try_from(buy_f).unwrap_or(sell_price)
        }
    };
    flowpilot_core::decimal::round_to_precision(raw, price_precision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_arithmetic_grid_levels() {
        let levels = calculate_grid_levels(
            dec!(100),
            dec!(200),
            5,
            &GridType::Arithmetic,
            dec!(1000),
            4,
        );
        // 5 intervals => 6 levels: 100, 120, 140, 160, 180, 200
        assert_eq!(levels.len(), 6);
        assert_eq!(levels[0].price, dec!(100));
        assert_eq!(levels[1].price, dec!(120));
        assert_eq!(levels[2].price, dec!(140));
        assert_eq!(levels[3].price, dec!(160));
        assert_eq!(levels[4].price, dec!(180));
        assert_eq!(levels[5].price, dec!(200));
    }

    #[test]
    fn test_arithmetic_grid_quantity() {
        let levels = calculate_grid_levels(
            dec!(100),
            dec!(200),
            5,
            &GridType::Arithmetic,
            dec!(1000),
            4,
        );
        // All levels have the same quantity
        let q = levels[0].quantity;
        for level in &levels {
            assert_eq!(level.quantity, q);
        }
        // quantity_per_level = 1000 / 5 / avg_price
        // avg_price = (100+120+140+160+180+200)/6 = 150
        // quantity = 1000 / 5 / 150 = 1.3333... => floor to 4 dp = 1.3333
        assert_eq!(q, dec!(1.3333));
    }

    #[test]
    fn test_geometric_grid_levels() {
        let levels =
            calculate_grid_levels(dec!(100), dec!(400), 2, &GridType::Geometric, dec!(1000), 4);
        // ratio = (400/100)^(1/2) = 2
        // levels: 100, 200, 400
        assert_eq!(levels.len(), 3);
        // Geometric uses f64 so allow small rounding
        let p0 = levels[0].price;
        let p1 = levels[1].price;
        let p2 = levels[2].price;
        assert!((p0 - dec!(100)).abs() < dec!(0.01));
        assert!((p1 - dec!(200)).abs() < dec!(0.01));
        assert!((p2 - dec!(400)).abs() < dec!(0.01));
    }

    #[test]
    fn test_zero_count() {
        let levels = calculate_grid_levels(
            dec!(100),
            dec!(200),
            0,
            &GridType::Arithmetic,
            dec!(1000),
            4,
        );
        assert!(levels.is_empty());
    }

    #[test]
    fn test_sell_price_arithmetic() {
        let sell =
            sell_price_for_level(dec!(100), &GridType::Arithmetic, dec!(100), dec!(200), 5, 2);
        // step = (200-100)/5 = 20, sell = 100+20 = 120
        assert_eq!(sell, dec!(120.00));
    }

    #[test]
    fn test_buy_price_arithmetic() {
        let buy = buy_price_for_level(dec!(120), &GridType::Arithmetic, dec!(100), dec!(200), 5, 2);
        assert_eq!(buy, dec!(100.00));
    }

    #[test]
    fn test_sell_price_geometric() {
        let sell =
            sell_price_for_level(dec!(100), &GridType::Geometric, dec!(100), dec!(400), 2, 2);
        // ratio = 2, sell = 100*2 = 200
        assert!((sell - dec!(200)).abs() < dec!(0.01));
    }

    #[test]
    fn test_buy_price_geometric() {
        let buy = buy_price_for_level(dec!(200), &GridType::Geometric, dec!(100), dec!(400), 2, 2);
        assert!((buy - dec!(100)).abs() < dec!(0.01));
    }
}
