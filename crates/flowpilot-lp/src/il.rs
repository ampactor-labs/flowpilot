use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum ILError {
    #[error("invalid price range: lower {lower} >= upper {upper}")]
    InvalidPriceRange { lower: Decimal, upper: Decimal },

    #[error("price must be positive: {0}")]
    InvalidPrice(Decimal),

    #[error("sqrt calculation failed for: {0}")]
    SqrtFailed(Decimal),

    #[error("liquidity must be positive: {0}")]
    InvalidLiquidity(Decimal),
}

/// Result type for IL calculations.
pub type Result<T> = std::result::Result<T, ILError>;

/// Represents a concentrated liquidity position with a price range.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcentratedPosition {
    /// Lower bound of the price range (token1/token0).
    pub price_lower: Decimal,
    /// Upper bound of the price range (token1/token0).
    pub price_upper: Decimal,
    /// Amount of token0 deposited at entry.
    pub token0_deposited: Decimal,
    /// Amount of token1 deposited at entry.
    pub token1_deposited: Decimal,
    /// Price at entry (token1/token0).
    pub entry_price: Decimal,
    /// Virtual liquidity of the position.
    pub liquidity: Decimal,
}

/// Result of an impermanent loss calculation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ILResult {
    /// Impermanent loss as a decimal (negative = loss, e.g., -0.05 = 5% loss).
    pub il_ratio: Decimal,
    /// Impermanent loss in absolute terms (value_lp - value_hodl).
    pub il_absolute: Decimal,
    /// Current value if tokens were held without providing liquidity.
    pub hodl_value: Decimal,
    /// Current value of the LP position.
    pub lp_value: Decimal,
    /// Whether the position is currently in range.
    pub in_range: bool,
    /// Current token0 amount in the position.
    pub current_token0: Decimal,
    /// Current token1 amount in the position.
    pub current_token1: Decimal,
}

/// Calculate the square root of a Decimal using Newton-Raphson method.
/// Precision: iterates until change is less than 1e-18.
pub fn decimal_sqrt(value: Decimal) -> Result<Decimal> {
    if value < Decimal::ZERO {
        return Err(ILError::SqrtFailed(value));
    }
    if value.is_zero() {
        return Ok(Decimal::ZERO);
    }
    if value == Decimal::ONE {
        return Ok(Decimal::ONE);
    }

    // Newton-Raphson: x_{n+1} = (x_n + value / x_n) / 2
    let mut guess = value / Decimal::TWO;
    let epsilon = Decimal::new(1, 18); // 1e-18
    let two = Decimal::TWO;

    for _ in 0..100 {
        let next = (guess + value / guess) / two;
        let diff = if next > guess {
            next - guess
        } else {
            guess - next
        };
        if diff < epsilon {
            return Ok(next);
        }
        guess = next;
    }

    Ok(guess)
}

/// Calculate sqrt(price) for concentrated liquidity math.
fn sqrt_price(price: Decimal) -> Result<Decimal> {
    if price <= Decimal::ZERO {
        return Err(ILError::InvalidPrice(price));
    }
    decimal_sqrt(price)
}

/// Calculate the virtual liquidity (L) from token amounts and price range.
/// For a position at price P within range [Pa, Pb]:
/// L = token0 * sqrt(P) * sqrt(Pb) / (sqrt(Pb) - sqrt(P))
/// L = token1 / (sqrt(P) - sqrt(Pa))
pub fn calculate_liquidity(
    token0: Decimal,
    token1: Decimal,
    current_price: Decimal,
    price_lower: Decimal,
    price_upper: Decimal,
) -> Result<Decimal> {
    validate_price_range(price_lower, price_upper)?;

    let sqrt_p = sqrt_price(current_price)?;
    let sqrt_pa = sqrt_price(price_lower)?;
    let sqrt_pb = sqrt_price(price_upper)?;

    // Clamp sqrt_p to range
    let sqrt_p_clamped = sqrt_p.max(sqrt_pa).min(sqrt_pb);

    // Calculate liquidity from both token amounts
    let l0 = if sqrt_pb > sqrt_p_clamped && !token0.is_zero() {
        token0 * sqrt_p_clamped * sqrt_pb / (sqrt_pb - sqrt_p_clamped)
    } else {
        Decimal::ZERO
    };

    let l1 = if sqrt_p_clamped > sqrt_pa && !token1.is_zero() {
        token1 / (sqrt_p_clamped - sqrt_pa)
    } else {
        Decimal::ZERO
    };

    // Return the minimum non-zero liquidity (or max if one is zero)
    let liquidity = if l0.is_zero() {
        l1
    } else if l1.is_zero() {
        l0
    } else {
        l0.min(l1)
    };

    if liquidity <= Decimal::ZERO {
        return Err(ILError::InvalidLiquidity(liquidity));
    }

    Ok(liquidity)
}

