//! Protocol-agnostic types for LP position management.
//!
//! These types are designed to work with both Orca Whirlpools and Raydium CLMM
//! (and potentially other concentrated liquidity protocols in the future).

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Supported liquidity protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// Orca Whirlpools (Solana).
    Orca,
    /// Raydium CLMM (Solana).
    Raydium,
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Protocol::Orca => write!(f, "Orca"),
            Protocol::Raydium => write!(f, "Raydium"),
        }
    }
}

/// Status of an LP position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionStatus {
    /// Position is active and earning fees.
    Active,
    /// Position is out of range (price moved outside bounds).
    OutOfRange,
    /// Position has been closed.
    Closed,
    /// Position is being rebalanced.
    Rebalancing,
    /// Position is pending creation.
    Pending,
}

impl PositionStatus {
    /// Returns true if the position is currently active (in range or out of range).
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Active | Self::OutOfRange | Self::Rebalancing)
    }
}

/// Information about a liquidity pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolInfo {
    /// On-chain address of the pool.
    pub address: String,
    /// Protocol this pool belongs to.
    pub protocol: Protocol,
    /// Token A mint address.
    pub token_a_mint: String,
    /// Token B mint address.
    pub token_b_mint: String,
    /// Token A symbol (e.g., "SOL").
    pub token_a_symbol: String,
    /// Token B symbol (e.g., "USDC").
    pub token_b_symbol: String,
    /// Token A decimals.
    pub token_a_decimals: u8,
    /// Token B decimals.
    pub token_b_decimals: u8,
    /// Current price of token A in terms of token B.
    pub current_price: Decimal,
    /// Current tick (for concentrated liquidity).
    pub current_tick: i32,
    /// Tick spacing for this pool (determined by fee tier).
    pub tick_spacing: i32,
    /// Fee tier in basis points (e.g., 30 = 0.3%).
    pub fee_rate_bps: u32,
    /// Total value locked in the pool (in USD).
    pub tvl_usd: Option<Decimal>,
    /// 24h trading volume (in USD).
    pub volume_24h_usd: Option<Decimal>,
    /// Timestamp when this info was fetched.
    pub fetched_at: DateTime<Utc>,
}

impl PoolInfo {
    /// Returns the trading pair as a string (e.g., "SOL/USDC").
    pub fn pair_name(&self) -> String {
        format!("{}/{}", self.token_a_symbol, self.token_b_symbol)
    }

    /// Returns the fee rate as a decimal (e.g., 0.003 for 0.3%).
    pub fn fee_rate(&self) -> Decimal {
        Decimal::new(self.fee_rate_bps as i64, 4)
    }
}

/// Represents a concentrated liquidity position.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LPPosition {
    /// Unique identifier for this position (on-chain address or NFT mint).
    pub id: String,
    /// Protocol this position is on.
    pub protocol: Protocol,
    /// Pool address this position is in.
    pub pool_address: String,
    /// Owner wallet address.
    pub owner: String,
    /// Current status of the position.
    pub status: PositionStatus,
    /// Lower tick bound of the position.
    pub tick_lower: i32,
    /// Upper tick bound of the position.
    pub tick_upper: i32,
    /// Lower price bound (derived from tick_lower).
    pub price_lower: Decimal,
    /// Upper price bound (derived from tick_upper).
    pub price_upper: Decimal,
    /// Virtual liquidity of the position.
    pub liquidity: Decimal,
    /// Current amount of token A in the position.
    pub token_a_amount: Decimal,
    /// Current amount of token B in the position.
    pub token_b_amount: Decimal,
    /// Unclaimed fees in token A.
    pub fees_a_unclaimed: Decimal,
    /// Unclaimed fees in token B.
    pub fees_b_unclaimed: Decimal,
    /// Total fees earned in token A (including claimed).
    pub fees_a_total: Decimal,
    /// Total fees earned in token B (including claimed).
    pub fees_b_total: Decimal,
    /// Token A amount at position creation.
    pub token_a_deposited: Decimal,
    /// Token B amount at position creation.
    pub token_b_deposited: Decimal,
    /// Price at position creation.
    pub entry_price: Decimal,
    /// Timestamp when position was created.
    pub created_at: DateTime<Utc>,
    /// Timestamp of last update.
    pub updated_at: DateTime<Utc>,
}

