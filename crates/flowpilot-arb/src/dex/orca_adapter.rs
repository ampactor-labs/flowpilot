//! Orca Whirlpool DEX adapter implementation.
//!
//! Wraps the Orca Whirlpool client to implement the [`DexAdapter`] trait.
//! Orca Whirlpools are concentrated liquidity pools using tick-based pricing.

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::pubkey::Pubkey;
use spl_associated_token_account::get_associated_token_address;
use std::str::FromStr;
use std::sync::Arc;
use tracing::debug;

use flowpilot_core::FlowpilotError;
use flowpilot_solana::SolanaClient;

use super::{DexAdapter, DexProtocol, DexQuote, PoolInfo, PoolState};
use crate::orca::OrcaClient;

/// Orca Whirlpool program ID (mainnet)
const WHIRLPOOL_PROGRAM_ID: &str = "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc";

/// SPL Token program ID
const TOKEN_PROGRAM_ID: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

/// Swap instruction discriminator (first 8 bytes of Anchor instruction)
/// This is the sighash of "global:swap"
const SWAP_DISCRIMINATOR: [u8; 8] = [0xf8, 0xc6, 0x9e, 0x91, 0xe1, 0x75, 0x87, 0xc8];

/// Tick array size (number of ticks per array)
const TICK_ARRAY_SIZE: i32 = 88;

/// Get the Whirlpool program ID as a Pubkey.
fn whirlpool_program_id() -> Pubkey {
    Pubkey::from_str(WHIRLPOOL_PROGRAM_ID).expect("valid program id")
}

/// Calculate the start tick index for a tick array containing the given tick.
fn get_tick_array_start_index(tick_index: i32, tick_spacing: u16) -> i32 {
    let tick_spacing = tick_spacing as i32;
    let ticks_per_array = TICK_ARRAY_SIZE * tick_spacing;
    let mut start = tick_index / ticks_per_array * ticks_per_array;
    if tick_index < 0 && tick_index % ticks_per_array != 0 {
        start -= ticks_per_array;
    }
    start
}

/// Derive the tick array PDA for a given whirlpool and start tick index.
fn derive_tick_array_pda(whirlpool: &Pubkey, start_tick_index: i32) -> Pubkey {
    let (pda, _) = Pubkey::find_program_address(
        &[
            b"tick_array",
            whirlpool.as_ref(),
            start_tick_index.to_string().as_bytes(),
        ],
        &whirlpool_program_id(),
    );
    pda
}

/// Derive the oracle PDA for a given whirlpool.
fn derive_oracle_pda(whirlpool: &Pubkey) -> Pubkey {
    let (pda, _) = Pubkey::find_program_address(
        &[b"oracle", whirlpool.as_ref()],
        &whirlpool_program_id(),
    );
    pda
}

/// Orca Whirlpool adapter.
///
/// Provides access to Orca Whirlpool concentrated liquidity pools.
/// Supports tick-based pricing with configurable fee tiers.
pub struct OrcaAdapter {
    client: OrcaClient,
    /// Known pool addresses for quick lookup
    known_pools: Vec<(Pubkey, Pubkey, Pubkey)>, // (pool, token_a, token_b)
}

impl OrcaAdapter {
    /// Create a new Orca adapter.
    pub fn new(solana: Arc<SolanaClient>) -> Self {
        Self {
            client: OrcaClient::new(solana),
            known_pools: Vec::new(),
        }
    }

    /// Create a new Orca adapter with pre-registered pool addresses.
    pub fn with_pools(solana: Arc<SolanaClient>, pools: Vec<(Pubkey, Pubkey, Pubkey)>) -> Self {
        Self {
            client: OrcaClient::new(solana),
            known_pools: pools,
        }
    }

    /// Register a pool for discovery.
    pub fn register_pool(&mut self, pool: Pubkey, token_a: Pubkey, token_b: Pubkey) {
        self.known_pools.push((pool, token_a, token_b));
    }