/// Calculate token amounts for a position given liquidity and current price.
/// Returns (token0, token1).
pub fn calculate_amounts_from_liquidity(
    liquidity: Decimal,
    current_price: Decimal,
    price_lower: Decimal,
    price_upper: Decimal,
) -> Result<(Decimal, Decimal)> {
    validate_price_range(price_lower, price_upper)?;

    if liquidity <= Decimal::ZERO {
        return Err(ILError::InvalidLiquidity(liquidity));
    }

    let sqrt_p = sqrt_price(current_price)?;
    let sqrt_pa = sqrt_price(price_lower)?;
    let sqrt_pb = sqrt_price(price_upper)?;

    let (token0, token1) = if sqrt_p <= sqrt_pa {
        // Price below range: all token0
        let amount0 = liquidity * (sqrt_pb - sqrt_pa) / (sqrt_pa * sqrt_pb);
        (amount0, Decimal::ZERO)
    } else if sqrt_p >= sqrt_pb {
        // Price above range: all token1
        let amount1 = liquidity * (sqrt_pb - sqrt_pa);
        (Decimal::ZERO, amount1)
    } else {
        // Price in range: mix of both tokens
        let amount0 = liquidity * (sqrt_pb - sqrt_p) / (sqrt_p * sqrt_pb);
        let amount1 = liquidity * (sqrt_p - sqrt_pa);
        (amount0, amount1)
    };

    Ok((token0, token1))
}

/// Calculate the value of a position at a given price.
/// Value = token0 * price + token1
pub fn calculate_position_value(
    liquidity: Decimal,
    current_price: Decimal,
    price_lower: Decimal,
    price_upper: Decimal,
) -> Result<Decimal> {
    let (token0, token1) = calculate_amounts_from_liquidity(
        liquidity,
        current_price,
        price_lower,
        price_upper,
    )?;

    Ok(token0 * current_price + token1)
}

/// Calculate the HODL value: what the tokens would be worth if just held.
/// HODL value = initial_token0 * current_price + initial_token1
pub fn calculate_hodl_value(
    initial_token0: Decimal,
    initial_token1: Decimal,
    current_price: Decimal,
) -> Decimal {
    initial_token0 * current_price + initial_token1
}

/// Validate that the price range is valid (lower < upper, both positive).
fn validate_price_range(price_lower: Decimal, price_upper: Decimal) -> Result<()> {
    if price_lower <= Decimal::ZERO {
        return Err(ILError::InvalidPrice(price_lower));
    }
    if price_upper <= Decimal::ZERO {
        return Err(ILError::InvalidPrice(price_upper));
    }
    if price_lower >= price_upper {
        return Err(ILError::InvalidPriceRange {
            lower: price_lower,
            upper: price_upper,
        });
    }
    Ok(())
}

/// Check if a price is within the position's range.
pub fn is_in_range(current_price: Decimal, price_lower: Decimal, price_upper: Decimal) -> bool {
    current_price >= price_lower && current_price <= price_upper
}