impl LPPosition {
    /// Check if the position is currently in range.
    pub fn is_in_range(&self, current_tick: i32) -> bool {
        current_tick >= self.tick_lower && current_tick <= self.tick_upper
    }

    /// Calculate the current value of the position in token B terms.
    pub fn value_in_token_b(&self, current_price: Decimal) -> Decimal {
        self.token_a_amount * current_price + self.token_b_amount
    }

    /// Calculate the total unclaimed fees value in token B terms.
    pub fn unclaimed_fees_value(&self, current_price: Decimal) -> Decimal {
        self.fees_a_unclaimed * current_price + self.fees_b_unclaimed
    }

    /// Calculate the HODL value (what the initial deposit would be worth if held).
    pub fn hodl_value(&self, current_price: Decimal) -> Decimal {
        self.token_a_deposited * current_price + self.token_b_deposited
    }

    /// Calculate the price range width as a percentage.
    pub fn range_width_pct(&self) -> Decimal {
        if self.price_lower.is_zero() {
            return Decimal::ZERO;
        }
        (self.price_upper - self.price_lower) / self.price_lower * Decimal::ONE_HUNDRED
    }
}

/// Impermanent loss metrics for a position.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ILMetrics {
    /// Position ID this metric is for.
    pub position_id: String,
    /// Current price used for calculation.
    pub current_price: Decimal,
    /// Impermanent loss ratio (negative = loss, e.g., -0.05 = 5% loss).
    pub il_ratio: Decimal,
    /// Impermanent loss in absolute terms (LP value - HODL value).
    pub il_absolute: Decimal,
    /// Current LP position value (in token B terms).
    pub lp_value: Decimal,
    /// HODL value (what tokens would be worth if just held).
    pub hodl_value: Decimal,
    /// Total fees earned (in token B terms).
    pub fees_earned: Decimal,
    /// Net P&L (LP value + fees - HODL value).
    pub net_pnl: Decimal,
    /// Net P&L as a percentage of initial investment.
    pub net_pnl_pct: Decimal,
    /// Whether the position is currently in range.
    pub in_range: bool,
    /// Timestamp when metrics were calculated.
    pub calculated_at: DateTime<Utc>,
}

impl ILMetrics {
    /// Calculate metrics for a position at the current price.
    pub fn calculate(position: &LPPosition, current_price: Decimal, in_range: bool) -> Self {
        let lp_value = position.value_in_token_b(current_price);
        let hodl_value = position.hodl_value(current_price);
        let fees_earned = position.fees_a_total * current_price + position.fees_b_total;

        let il_absolute = lp_value - hodl_value;
        let il_ratio = if hodl_value.is_zero() {
            Decimal::ZERO
        } else {
            il_absolute / hodl_value
        };

        let net_pnl = lp_value + fees_earned - hodl_value;
        let initial_value =
            position.token_a_deposited * position.entry_price + position.token_b_deposited;
        let net_pnl_pct = if initial_value.is_zero() {
            Decimal::ZERO
        } else {
            net_pnl / initial_value * Decimal::ONE_HUNDRED
        };

        Self {
            position_id: position.id.clone(),
            current_price,
            il_ratio,
            il_absolute,
            lp_value,
            hodl_value,
            fees_earned,
            net_pnl,
            net_pnl_pct,
            in_range,
            calculated_at: Utc::now(),
        }
    }

    /// Returns true if the position is profitable (net P&L > 0).
    pub fn is_profitable(&self) -> bool {
        self.net_pnl > Decimal::ZERO
    }

    /// Returns true if fees have offset the impermanent loss.
    pub fn fees_offset_il(&self) -> bool {
        self.fees_earned >= self.il_absolute.abs()
    }
}

