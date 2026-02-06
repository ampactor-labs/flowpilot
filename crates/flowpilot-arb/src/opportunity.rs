use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Represents a detected arbitrage opportunity across DEX sources.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbOpportunity {
    pub id: String,
    pub input_mint: String,
    pub output_mint: String,
    pub buy_dex: DexName,
    pub sell_dex: DexName,
    pub buy_price: Decimal,
    pub sell_price: Decimal,
    pub amount_in: Decimal,
    pub expected_out: Decimal,
    pub spread_bps: Decimal,
    pub estimated_profit: Decimal,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DexName {
    Jupiter,
    Raydium,
    Orca,
}

impl std::fmt::Display for DexName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DexName::Jupiter => write!(f, "Jupiter"),
            DexName::Raydium => write!(f, "Raydium"),
            DexName::Orca => write!(f, "Orca"),
        }
    }
}

/// Fee and cost parameters for profitability analysis.
pub struct CostParams {
    /// DEX swap fee in basis points (typically 25-30 bps per leg).
    pub swap_fee_bps: Decimal,
    /// Solana base transaction fee in lamports (5000).
    pub base_tx_fee_lamports: u64,
    /// Jito tip in lamports.
    pub jito_tip_lamports: u64,
    /// Estimated slippage in basis points.
    pub slippage_bps: Decimal,
    /// Current SOL price in the quote token (for converting lamport costs).
    pub sol_price: Decimal,
}

impl ArbOpportunity {
    /// Check if this opportunity is profitable after accounting for all costs.
    pub fn is_profitable(&self, costs: &CostParams) -> bool {
        self.net_profit(costs) > Decimal::ZERO
    }

    /// Calculate the net profit after fees and costs.
    pub fn net_profit(&self, costs: &CostParams) -> Decimal {
        let gross = self.expected_out - self.amount_in;

        // Two swap legs, each with swap fee
        let swap_fees = self.amount_in * costs.swap_fee_bps / dec!(10000) * dec!(2);

        // Solana base tx fee + Jito tip, converted from lamports to quote token
        let lamport_costs = costs.base_tx_fee_lamports + costs.jito_tip_lamports;
        let sol_cost = Decimal::from(lamport_costs) / dec!(1_000_000_000);
        let tx_cost = sol_cost * costs.sol_price;

        // Slippage estimate
        let slippage = self.amount_in * costs.slippage_bps / dec!(10000);

        gross - swap_fees - tx_cost - slippage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_opportunity() -> ArbOpportunity {
        ArbOpportunity {
            id: "test-1".into(),
            input_mint: "SOL".into(),
            output_mint: "USDC".into(),
            buy_dex: DexName::Raydium,
            sell_dex: DexName::Jupiter,
            buy_price: dec!(100.00),
            sell_price: dec!(100.50),
            amount_in: dec!(1.0),
            expected_out: dec!(1.005),
            spread_bps: dec!(50),
            estimated_profit: dec!(0.005),
            timestamp: Utc::now(),
        }
    }

    fn default_costs() -> CostParams {
        CostParams {
            swap_fee_bps: dec!(25),
            base_tx_fee_lamports: 5000,
            jito_tip_lamports: 10_000,
            slippage_bps: dec!(10),
            sol_price: dec!(100),
        }
    }

    #[test]
    fn test_net_profit_calculation() {
        let opp = sample_opportunity();
        let costs = default_costs();
        let profit = opp.net_profit(&costs);
        // gross = 1.005 - 1.0 = 0.005
        // swap_fees = 1.0 * 25/10000 * 2 = 0.005
        // tx_cost = (5000 + 10000) / 1_000_000_000 * 100 = 0.0015
        // slippage = 1.0 * 10/10000 = 0.001
        // net = 0.005 - 0.005 - 0.0015 - 0.001 = -0.0025
        assert!(profit < Decimal::ZERO);
    }

    #[test]
    fn test_is_profitable_wide_spread() {
        let mut opp = sample_opportunity();
        opp.expected_out = dec!(1.05); // 5% spread
        opp.spread_bps = dec!(500);
        let costs = default_costs();
        assert!(opp.is_profitable(&costs));
    }

    #[test]
    fn test_is_profitable_narrow_spread() {
        let opp = sample_opportunity();
        let costs = default_costs();
        assert!(!opp.is_profitable(&costs));
    }

    #[test]
    fn test_dex_name_display() {
        assert_eq!(DexName::Jupiter.to_string(), "Jupiter");
        assert_eq!(DexName::Raydium.to_string(), "Raydium");
        assert_eq!(DexName::Orca.to_string(), "Orca");
    }

    #[test]
    fn test_net_profit_zero_costs() {
        let opp = sample_opportunity();
        let costs = CostParams {
            swap_fee_bps: Decimal::ZERO,
            base_tx_fee_lamports: 0,
            jito_tip_lamports: 0,
            slippage_bps: Decimal::ZERO,
            sol_price: dec!(100),
        };
        let profit = opp.net_profit(&costs);
        assert_eq!(profit, dec!(0.005));
    }
}
