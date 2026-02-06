use rust_decimal::Decimal;
use std::collections::HashMap;

/// A simulated swap quote from a mock DEX.
#[derive(Debug, Clone)]
pub struct MockSwapQuote {
    pub input_mint: String,
    pub output_mint: String,
    pub input_amount: Decimal,
    pub output_amount: Decimal,
    pub price_impact_bps: Decimal,
    pub fee: Decimal,
}

/// Mock Solana chain for arb testing.
///
/// Provides simulated swap quotes with configurable spreads
/// and price impacts. No real chain interaction.
pub struct FakeChain {
    /// Base prices for token pairs (input_mint:output_mint -> price).
    prices: HashMap<String, Decimal>,
    /// Configurable spread between buy/sell in basis points per DEX.
    dex_spreads: HashMap<String, Decimal>,
    /// Simulated price impact per unit of size (bps per SOL).
    price_impact_per_sol: Decimal,
    /// Simulated balances.
    balances: HashMap<String, Decimal>,
}

impl FakeChain {
    pub fn new() -> Self {
        Self {
            prices: HashMap::new(),
            dex_spreads: HashMap::new(),
            price_impact_per_sol: Decimal::new(10, 0), // 10 bps per SOL
            balances: HashMap::new(),
        }
    }

    /// Set the base price for a token pair.
    pub fn set_price(&mut self, input_mint: &str, output_mint: &str, price: Decimal) {
        let key = format!("{input_mint}:{output_mint}");
        self.prices.insert(key, price);
    }

    /// Set the spread for a specific DEX in basis points.
    pub fn set_dex_spread(&mut self, dex: &str, spread_bps: Decimal) {
        self.dex_spreads.insert(dex.to_string(), spread_bps);
    }

    /// Set a simulated token balance.
    pub fn set_balance(&mut self, mint: &str, amount: Decimal) {
        self.balances.insert(mint.to_string(), amount);
    }

    /// Get a simulated token balance.
    pub fn get_balance(&self, mint: &str) -> Decimal {
        self.balances.get(mint).copied().unwrap_or(Decimal::ZERO)
    }

    /// Get a simulated swap quote from a specific DEX.
    pub fn get_swap_quote(
        &self,
        dex: &str,
        input_mint: &str,
        output_mint: &str,
        input_amount: Decimal,
    ) -> Option<MockSwapQuote> {
        let key = format!("{input_mint}:{output_mint}");
        let base_price = self.prices.get(&key).copied()?;

        let spread_bps = self
            .dex_spreads
            .get(dex)
            .copied()
            .unwrap_or(Decimal::new(30, 0)); // default 30 bps

        // Apply spread
        let spread_factor = Decimal::ONE - spread_bps / Decimal::from(10_000);
        let effective_price = base_price * spread_factor;

        // Compute price impact based on trade size
        let impact_bps = self.price_impact_per_sol * input_amount;
        let impact_factor = Decimal::ONE - impact_bps / Decimal::from(10_000);

        let output_amount = input_amount * effective_price * impact_factor;

        // Fee is embedded in the spread, but we report it separately
        let fee = input_amount * spread_bps / Decimal::from(10_000);

        Some(MockSwapQuote {
            input_mint: input_mint.to_string(),
            output_mint: output_mint.to_string(),
            input_amount,
            output_amount,
            price_impact_bps: impact_bps,
            fee,
        })
    }

    /// Execute a simulated swap: debit input, credit output.
    pub fn execute_swap(&mut self, quote: &MockSwapQuote) -> bool {
        let current = self.get_balance(&quote.input_mint);
        if current < quote.input_amount {
            return false;
        }

        *self
            .balances
            .entry(quote.input_mint.clone())
            .or_insert(Decimal::ZERO) -= quote.input_amount;
        *self
            .balances
            .entry(quote.output_mint.clone())
            .or_insert(Decimal::ZERO) += quote.output_amount;

        true
    }
}

impl Default for FakeChain {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_set_and_get_price() {
        let mut chain = FakeChain::new();
        chain.set_price("SOL", "USDC", dec!(100));

        let quote = chain
            .get_swap_quote("jupiter", "SOL", "USDC", dec!(1))
            .unwrap();
        // Should be close to 100 minus spread and impact
        assert!(quote.output_amount > dec!(99));
        assert!(quote.output_amount < dec!(100));
    }

    #[test]
    fn test_no_price_returns_none() {
        let chain = FakeChain::new();
        assert!(
            chain
                .get_swap_quote("jupiter", "SOL", "USDC", dec!(1))
                .is_none()
        );
    }

    #[test]
    fn test_custom_spread() {
        let mut chain = FakeChain::new();
        chain.set_price("SOL", "USDC", dec!(100));
        chain.set_dex_spread("raydium", dec!(50)); // 50 bps spread

        let quote = chain
            .get_swap_quote("raydium", "SOL", "USDC", dec!(1))
            .unwrap();
        // Higher spread -> lower output
        let default_quote = chain
            .get_swap_quote("jupiter", "SOL", "USDC", dec!(1))
            .unwrap();
        assert!(quote.output_amount < default_quote.output_amount);
    }

    #[test]
    fn test_price_impact_scales_with_size() {
        let mut chain = FakeChain::new();
        chain.set_price("SOL", "USDC", dec!(100));

        let small = chain
            .get_swap_quote("jupiter", "SOL", "USDC", dec!(1))
            .unwrap();
        let large = chain
            .get_swap_quote("jupiter", "SOL", "USDC", dec!(10))
            .unwrap();

        // Per-unit output should be lower for larger trades
        let small_per_unit = small.output_amount / small.input_amount;
        let large_per_unit = large.output_amount / large.input_amount;
        assert!(large_per_unit < small_per_unit);
    }

    #[test]
    fn test_execute_swap() {
        let mut chain = FakeChain::new();
        chain.set_price("SOL", "USDC", dec!(100));
        chain.set_balance("SOL", dec!(10));

        let quote = chain
            .get_swap_quote("jupiter", "SOL", "USDC", dec!(1))
            .unwrap();
        assert!(chain.execute_swap(&quote));

        assert_eq!(chain.get_balance("SOL"), dec!(9));
        assert!(chain.get_balance("USDC") > Decimal::ZERO);
    }

    #[test]
    fn test_execute_swap_insufficient_balance() {
        let mut chain = FakeChain::new();
        chain.set_price("SOL", "USDC", dec!(100));
        chain.set_balance("SOL", dec!(0.5));

        let quote = chain
            .get_swap_quote("jupiter", "SOL", "USDC", dec!(1))
            .unwrap();
        assert!(!chain.execute_swap(&quote));
    }

    #[test]
    fn test_balance_operations() {
        let mut chain = FakeChain::new();
        assert_eq!(chain.get_balance("SOL"), Decimal::ZERO);

        chain.set_balance("SOL", dec!(5));
        assert_eq!(chain.get_balance("SOL"), dec!(5));
    }

    #[test]
    fn test_fee_reported() {
        let mut chain = FakeChain::new();
        chain.set_price("SOL", "USDC", dec!(100));

        let quote = chain
            .get_swap_quote("jupiter", "SOL", "USDC", dec!(1))
            .unwrap();
        assert!(quote.fee > Decimal::ZERO);
    }
}