    /// Estimate swap output for a given input amount.
    ///
    /// This is a simplified constant product estimation. For accurate quotes,
    /// the actual tick-based calculation should be used.
    fn estimate_output(
        &self,
        pool_state: &crate::orca::WhirlpoolState,
        input_mint: &Pubkey,
        amount: u64,
        decimals_a: u8,
        decimals_b: u8,
    ) -> Result<(u64, Decimal), FlowpilotError> {
        let is_a_to_b = input_mint == &pool_state.token_mint_a;

        // Get price from pool state
        let price = if is_a_to_b {
            pool_state.price_a_in_b(decimals_a, decimals_b)
        } else {
            // Inverse for B to A
            let price_a_in_b = pool_state.price_a_in_b(decimals_a, decimals_b);
            if price_a_in_b.is_zero() {
                return Err(FlowpilotError::NoOpportunity);
            }
            Decimal::ONE / price_a_in_b
        };

        // Apply fee (typical Orca fee is 0.3%)
        let fee_rate = Decimal::new(30, 4); // 0.003
        let fee_adjusted = Decimal::ONE - fee_rate;

        let output_dec = Decimal::from(amount) * price * fee_adjusted;
        let output = output_dec
            .try_into()
            .map_err(|_| FlowpilotError::Serialization("output overflow".into()))?;

        Ok((output, price))
    }
}

#[async_trait]
impl DexAdapter for OrcaAdapter {
    fn protocol(&self) -> DexProtocol {
        DexProtocol::Orca
    }

    async fn get_quote(
        &self,
        input_mint: &Pubkey,
        output_mint: &Pubkey,
        amount: u64,
        slippage_bps: Option<u32>,
    ) -> Result<DexQuote, FlowpilotError> {
        debug!(
            input = %input_mint,
            output = %output_mint,
            amount,
            "getting orca quote"
        );

        // Find a pool that supports this pair
        let pool_address = self
            .known_pools
            .iter()
            .find(|(_, a, b)| {
                (a == input_mint && b == output_mint) || (a == output_mint && b == input_mint)
            })
            .map(|(p, _, _)| *p)
            .ok_or(FlowpilotError::NoOpportunity)?;

        let pool_state = self.client.get_pool_state(&pool_address).await?;

        // Use standard decimals (SOL=9, USDC=6) - in production, fetch from mint
        let (decimals_a, decimals_b) = (9, 6);

        let (out_amount, price) =
            self.estimate_output(&pool_state, input_mint, amount, decimals_a, decimals_b)?;

        // Standard Orca fee
        let fee_bps = Decimal::new(30, 2); // 30 bps = 0.3%
        let fee_amount = (Decimal::from(amount) * fee_bps / Decimal::from(10000))
            .try_into()
            .unwrap_or(0);

        Ok(DexQuote {
            protocol: DexProtocol::Orca,
            input_mint: *input_mint,
            output_mint: *output_mint,
            in_amount: amount,
            out_amount,
            price,
            price_impact_bps: Decimal::ZERO, // Would need tick math for accurate impact
            fee_amount,
            fee_bps,
            slippage_bps: slippage_bps.unwrap_or(50),
            timestamp: Utc::now(),
            pool_address: Some(pool_address),
            quote_data: vec![], // Would contain serialized route data
        })
    }

