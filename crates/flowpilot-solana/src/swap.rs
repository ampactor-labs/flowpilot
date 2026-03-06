//! Common swap types shared by alpha and edge strategies.

/// A swap order to execute via Jupiter.
#[derive(Debug, Clone)]
pub struct SwapOrder {
    /// Input token mint address.
    pub input_mint: String,
    /// Output token mint address.
    pub output_mint: String,
    /// Amount in the smallest unit of the input token.
    pub amount_lamports: u64,
    /// Optional slippage tolerance in basis points.
    pub slippage_bps: Option<u16>,
    /// Decimals of the output token (used by paper executor for unit conversion).
    /// Live executor ignores this field.
    pub output_decimals: Option<u8>,
    /// Decimals of the input token (used by paper executor sell path).
    /// Live executor ignores this field.
    pub input_decimals: Option<u8>,
    /// Pool liquidity in USD (paper slippage modeling). Live executor ignores.
    pub pool_liquidity_usd: Option<f64>,
}

/// Result of an executed swap.
#[derive(Debug, Clone)]
pub struct SwapResult {
    /// On-chain transaction signature.
    pub signature: String,
    /// Input token mint.
    pub input_mint: String,
    /// Output token mint.
    pub output_mint: String,
    /// Amount of input token spent (raw string from Jupiter).
    pub in_amount: String,
    /// Amount of output token received (raw string from Jupiter).
    pub out_amount: String,
    /// Price impact percentage, if available.
    pub price_impact: Option<f64>,
}
