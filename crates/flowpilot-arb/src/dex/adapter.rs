//! DEX adapter trait and protocol definitions.
//!
//! This module defines the unified interface for interacting with Solana DEXs.
//! All DEX-specific clients should implement [`DexAdapter`] to be used
//! interchangeably in arbitrage scanning and execution.
//!
//! ## Supported Protocols
//!
//! - **Jupiter**: Aggregator for best-price routing across DEXs
//! - **Orca**: Whirlpool concentrated liquidity pools
//! - **Raydium**: AMM V4 constant product pools
//! - **Meteora**: DLMM (Dynamic Liquidity Market Maker) pools with dynamic fees
//! - **Phoenix**: On-chain order book (CLOB)
//!
//! ## Example
//!
//! ```rust,ignore
//! use flowpilot_arb::dex::{DexAdapter, DexProtocol, DexQuote};
//!
//! async fn get_best_quote(adapters: &[Box<dyn DexAdapter>], input: &str, output: &str, amount: u64) {
//!     let mut quotes = Vec::new();
//!     for adapter in adapters {
//!         if let Ok(quote) = adapter.get_quote(input, output, amount, None).await {
//!             quotes.push(quote);
//!         }
//!     }
//!     quotes.sort_by(|a, b| b.out_amount.cmp(&a.out_amount));
//!     if let Some(best) = quotes.first() {
//!         println!("Best quote: {} from {:?}", best.out_amount, best.protocol);
//!     }
//! }
//! ```

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use solana_sdk::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;

use flowpilot_core::FlowpilotError;

/// Supported DEX protocols on Solana.
///
/// Each protocol has distinct pool mechanics, fee structures, and liquidity
/// characteristics that affect arbitrage opportunities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DexProtocol {
    /// Jupiter aggregator - routes across multiple DEXs for best execution.
    /// Not a direct liquidity source but useful for price discovery and execution.
    Jupiter,
    /// Orca Whirlpools - concentrated liquidity pools using tick-based pricing.
    /// Fees: typically 0.01% to 1% depending on pool configuration.
    Orca,
    /// Raydium AMM V4 - constant product (x*y=k) pools.
    /// Fees: typically 0.25% per swap.
    Raydium,
    /// Meteora DLMM - dynamic liquidity market maker with bin-based liquidity.
    /// Fees: dynamic based on volatility (0.01% to 2%+), creates arb opportunities.
    Meteora,
    /// Phoenix - fully on-chain central limit order book.
    /// Maker/taker fee structure, best for large trades with minimal slippage.
    Phoenix,
}

impl std::fmt::Display for DexProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DexProtocol::Jupiter => write!(f, "Jupiter"),
            DexProtocol::Orca => write!(f, "Orca"),
            DexProtocol::Raydium => write!(f, "Raydium"),
            DexProtocol::Meteora => write!(f, "Meteora"),
            DexProtocol::Phoenix => write!(f, "Phoenix"),
        }
    }
}

/// A quote from a DEX for swapping tokens.
///
/// Contains all information needed to evaluate and execute a swap.
///
/// ## Units
/// - `in_amount`: Raw token amount in smallest units (e.g., lamports for SOL)
/// - `out_amount`: Raw token amount in smallest units
/// - `price`: Effective price as out_amount / in_amount (dimensionless ratio)
/// - `price_impact_bps`: Basis points (1 bps = 0.01%)
/// - `fee_amount`: Fee in input token's smallest units
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DexQuote {
    /// Which DEX provided this quote.
    pub protocol: DexProtocol,
    /// Input token mint address.
    pub input_mint: Pubkey,
    /// Output token mint address.
    pub output_mint: Pubkey,
    /// Amount of input tokens (in smallest units, e.g., lamports).
    pub in_amount: u64,
    /// Expected output amount (in smallest units).
    pub out_amount: u64,
    /// Effective execution price (out_amount / in_amount).
    pub price: Decimal,
    /// Price impact in basis points (100 bps = 1%).
    pub price_impact_bps: Decimal,
    /// Estimated fee for this swap (in input token units).
    pub fee_amount: u64,
    /// Fee rate in basis points.
    pub fee_bps: Decimal,
    /// Maximum slippage tolerance used for this quote (in bps).
    pub slippage_bps: u32,
    /// When this quote was generated.
    pub timestamp: DateTime<Utc>,
    /// Pool address used for this quote (if single-pool swap).
    pub pool_address: Option<Pubkey>,
    /// Opaque quote data for building swap instruction.
    /// Protocol-specific serialized data needed by `build_swap_ix`.
    pub quote_data: Vec<u8>,
}

impl DexQuote {
    /// Check if this quote is still fresh (within given milliseconds).
    pub fn is_fresh(&self, max_age_ms: i64) -> bool {
        let age = Utc::now().signed_duration_since(self.timestamp);
        age.num_milliseconds() < max_age_ms
    }