    async fn build_swap_ix(
        &self,
        quote: &DexQuote,
        user_pubkey: &Pubkey,
    ) -> Result<Vec<Instruction>, FlowpilotError> {
        let pool_address = quote
            .pool_address
            .ok_or_else(|| FlowpilotError::TransactionFailed("quote missing pool address".into()))?;

        // Fetch pool state for account addresses
        let pool_state = self.client.get_pool_state(&pool_address).await?;

        // Determine swap direction
        let a_to_b = quote.input_mint == pool_state.token_mint_a;

        // Derive user token ATAs
        let user_token_a = get_associated_token_address(user_pubkey, &pool_state.token_mint_a);
        let user_token_b = get_associated_token_address(user_pubkey, &pool_state.token_mint_b);

        // Calculate minimum output with slippage
        let slippage_factor = Decimal::from(10000 - quote.slippage_bps) / Decimal::from(10000);
        let minimum_out: u64 = (Decimal::from(quote.out_amount) * slippage_factor)
            .try_into()
            .unwrap_or(0);

        // Derive tick arrays for the swap path
        // For swaps, we need 3 tick arrays starting from the current tick
        let tick_spacing = pool_state.tick_spacing;
        let current_tick = pool_state.tick_current_index;
        let ticks_per_array = TICK_ARRAY_SIZE * (tick_spacing as i32);

        // Calculate tick array start indices based on swap direction
        let (tick_array_0_start, tick_array_1_start, tick_array_2_start) = if a_to_b {
            // A to B: price decreases, tick decreases
            let start0 = get_tick_array_start_index(current_tick, tick_spacing);
            let start1 = start0 - ticks_per_array;
            let start2 = start1 - ticks_per_array;
            (start0, start1, start2)
        } else {
            // B to A: price increases, tick increases
            let start0 = get_tick_array_start_index(current_tick, tick_spacing);
            let start1 = start0 + ticks_per_array;
            let start2 = start1 + ticks_per_array;
            (start0, start1, start2)
        };

        let tick_array_0 = derive_tick_array_pda(&pool_address, tick_array_0_start);
        let tick_array_1 = derive_tick_array_pda(&pool_address, tick_array_1_start);
        let tick_array_2 = derive_tick_array_pda(&pool_address, tick_array_2_start);

        // Derive oracle PDA
        let oracle = derive_oracle_pda(&pool_address);

        // Get program IDs
        let program_id = whirlpool_program_id();
        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| FlowpilotError::TransactionFailed(format!("invalid token program: {e}")))?;

        // Build instruction data
        // Format: discriminator (8) + amount (8) + other_amount_threshold (8) + sqrt_price_limit (16) + amount_specified_is_input (1) + a_to_b (1)
        let mut data = Vec::with_capacity(42);
        data.extend_from_slice(&SWAP_DISCRIMINATOR);
        data.extend_from_slice(&quote.in_amount.to_le_bytes()); // amount
        data.extend_from_slice(&minimum_out.to_le_bytes()); // other_amount_threshold (min out)

        // sqrt_price_limit: 0 means no limit (use MIN or MAX based on direction)
        let sqrt_price_limit: u128 = if a_to_b {
            // MIN_SQRT_PRICE for a_to_b
            4295048016u128
        } else {
            // MAX_SQRT_PRICE for b_to_a
            79226673515401279992447579055u128
        };
        data.extend_from_slice(&sqrt_price_limit.to_le_bytes());
        data.push(1u8); // amount_specified_is_input = true
        data.push(if a_to_b { 1u8 } else { 0u8 }); // a_to_b flag

        // Build accounts vector
        // Order: token_program, token_authority (wallet), whirlpool, token_owner_account_a,
        //        token_vault_a, token_owner_account_b, token_vault_b, tick_array_0,
        //        tick_array_1, tick_array_2, oracle
        let accounts = vec![
            AccountMeta::new_readonly(token_program, false),
            AccountMeta::new(*user_pubkey, true), // signer
            AccountMeta::new(pool_address, false),
            AccountMeta::new(user_token_a, false),
            AccountMeta::new(pool_state.token_vault_a, false),
            AccountMeta::new(user_token_b, false),
            AccountMeta::new(pool_state.token_vault_b, false),
            AccountMeta::new(tick_array_0, false),
            AccountMeta::new(tick_array_1, false),
            AccountMeta::new(tick_array_2, false),
            AccountMeta::new_readonly(oracle, false),
        ];

        let instruction = Instruction {
            program_id,
            accounts,
            data,
        };