/// Calculate impermanent loss for a concentrated liquidity position.
///
/// # Arguments
/// * `position` - The concentrated liquidity position
/// * `current_price` - Current market price (token1/token0)
///
/// # Returns
/// * `ILResult` containing IL ratio, absolute values, and position details
///
/// # Impermanent Loss Formula (Concentrated Liquidity)
/// For concentrated liquidity, IL depends on:
/// - The price range [Pa, Pb]
/// - Entry price P0
/// - Current price P
///
/// IL is calculated as: (LP_value - HODL_value) / HODL_value
/// Where values are calculated considering the price range constraints.
pub fn calculate_impermanent_loss(
    position: &ConcentratedPosition,
    current_price: Decimal,
) -> Result<ILResult> {
    validate_price_range(position.price_lower, position.price_upper)?;

    if current_price <= Decimal::ZERO {
        return Err(ILError::InvalidPrice(current_price));
    }

    // Calculate current LP position value
    let (current_token0, current_token1) = calculate_amounts_from_liquidity(
        position.liquidity,
        current_price,
        position.price_lower,
        position.price_upper,
    )?;

    let lp_value = current_token0 * current_price + current_token1;

    // Calculate HODL value (what we'd have if we just held the original tokens)
    let hodl_value = calculate_hodl_value(
        position.token0_deposited,
        position.token1_deposited,
        current_price,
    );

    // Calculate IL
    let il_absolute = lp_value - hodl_value;
    let il_ratio = if hodl_value.is_zero() {
        Decimal::ZERO
    } else {
        il_absolute / hodl_value
    };

    let in_range = is_in_range(current_price, position.price_lower, position.price_upper);

    Ok(ILResult {
        il_ratio,
        il_absolute,
        hodl_value,
        lp_value,
        in_range,
        current_token0,
        current_token1,
    })
}

/// Create a concentrated position from initial deposit parameters.
///
/// # Arguments
/// * `token0_amount` - Amount of token0 to deposit
/// * `token1_amount` - Amount of token1 to deposit
/// * `current_price` - Current market price (token1/token0)
/// * `price_lower` - Lower bound of price range
/// * `price_upper` - Upper bound of price range
pub fn create_position(
    token0_amount: Decimal,
    token1_amount: Decimal,
    current_price: Decimal,
    price_lower: Decimal,
    price_upper: Decimal,
) -> Result<ConcentratedPosition> {
    validate_price_range(price_lower, price_upper)?;

    if current_price <= Decimal::ZERO {
        return Err(ILError::InvalidPrice(current_price));
    }

    let liquidity = calculate_liquidity(
        token0_amount,
        token1_amount,
        current_price,
        price_lower,
        price_upper,
    )?;

    Ok(ConcentratedPosition {
        price_lower,
        price_upper,
        token0_deposited: token0_amount,
        token1_deposited: token1_amount,
        entry_price: current_price,
        liquidity,
    })
}