    /// Calculate effective price after fees.
    pub fn effective_price(&self) -> Decimal {
        if self.in_amount == 0 {
            return Decimal::ZERO;
        }
        Decimal::from(self.out_amount) / Decimal::from(self.in_amount)
    }
}

/// State information for a liquidity pool.
///
/// Provides current reserves, prices, and fee information for a pool.
/// Used to monitor pool state and detect arbitrage opportunities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolState {
    /// Which DEX this pool belongs to.
    pub protocol: DexProtocol,
    /// Pool account address.
    pub pool_address: Pubkey,
    /// Token A mint address.
    pub token_a_mint: Pubkey,
    /// Token B mint address.
    pub token_b_mint: Pubkey,
    /// Token A reserves (in smallest units).
    pub reserve_a: u64,
    /// Token B reserves (in smallest units).
    pub reserve_b: u64,
    /// Current spot price of A in terms of B.
    pub price_a_in_b: Decimal,
    /// Current spot price of B in terms of A.
    pub price_b_in_a: Decimal,
    /// Current fee rate in basis points.
    pub fee_bps: Decimal,
    /// Total liquidity in the pool (protocol-specific metric).
    pub liquidity: u128,
    /// When this state was fetched.
    pub timestamp: DateTime<Utc>,
}

/// Information about a discovered pool.
///
/// Returned by [`DexAdapter::find_pools`] when searching for pools
/// that support a given token pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolInfo {
    /// Pool account address.
    pub pool_address: Pubkey,
    /// Which DEX this pool belongs to.
    pub protocol: DexProtocol,
    /// Token A mint address.
    pub token_a_mint: Pubkey,
    /// Token B mint address.
    pub token_b_mint: Pubkey,
    /// Fee tier or current fee in basis points.
    pub fee_bps: Decimal,
    /// Total value locked in USD (if available).
    pub tvl_usd: Option<Decimal>,
    /// 24h trading volume in USD (if available).
    pub volume_24h_usd: Option<Decimal>,
}

/// Unified interface for DEX interactions.
///
/// Implementors provide protocol-specific logic for quoting swaps,
/// building transactions, and querying pool state.
///
/// ## Implementation Notes
///
/// - All amounts are in raw token units (lamports, smallest decimal units)
/// - Prices should account for decimal differences between tokens
/// - Quotes should include accurate fee estimates
/// - `quote_data` in [`DexQuote`] should contain all data needed for `build_swap_ix`
///
/// ## Error Handling
///
/// Methods should return appropriate [`FlowpilotError`] variants:
/// - `SolanaRpc` for RPC communication failures
/// - `Http` for API request failures
/// - `Serialization` for parsing/encoding errors
/// - `NoOpportunity` when no valid quote/pool is available
#[async_trait]
pub trait DexAdapter: Send + Sync {
    /// Returns the protocol this adapter handles.
    fn protocol(&self) -> DexProtocol;

    /// Get a swap quote for the given token pair and amount.
    ///
    /// ## Parameters
    /// - `input_mint`: Mint address of the token to sell
    /// - `output_mint`: Mint address of the token to buy
    /// - `amount`: Amount of input token to swap (in smallest units)
    /// - `slippage_bps`: Maximum acceptable slippage in basis points (default: 50)
    ///
    /// ## Returns
    /// A [`DexQuote`] containing the expected output and execution details.
    ///
    /// ## Errors
    /// - Returns `NoOpportunity` if no valid route/pool exists
    /// - Returns `Http` or `SolanaRpc` on communication failures
    async fn get_quote(
        &self,
        input_mint: &Pubkey,
        output_mint: &Pubkey,
        amount: u64,
        slippage_bps: Option<u32>,
    ) -> Result<DexQuote, FlowpilotError>;

    /// Build swap instructions from a quote.
    ///
    /// Takes a quote previously obtained from `get_quote` and builds
    /// the Solana instructions needed to execute the swap.
    ///
    /// ## Parameters
    /// - `quote`: A quote from `get_quote` (must be fresh)
    /// - `user_pubkey`: The wallet that will sign and execute the swap
    ///
    /// ## Returns
    /// Vector of instructions to include in a transaction.
    ///
    /// ## Errors
    /// - Returns `TransactionFailed` if quote is stale or invalid
    async fn build_swap_ix(
        &self,
        quote: &DexQuote,
        user_pubkey: &Pubkey,
    ) -> Result<Vec<Instruction>, FlowpilotError>;

    /// Get current state of a specific pool.
    ///
    /// ## Parameters
    /// - `pool_address`: On-chain address of the pool account
    ///
    /// ## Returns
    /// Current pool state including reserves, prices, and fees.
    ///
    /// ## Errors
    /// - Returns `SolanaRpc` if the account doesn't exist or can't be parsed
    async fn get_pool_state(&self, pool_address: &Pubkey) -> Result<PoolState, FlowpilotError>;