        debug!(
            pool = %pool_address,
            a_to_b,
            amount_in = quote.in_amount,
            min_out = minimum_out,
            "built orca swap instruction"
        );

        Ok(vec![instruction])
    }

    async fn get_pool_state(&self, pool_address: &Pubkey) -> Result<PoolState, FlowpilotError> {
        let whirlpool = self.client.get_pool_state(pool_address).await?;

        // Standard decimals - in production, fetch from mint accounts
        let (decimals_a, decimals_b) = (9, 6);
        let price_a_in_b = whirlpool.price_a_in_b(decimals_a, decimals_b);
        let price_b_in_a = if price_a_in_b.is_zero() {
            Decimal::ZERO
        } else {
            Decimal::ONE / price_a_in_b
        };

        Ok(PoolState {
            protocol: DexProtocol::Orca,
            pool_address: *pool_address,
            token_a_mint: whirlpool.token_mint_a,
            token_b_mint: whirlpool.token_mint_b,
            reserve_a: 0, // Whirlpools don't expose reserves directly
            reserve_b: 0,
            price_a_in_b,
            price_b_in_a,
            fee_bps: Decimal::new(30, 2), // Typical Orca fee
            liquidity: whirlpool.liquidity,
            timestamp: Utc::now(),
        })
    }

    async fn find_pools(
        &self,
        token_a: &Pubkey,
        token_b: &Pubkey,
    ) -> Result<Vec<PoolInfo>, FlowpilotError> {
        // Return known pools that match the pair
        let matching: Vec<_> = self
            .known_pools
            .iter()
            .filter(|(_, a, b)| (a == token_a && b == token_b) || (a == token_b && b == token_a))
            .map(|(pool, a, b)| PoolInfo {
                pool_address: *pool,
                protocol: DexProtocol::Orca,
                token_a_mint: *a,
                token_b_mint: *b,
                fee_bps: Decimal::new(30, 2),
                tvl_usd: None,
                volume_24h_usd: None,
            })
            .collect();

        Ok(matching)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_protocol() {
        assert_eq!(DexProtocol::Orca.to_string(), "Orca");
    }

    #[test]
    fn test_whirlpool_program_id() {
        let program_id = whirlpool_program_id();
        assert_eq!(program_id.to_string(), WHIRLPOOL_PROGRAM_ID);
    }

    #[test]
    fn test_get_tick_array_start_index_positive() {
        let tick_spacing = 64u16;
        assert_eq!(get_tick_array_start_index(0, tick_spacing), 0);
        assert_eq!(get_tick_array_start_index(100, tick_spacing), 0);
        assert_eq!(get_tick_array_start_index(5631, tick_spacing), 0);
        assert_eq!(get_tick_array_start_index(5632, tick_spacing), 5632);
        assert_eq!(get_tick_array_start_index(10000, tick_spacing), 5632);
    }

    #[test]
    fn test_get_tick_array_start_index_negative() {
        let tick_spacing = 64u16;
        assert_eq!(get_tick_array_start_index(-1, tick_spacing), -5632);
        assert_eq!(get_tick_array_start_index(-100, tick_spacing), -5632);
        assert_eq!(get_tick_array_start_index(-5632, tick_spacing), -5632);
        assert_eq!(get_tick_array_start_index(-5633, tick_spacing), -11264);
    }

    #[test]
    fn test_derive_tick_array_pda() {
        let whirlpool = Pubkey::new_unique();
        let pda = derive_tick_array_pda(&whirlpool, 0);
        assert!(!pda.is_on_curve());
    }

    #[test]
    fn test_derive_oracle_pda() {
        let whirlpool = Pubkey::new_unique();
        let pda = derive_oracle_pda(&whirlpool);
        assert!(!pda.is_on_curve());
    }

    #[test]
    fn test_swap_discriminator_length() {
        assert_eq!(SWAP_DISCRIMINATOR.len(), 8);
    }
}
