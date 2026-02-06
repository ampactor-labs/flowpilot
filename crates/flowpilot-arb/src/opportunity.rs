use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::path::{ArbPath, PathHop};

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

/// Represents a multi-hop arbitrage opportunity (3+ legs).
///
/// Multi-hop arbitrage finds profitable cycles through multiple tokens,
/// e.g., SOL -> USDC -> BONK -> SOL, exploiting price inefficiencies
/// across different pools and DEXs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiHopOpportunity {
    /// Unique identifier for this opportunity.
    pub id: String,
    /// The starting/ending token mint for the cycle.
    pub start_token: String,
    /// Ordered list of hops in the arbitrage cycle.
    pub hops: Vec<HopLeg>,
    /// Number of legs in the cycle.
    pub num_hops: usize,
    /// Multiplicative return of the full cycle (> 1.0 = profitable).
    pub cycle_return: Decimal,
    /// Profit in basis points.
    pub profit_bps: Decimal,
    /// Amount to trade in the starting token.
    pub amount_in: Decimal,
    /// Expected output after completing the full cycle.
    pub expected_out: Decimal,
    /// Estimated profit in starting token units.
    pub estimated_profit: Decimal,
    /// When this opportunity was detected.
    pub timestamp: DateTime<Utc>,
}

/// A single leg/hop in a multi-hop arbitrage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HopLeg {
    /// Token being sold in this leg.
    pub from_token: String,
    /// Token being bought in this leg.
    pub to_token: String,
    /// Price for this swap (output/input ratio).
    pub price: Decimal,
    /// DEX where this swap occurs.
    pub dex: String,
    /// Pool address for this swap.
    pub pool_id: String,
}

impl From<PathHop> for HopLeg {
    fn from(hop: PathHop) -> Self {
        Self {
            from_token: hop.from_token,
            to_token: hop.to_token,
            price: hop.price,
            dex: hop.dex,
            pool_id: hop.pool_id,
        }
    }
}

impl MultiHopOpportunity {
    /// Create a new multi-hop opportunity from an ArbPath.
    pub fn from_arb_path(path: ArbPath, amount_in: Decimal, scan_id: u64) -> Self {
        let num_hops = path.hops.len();
        let start_token = path
            .hops
            .first()
            .map(|h| h.from_token.clone())
            .unwrap_or_default();
        let profit_bps = path.profit_bps();
        let expected_out = amount_in * path.cycle_return;
        let estimated_profit = expected_out - amount_in;

        let hops: Vec<HopLeg> = path.hops.into_iter().map(HopLeg::from).collect();

        Self {
            id: format!("mhop-{}-{}", scan_id, num_hops),
            start_token,
            hops,
            num_hops,
            cycle_return: path.cycle_return,
            profit_bps,
            amount_in,
            expected_out,
            estimated_profit,
            timestamp: Utc::now(),
        }
    }

    /// Check if this opportunity is profitable after accounting for costs.
    pub fn is_profitable(&self, costs: &MultiHopCostParams) -> bool {
        self.net_profit(costs) > Decimal::ZERO
    }

    /// Calculate net profit after all costs.
    pub fn net_profit(&self, costs: &MultiHopCostParams) -> Decimal {
        let gross = self.expected_out - self.amount_in;

        // Swap fee for each hop
        let swap_fees =
            self.amount_in * costs.swap_fee_bps / dec!(10000) * Decimal::from(self.num_hops as u32);

        // Base tx fee + Jito tip, converted to token units
        let lamport_costs = costs.base_tx_fee_lamports + costs.jito_tip_lamports;
        let sol_cost = Decimal::from(lamport_costs) / dec!(1_000_000_000);
        let tx_cost = sol_cost * costs.sol_price;

        // Slippage compounds across hops
        // Calculate (1 - slippage_bps/10000)^num_hops manually since Decimal doesn't have powi
        let single_hop_factor = Decimal::ONE - costs.slippage_bps / dec!(10000);
        let mut slippage_factor = Decimal::ONE;
        for _ in 0..self.num_hops {
            slippage_factor *= single_hop_factor;
        }
        let slippage_loss = self.expected_out * (Decimal::ONE - slippage_factor);

        gross - swap_fees - tx_cost - slippage_loss
    }

    /// Get the list of all tokens involved in this cycle.
    pub fn tokens(&self) -> Vec<&str> {
        self.hops.iter().map(|h| h.from_token.as_str()).collect()
    }

    /// Get the list of all DEXs used in this cycle.
    pub fn dexes(&self) -> Vec<&str> {
        self.hops.iter().map(|h| h.dex.as_str()).collect()
    }
}