    /// Find all pools that support a given token pair.
    ///
    /// ## Parameters
    /// - `token_a`: First token mint address
    /// - `token_b`: Second token mint address
    ///
    /// ## Returns
    /// List of pools that support trading between the two tokens.
    /// May return empty vec if no pools exist.
    ///
    /// ## Note
    /// Results may be cached. Use `get_pool_state` for real-time data.
    async fn find_pools(
        &self,
        token_a: &Pubkey,
        token_b: &Pubkey,
    ) -> Result<Vec<PoolInfo>, FlowpilotError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_dex_protocol_display() {
        assert_eq!(DexProtocol::Jupiter.to_string(), "Jupiter");
        assert_eq!(DexProtocol::Orca.to_string(), "Orca");
        assert_eq!(DexProtocol::Raydium.to_string(), "Raydium");
        assert_eq!(DexProtocol::Meteora.to_string(), "Meteora");
        assert_eq!(DexProtocol::Phoenix.to_string(), "Phoenix");
    }

    #[test]
    fn test_dex_quote_effective_price() {
        let quote = DexQuote {
            protocol: DexProtocol::Raydium,
            input_mint: Pubkey::new_unique(),
            output_mint: Pubkey::new_unique(),
            in_amount: 1_000_000_000, // 1 SOL
            out_amount: 100_000_000,  // 100 USDC
            price: dec!(100),
            price_impact_bps: dec!(5),
            fee_amount: 250_000,
            fee_bps: dec!(25),
            slippage_bps: 50,
            timestamp: Utc::now(),
            pool_address: None,
            quote_data: vec![],
        };
        // 100_000_000 / 1_000_000_000 = 0.1
        assert_eq!(quote.effective_price(), dec!(0.1));
    }

    #[test]
    fn test_dex_quote_effective_price_zero_input() {
        let quote = DexQuote {
            protocol: DexProtocol::Orca,
            input_mint: Pubkey::new_unique(),
            output_mint: Pubkey::new_unique(),
            in_amount: 0,
            out_amount: 100,
            price: Decimal::ZERO,
            price_impact_bps: Decimal::ZERO,
            fee_amount: 0,
            fee_bps: Decimal::ZERO,
            slippage_bps: 50,
            timestamp: Utc::now(),
            pool_address: None,
            quote_data: vec![],
        };
        assert_eq!(quote.effective_price(), Decimal::ZERO);
    }

    #[test]
    fn test_dex_quote_is_fresh() {
        let fresh_quote = DexQuote {
            protocol: DexProtocol::Meteora,
            input_mint: Pubkey::new_unique(),
            output_mint: Pubkey::new_unique(),
            in_amount: 1000,
            out_amount: 1000,
            price: Decimal::ONE,
            price_impact_bps: Decimal::ZERO,
            fee_amount: 0,
            fee_bps: Decimal::ZERO,
            slippage_bps: 50,
            timestamp: Utc::now(),
            pool_address: None,
            quote_data: vec![],
        };
        assert!(fresh_quote.is_fresh(1000)); // 1 second window

        let stale_quote = DexQuote {
            timestamp: Utc::now() - chrono::Duration::seconds(10),
            ..fresh_quote
        };
        assert!(!stale_quote.is_fresh(1000)); // Older than 1 second
    }

    #[test]
    fn test_dex_protocol_equality() {
        assert_eq!(DexProtocol::Jupiter, DexProtocol::Jupiter);
        assert_ne!(DexProtocol::Jupiter, DexProtocol::Orca);
    }

    #[test]
    fn test_pool_state_basic() {
        let state = PoolState {
            protocol: DexProtocol::Raydium,
            pool_address: Pubkey::new_unique(),
            token_a_mint: Pubkey::new_unique(),
            token_b_mint: Pubkey::new_unique(),
            reserve_a: 1_000_000_000,
            reserve_b: 100_000_000_000,
            price_a_in_b: dec!(100),
            price_b_in_a: dec!(0.01),
            fee_bps: dec!(25),
            liquidity: 1_000_000_000_000,
            timestamp: Utc::now(),
        };
        assert_eq!(state.protocol, DexProtocol::Raydium);
        assert_eq!(state.fee_bps, dec!(25));
    }

    #[test]
    fn test_pool_info_basic() {
        let info = PoolInfo {
            pool_address: Pubkey::new_unique(),
            protocol: DexProtocol::Meteora,
            token_a_mint: Pubkey::new_unique(),
            token_b_mint: Pubkey::new_unique(),
            fee_bps: dec!(10),
            tvl_usd: Some(dec!(1_000_000)),
            volume_24h_usd: Some(dec!(500_000)),
        };
        assert_eq!(info.protocol, DexProtocol::Meteora);
        assert!(info.tvl_usd.is_some());
    }
}