/// Summary of all LP positions for a wallet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortfolioSummary {
    /// Total value of all positions (in USD).
    pub total_value_usd: Decimal,
    /// Total unclaimed fees (in USD).
    pub total_unclaimed_fees_usd: Decimal,
    /// Total impermanent loss (in USD).
    pub total_il_usd: Decimal,
    /// Total net P&L (in USD).
    pub total_net_pnl_usd: Decimal,
    /// Number of active positions.
    pub active_positions: u32,
    /// Number of out-of-range positions.
    pub out_of_range_positions: u32,
    /// Timestamp when summary was calculated.
    pub calculated_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_protocol_display() {
        assert_eq!(Protocol::Orca.to_string(), "Orca");
        assert_eq!(Protocol::Raydium.to_string(), "Raydium");
    }

    #[test]
    fn test_position_status_is_open() {
        assert!(PositionStatus::Active.is_open());
        assert!(PositionStatus::OutOfRange.is_open());
        assert!(PositionStatus::Rebalancing.is_open());
        assert!(!PositionStatus::Closed.is_open());
        assert!(!PositionStatus::Pending.is_open());
    }

    #[test]
    fn test_pool_info_pair_name() {
        let pool = PoolInfo {
            address: "pool123".into(),
            protocol: Protocol::Orca,
            token_a_mint: "So11111111111111111111111111111111111111112".into(),
            token_b_mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".into(),
            token_a_symbol: "SOL".into(),
            token_b_symbol: "USDC".into(),
            token_a_decimals: 9,
            token_b_decimals: 6,
            current_price: dec!(150),
            current_tick: 0,
            tick_spacing: 64,
            fee_rate_bps: 30,
            tvl_usd: Some(dec!(1000000)),
            volume_24h_usd: Some(dec!(500000)),
            fetched_at: Utc::now(),
        };

        assert_eq!(pool.pair_name(), "SOL/USDC");
        assert_eq!(pool.fee_rate(), dec!(0.003));
    }

    #[test]
    fn test_lp_position_is_in_range() {
        let position = make_test_position();

        assert!(position.is_in_range(0));
        assert!(position.is_in_range(-1000));
        assert!(position.is_in_range(1000));
        assert!(!position.is_in_range(-1001));
        assert!(!position.is_in_range(1001));
    }

    #[test]
    fn test_lp_position_value_calculations() {
        let position = make_test_position();
        let current_price = dec!(150);

        // value = 10 * 150 + 1500 = 3000
        assert_eq!(position.value_in_token_b(current_price), dec!(3000));

        // unclaimed fees = 0.5 * 150 + 75 = 150
        assert_eq!(position.unclaimed_fees_value(current_price), dec!(150));

        // hodl = 10 * 150 + 1500 = 3000
        assert_eq!(position.hodl_value(current_price), dec!(3000));
    }

    #[test]
    fn test_il_metrics_calculation() {
        let position = make_test_position();
        let current_price = dec!(180); // Price increased

        let metrics = ILMetrics::calculate(&position, current_price, true);

        assert_eq!(metrics.position_id, "pos123");
        assert_eq!(metrics.current_price, dec!(180));
        assert!(metrics.in_range);
        // LP value = 10 * 180 + 1500 = 3300
        assert_eq!(metrics.lp_value, dec!(3300));
        // HODL value = 10 * 180 + 1500 = 3300
        assert_eq!(metrics.hodl_value, dec!(3300));
        // Fees = 1 * 180 + 150 = 330
        assert_eq!(metrics.fees_earned, dec!(330));
    }

    #[test]
    fn test_il_metrics_profitability() {
        let mut metrics = ILMetrics {
            position_id: "pos123".into(),
            current_price: dec!(150),
            il_ratio: dec!(-0.05),
            il_absolute: dec!(-100),
            lp_value: dec!(1900),
            hodl_value: dec!(2000),
            fees_earned: dec!(150),
            net_pnl: dec!(50),
            net_pnl_pct: dec!(2.5),
            in_range: true,
            calculated_at: Utc::now(),
        };

        assert!(metrics.is_profitable());
        assert!(metrics.fees_offset_il());

        metrics.net_pnl = dec!(-50);
        metrics.fees_earned = dec!(50);
        assert!(!metrics.is_profitable());
        assert!(!metrics.fees_offset_il());
    }

    fn make_test_position() -> LPPosition {
        LPPosition {
            id: "pos123".into(),
            protocol: Protocol::Orca,
            pool_address: "pool123".into(),
            owner: "wallet123".into(),
            status: PositionStatus::Active,
            tick_lower: -1000,
            tick_upper: 1000,
            price_lower: dec!(100),
            price_upper: dec!(200),
            liquidity: dec!(1000),
            token_a_amount: dec!(10),
            token_b_amount: dec!(1500),
            fees_a_unclaimed: dec!(0.5),
            fees_b_unclaimed: dec!(75),
            fees_a_total: dec!(1),
            fees_b_total: dec!(150),
            token_a_deposited: dec!(10),
            token_b_deposited: dec!(1500),
            entry_price: dec!(150),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }
}