/// Calculate IL for the simple case of full-range (v2-style) liquidity.
/// This is a special case where price_lower -> 0 and price_upper -> infinity.
///
/// # Formula
/// IL_ratio = 2 * sqrt(price_ratio) / (1 + price_ratio) - 1
/// where price_ratio = current_price / entry_price
pub fn calculate_v2_impermanent_loss(
    entry_price: Decimal,
    current_price: Decimal,
) -> Result<Decimal> {
    if entry_price <= Decimal::ZERO {
        return Err(ILError::InvalidPrice(entry_price));
    }
    if current_price <= Decimal::ZERO {
        return Err(ILError::InvalidPrice(current_price));
    }

    let price_ratio = current_price / entry_price;
    let sqrt_ratio = decimal_sqrt(price_ratio)?;

    // IL = 2 * sqrt(r) / (1 + r) - 1
    let il = Decimal::TWO * sqrt_ratio / (Decimal::ONE + price_ratio) - Decimal::ONE;

    Ok(il)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_decimal_sqrt() {
        let sqrt_4 = decimal_sqrt(dec!(4)).unwrap();
        assert!((sqrt_4 - dec!(2)).abs() < dec!(0.0000001));

        let sqrt_2 = decimal_sqrt(dec!(2)).unwrap();
        assert!((sqrt_2 - dec!(1.41421356)).abs() < dec!(0.0001));

        assert_eq!(decimal_sqrt(dec!(0)).unwrap(), dec!(0));
        assert_eq!(decimal_sqrt(dec!(1)).unwrap(), dec!(1));
    }

    #[test]
    fn test_decimal_sqrt_negative() {
        assert!(decimal_sqrt(dec!(-1)).is_err());
    }

    #[test]
    fn test_validate_price_range() {
        assert!(validate_price_range(dec!(100), dec!(200)).is_ok());
        assert!(validate_price_range(dec!(200), dec!(100)).is_err());
        assert!(validate_price_range(dec!(100), dec!(100)).is_err());
        assert!(validate_price_range(dec!(-100), dec!(200)).is_err());
        assert!(validate_price_range(dec!(100), dec!(-200)).is_err());
    }

    #[test]
    fn test_is_in_range() {
        assert!(is_in_range(dec!(150), dec!(100), dec!(200)));
        assert!(is_in_range(dec!(100), dec!(100), dec!(200)));
        assert!(is_in_range(dec!(200), dec!(100), dec!(200)));
        assert!(!is_in_range(dec!(50), dec!(100), dec!(200)));
        assert!(!is_in_range(dec!(250), dec!(100), dec!(200)));
    }

    #[test]
    fn test_calculate_amounts_below_range() {
        // Price below range: should be all token0
        let (token0, token1) = calculate_amounts_from_liquidity(
            dec!(1000),
            dec!(50),   // current price below range
            dec!(100),  // lower
            dec!(200),  // upper
        )
        .unwrap();

        assert!(token0 > Decimal::ZERO);
        assert_eq!(token1, Decimal::ZERO);
    }

    #[test]
    fn test_calculate_amounts_above_range() {
        // Price above range: should be all token1
        let (token0, token1) = calculate_amounts_from_liquidity(
            dec!(1000),
            dec!(300),  // current price above range
            dec!(100),  // lower
            dec!(200),  // upper
        )
        .unwrap();

        assert_eq!(token0, Decimal::ZERO);
        assert!(token1 > Decimal::ZERO);
    }

    #[test]
    fn test_calculate_amounts_in_range() {
        // Price in range: should have both tokens
        let (token0, token1) = calculate_amounts_from_liquidity(
            dec!(1000),
            dec!(150),  // current price in range
            dec!(100),  // lower
            dec!(200),  // upper
        )
        .unwrap();

        assert!(token0 > Decimal::ZERO);
        assert!(token1 > Decimal::ZERO);
    }

    #[test]
    fn test_create_position() {
        let position = create_position(
            dec!(10),   // token0
            dec!(1500), // token1
            dec!(150),  // current price
            dec!(100),  // lower
            dec!(200),  // upper
        )
        .unwrap();

        assert_eq!(position.token0_deposited, dec!(10));
        assert_eq!(position.token1_deposited, dec!(1500));
        assert_eq!(position.entry_price, dec!(150));
        assert!(position.liquidity > Decimal::ZERO);
    }

    #[test]
    fn test_il_no_price_change() {
        // When price doesn't change, LP value should equal HODL value
        // First calculate balanced amounts for a given liquidity and price
        let current_price = dec!(150);
        let price_lower = dec!(100);
        let price_upper = dec!(200);
        let liquidity = dec!(1000);

        // Get the correct amounts for this liquidity at this price
        let (token0, token1) = calculate_amounts_from_liquidity(
            liquidity,
            current_price,
            price_lower,
            price_upper,
        )
        .unwrap();

        // Create position with these balanced amounts
        let position = ConcentratedPosition {
            price_lower,
            price_upper,
            token0_deposited: token0,
            token1_deposited: token1,
            entry_price: current_price,
            liquidity,
        };

        let result = calculate_impermanent_loss(&position, current_price).unwrap();

        // At same price with balanced deposits, IL should be essentially zero
        assert!(result.in_range);
        assert!(result.il_ratio.abs() < dec!(0.001), "IL ratio too large: {}", result.il_ratio);
    }

    #[test]
    fn test_il_price_increase_in_range() {
        let position = create_position(
            dec!(10),
            dec!(1500),
            dec!(150),
            dec!(100),
            dec!(200),
        )
        .unwrap();

        // Price increases but stays in range
        let result = calculate_impermanent_loss(&position, dec!(180)).unwrap();

        // IL should be negative (loss compared to HODL)
        assert!(result.il_ratio < Decimal::ZERO);
        assert!(result.in_range);
        assert!(result.lp_value > Decimal::ZERO);
        assert!(result.hodl_value > Decimal::ZERO);
    }

    #[test]
    fn test_il_price_out_of_range_above() {
        let position = create_position(
            dec!(10),
            dec!(1500),
            dec!(150),
            dec!(100),
            dec!(200),
        )
        .unwrap();

        // Price goes above range
        let result = calculate_impermanent_loss(&position, dec!(300)).unwrap();

        assert!(!result.in_range);
        // Position should be all token1 now
        assert_eq!(result.current_token0, Decimal::ZERO);
        assert!(result.current_token1 > Decimal::ZERO);
    }

    #[test]
    fn test_il_price_out_of_range_below() {
        let position = create_position(
            dec!(10),
            dec!(1500),
            dec!(150),
            dec!(100),
            dec!(200),
        )
        .unwrap();

        // Price goes below range
        let result = calculate_impermanent_loss(&position, dec!(50)).unwrap();

        assert!(!result.in_range);
        // Position should be all token0 now
        assert!(result.current_token0 > Decimal::ZERO);
        assert_eq!(result.current_token1, Decimal::ZERO);
    }

    #[test]
    fn test_v2_il_no_change() {
        let il = calculate_v2_impermanent_loss(dec!(100), dec!(100)).unwrap();
        assert!(il.abs() < dec!(0.0001));
    }

    #[test]
    fn test_v2_il_2x_price() {
        // At 2x price, IL should be about -5.72%
        let il = calculate_v2_impermanent_loss(dec!(100), dec!(200)).unwrap();
        assert!(il < dec!(-0.05));
        assert!(il > dec!(-0.06));
    }

    #[test]
    fn test_v2_il_symmetric() {
        // IL should be same magnitude for 2x and 0.5x price changes
        let il_up = calculate_v2_impermanent_loss(dec!(100), dec!(200)).unwrap();
        let il_down = calculate_v2_impermanent_loss(dec!(100), dec!(50)).unwrap();

        // Both should be negative and approximately equal
        assert!((il_up - il_down).abs() < dec!(0.0001));
    }

    #[test]
    fn test_hodl_value() {
        let hodl = calculate_hodl_value(dec!(10), dec!(1500), dec!(200));
        // 10 * 200 + 1500 = 3500
        assert_eq!(hodl, dec!(3500));
    }

    #[test]
    fn test_invalid_liquidity() {
        assert!(calculate_amounts_from_liquidity(
            dec!(0),
            dec!(150),
            dec!(100),
            dec!(200),
        )
        .is_err());

        assert!(calculate_amounts_from_liquidity(
            dec!(-100),
            dec!(150),
            dec!(100),
            dec!(200),
        )
        .is_err());
    }

    #[test]
    fn test_position_value_consistency() {
        // Create a position and verify round-trip consistency
        // When we calculate liquidity from amounts and then calculate amounts back,
        // we should get consistent values (though not necessarily the original amounts)
        let current_price = dec!(150);
        let price_lower = dec!(100);
        let price_upper = dec!(200);

        // Start with a liquidity value and calculate amounts
        let liquidity = dec!(1000);
        let (token0, token1) = calculate_amounts_from_liquidity(
            liquidity,
            current_price,
            price_lower,
            price_upper,
        )
        .unwrap();

        // Now calculate liquidity back from those amounts
        let calculated_liquidity = calculate_liquidity(
            token0,
            token1,
            current_price,
            price_lower,
            price_upper,
        )
        .unwrap();

        // The liquidity should match closely
        let diff = (calculated_liquidity - liquidity).abs();
        let relative_diff = diff / liquidity;
        assert!(relative_diff < dec!(0.01), "Liquidity mismatch: {} vs {}", liquidity, calculated_liquidity);
    }
}