/// Cost parameters for multi-hop profitability analysis.
pub struct MultiHopCostParams {
    /// DEX swap fee in basis points (per hop).
    pub swap_fee_bps: Decimal,
    /// Solana base transaction fee in lamports.
    pub base_tx_fee_lamports: u64,
    /// Jito tip in lamports.
    pub jito_tip_lamports: u64,
    /// Estimated slippage per hop in basis points.
    pub slippage_bps: Decimal,
    /// Current price of the starting token in USD (for cost conversion).
    pub sol_price: Decimal,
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
    use crate::path::PathHop;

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

    fn default_multi_hop_costs() -> MultiHopCostParams {
        MultiHopCostParams {
            swap_fee_bps: dec!(25),
            base_tx_fee_lamports: 5000,
            jito_tip_lamports: 10_000,
            slippage_bps: dec!(10),
            sol_price: dec!(100),
        }
    }

    fn sample_multi_hop_opportunity() -> MultiHopOpportunity {
        MultiHopOpportunity {
            id: "mhop-1-3".into(),
            start_token: "SOL".into(),
            hops: vec![
                HopLeg {
                    from_token: "SOL".into(),
                    to_token: "USDC".into(),
                    price: dec!(100),
                    dex: "Jupiter".into(),
                    pool_id: "pool1".into(),
                },
                HopLeg {
                    from_token: "USDC".into(),
                    to_token: "BONK".into(),
                    price: dec!(1000000),
                    dex: "Raydium".into(),
                    pool_id: "pool2".into(),
                },
                HopLeg {
                    from_token: "BONK".into(),
                    to_token: "SOL".into(),
                    price: dec!(0.0000000105),
                    dex: "Orca".into(),
                    pool_id: "pool3".into(),
                },
            ],
            num_hops: 3,
            cycle_return: dec!(1.05),
            profit_bps: dec!(500),
            amount_in: dec!(1.0),
            expected_out: dec!(1.05),
            estimated_profit: dec!(0.05),
            timestamp: Utc::now(),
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

    #[test]
    fn test_multi_hop_opportunity_from_arb_path() {
        let path = ArbPath {
            hops: vec![
                PathHop {
                    from_token: "A".into(),
                    to_token: "B".into(),
                    price: dec!(2.0),
                    dex: "dex1".into(),
                    pool_id: "pool1".into(),
                },
                PathHop {
                    from_token: "B".into(),
                    to_token: "C".into(),
                    price: dec!(0.6),
                    dex: "dex2".into(),
                    pool_id: "pool2".into(),
                },
                PathHop {
                    from_token: "C".into(),
                    to_token: "A".into(),
                    price: dec!(0.9),
                    dex: "dex3".into(),
                    pool_id: "pool3".into(),
                },
            ],
            cycle_return: dec!(1.08), // 2.0 * 0.6 * 0.9 = 1.08
        };

        let opp = MultiHopOpportunity::from_arb_path(path, dec!(10.0), 42);
        assert_eq!(opp.num_hops, 3);
        assert_eq!(opp.start_token, "A");
        assert_eq!(opp.cycle_return, dec!(1.08));
        assert_eq!(opp.expected_out, dec!(10.8));
        assert_eq!(opp.estimated_profit, dec!(0.8));
        assert!(opp.id.contains("mhop"));
    }

    #[test]
    fn test_multi_hop_tokens() {
        let opp = sample_multi_hop_opportunity();
        let tokens = opp.tokens();
        assert_eq!(tokens, vec!["SOL", "USDC", "BONK"]);
    }

    #[test]
    fn test_multi_hop_dexes() {
        let opp = sample_multi_hop_opportunity();
        let dexes = opp.dexes();
        assert_eq!(dexes, vec!["Jupiter", "Raydium", "Orca"]);
    }

    #[test]
    fn test_multi_hop_is_profitable() {
        let opp = sample_multi_hop_opportunity();
        let costs = default_multi_hop_costs();
        // With 5% gross profit and 3 hops, should still be profitable
        assert!(opp.is_profitable(&costs));
    }

    #[test]
    fn test_multi_hop_net_profit() {
        let mut opp = sample_multi_hop_opportunity();
        opp.cycle_return = dec!(1.001); // Only 0.1% return
        opp.expected_out = dec!(1.001);
        opp.estimated_profit = dec!(0.001);

        let costs = default_multi_hop_costs();
        // Should not be profitable with such small margin
        assert!(!opp.is_profitable(&costs));
    }

    #[test]
    fn test_hop_leg_from_path_hop() {
        let path_hop = PathHop {
            from_token: "SOL".into(),
            to_token: "USDC".into(),
            price: dec!(100),
            dex: "Jupiter".into(),
            pool_id: "pool123".into(),
        };

        let hop_leg: HopLeg = path_hop.into();
        assert_eq!(hop_leg.from_token, "SOL");
        assert_eq!(hop_leg.to_token, "USDC");
        assert_eq!(hop_leg.price, dec!(100));
        assert_eq!(hop_leg.dex, "Jupiter");
        assert_eq!(hop_leg.pool_id, "pool123");
    }
}
