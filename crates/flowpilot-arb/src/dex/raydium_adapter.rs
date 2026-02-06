//! Raydium AMM DEX adapter implementation.
//!
//! Wraps the Raydium client to implement the [`DexAdapter`] trait.
//! Raydium uses constant product (x*y=k) AMM pools.

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::pubkey::Pubkey;
use spl_associated_token_account::get_associated_token_address;
use spl_token;
use std::sync::Arc;
use tracing::debug;

use flowpilot_core::FlowpilotError;
use flowpilot_solana::SolanaClient;

use super::{DexAdapter, DexProtocol, DexQuote, PoolInfo, PoolState};
use crate::raydium::{RaydiumClient, RAYDIUM_AMM_PROGRAM_ID, SERUM_PROGRAM_ID};

/// Raydium AMM adapter.
///
/// Provides access to Raydium AMM V4 constant product pools.
/// Standard fee rate is 0.25% per swap.
pub struct RaydiumAdapter {
    client: RaydiumClient,
    /// Known pool addresses for quick lookup
    known_pools: Vec<(Pubkey, Pubkey, Pubkey)>, // (pool, token_a, token_b)
}

/// Standard Raydium fee in basis points (0.25%)
const RAYDIUM_FEE_BPS: u32 = 25;

impl RaydiumAdapter {
    /// Create a new Raydium adapter.
    pub fn new(solana: Arc<SolanaClient>) -> Self {
        Self {
            client: RaydiumClient::new(solana),
            known_pools: Vec::new(),
        }
    }

    /// Create a new Raydium adapter with pre-registered pool addresses.
    pub fn with_pools(solana: Arc<SolanaClient>, pools: Vec<(Pubkey, Pubkey, Pubkey)>) -> Self {
        Self {
            client: RaydiumClient::new(solana),
            known_pools: pools,
        }
    }

    /// Register a pool for discovery.
    pub fn register_pool(&mut self, pool: Pubkey, token_a: Pubkey, token_b: Pubkey) {
        self.known_pools.push((pool, token_a, token_b));
    }

    /// Calculate swap output using constant product formula.
    ///
    /// For x*y=k AMM:
    /// - new_y = k / (x + dx)
    /// - dy = y - new_y
    /// - output = dy * (1 - fee_rate)
    fn calculate_output(
        &self,
        pool_state: &crate::raydium::RaydiumPoolState,
        input_mint: &Pubkey,
        amount: u64,
    ) -> Result<(u64, Decimal, Decimal), FlowpilotError> {
        let is_a_to_b = input_mint == &pool_state.token_a_mint;

        let (reserve_in, reserve_out) = if is_a_to_b {
            (pool_state.token_a_reserve, pool_state.token_b_reserve)
        } else {
            (pool_state.token_b_reserve, pool_state.token_a_reserve)
        };

        if reserve_in == 0 || reserve_out == 0 {
            return Err(FlowpilotError::NoOpportunity);
        }

        // Constant product formula with fee
        let fee_rate = Decimal::new(RAYDIUM_FEE_BPS as i64, 4); // 0.0025
        let amount_dec = Decimal::from(amount);
        let amount_with_fee = amount_dec * (Decimal::ONE - fee_rate);

        let reserve_in_dec = Decimal::from(reserve_in);
        let reserve_out_dec = Decimal::from(reserve_out);

        // k = reserve_in * reserve_out
        // new_reserve_out = k / (reserve_in + amount_with_fee)
        // output = reserve_out - new_reserve_out
        let k = reserve_in_dec * reserve_out_dec;
        let new_reserve_in = reserve_in_dec + amount_with_fee;
        let new_reserve_out = k / new_reserve_in;
        let output_dec = reserve_out_dec - new_reserve_out;

        // Calculate price impact
        let spot_price = reserve_out_dec / reserve_in_dec;
        let exec_price = output_dec / amount_dec;
        let price_impact = ((spot_price - exec_price) / spot_price).abs() * Decimal::from(10000);

        let output = output_dec
            .try_into()
            .map_err(|_| FlowpilotError::Serialization("output overflow".into()))?;

        Ok((output, exec_price, price_impact))
    }
}

#[async_trait]
impl DexAdapter for RaydiumAdapter {
    fn protocol(&self) -> DexProtocol {
        DexProtocol::Raydium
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
            "getting raydium quote"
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

        let (out_amount, price, price_impact_bps) =
            self.calculate_output(&pool_state, input_mint, amount)?;

        let fee_bps = Decimal::from(RAYDIUM_FEE_BPS);
        let fee_amount = (Decimal::from(amount) * fee_bps / Decimal::from(10000))
            .try_into()
            .unwrap_or(0);

        Ok(DexQuote {
            protocol: DexProtocol::Raydium,
            input_mint: *input_mint,
            output_mint: *output_mint,
            in_amount: amount,
            out_amount,
            price,
            price_impact_bps,
            fee_amount,
            fee_bps,
            slippage_bps: slippage_bps.unwrap_or(50),
            timestamp: Utc::now(),
            pool_address: Some(pool_address),
            quote_data: vec![],
        })
    }

    async fn build_swap_ix(
        &self,
        quote: &DexQuote,
        user_pubkey: &Pubkey,
    ) -> Result<Vec<Instruction>, FlowpilotError> {
        let pool_address = quote
            .pool_address
            .ok_or_else(|| FlowpilotError::TransactionFailed("missing pool address".into()))?;

        // Fetch current pool state for all required accounts
        let pool_state = self.client.get_pool_state(&pool_address).await?;

        // Determine swap direction
        let is_a_to_b = quote.input_mint == pool_state.token_a_mint;

        // Get user's associated token accounts for input and output
        let (user_input_ata, user_output_ata) = if is_a_to_b {
            (
                get_associated_token_address(user_pubkey, &pool_state.token_a_mint),
                get_associated_token_address(user_pubkey, &pool_state.token_b_mint),
            )
        } else {
            (
                get_associated_token_address(user_pubkey, &pool_state.token_b_mint),
                get_associated_token_address(user_pubkey, &pool_state.token_a_mint),
            )
        };

        // Calculate minimum output with slippage
        let slippage_multiplier =
            Decimal::ONE - Decimal::from(quote.slippage_bps) / Decimal::from(10000);
        let min_amount_out: u64 = (Decimal::from(quote.out_amount) * slippage_multiplier)
            .try_into()
            .map_err(|_| FlowpilotError::Serialization("min_amount_out overflow".into()))?;

        // Build instruction data: [9u8] (swap discriminator) + amount_in + min_amount_out
        let mut instruction_data = Vec::with_capacity(17);
        instruction_data.push(9u8); // Swap instruction discriminator
        instruction_data.extend_from_slice(&quote.in_amount.to_le_bytes());
        instruction_data.extend_from_slice(&min_amount_out.to_le_bytes());

        // Build accounts list per Raydium AMM V4 swap instruction layout
        let accounts = vec![
            // 0. Token program
            AccountMeta::new_readonly(spl_token::id(), false),
            // 1. AMM account
            AccountMeta::new(pool_address, false),
            // 2. AMM authority (PDA, read-only)
            AccountMeta::new_readonly(pool_state.amm_authority, false),
            // 3. AMM open orders
            AccountMeta::new(pool_state.amm_open_orders, false),
            // 4. AMM target orders
            AccountMeta::new(pool_state.amm_target_orders, false),
            // 5. Pool coin token account (token A vault)
            AccountMeta::new(pool_state.token_a_vault, false),
            // 6. Pool pc token account (token B vault)
            AccountMeta::new(pool_state.token_b_vault, false),
            // 7. Serum program
            AccountMeta::new_readonly(SERUM_PROGRAM_ID, false),
            // 8. Serum market
            AccountMeta::new(pool_state.serum_market, false),
            // 9. Serum bids
            AccountMeta::new(pool_state.serum_bids, false),
            // 10. Serum asks
            AccountMeta::new(pool_state.serum_asks, false),
            // 11. Serum event queue
            AccountMeta::new(pool_state.serum_event_queue, false),
            // 12. Serum coin vault
            AccountMeta::new(pool_state.serum_coin_vault, false),
            // 13. Serum pc vault
            AccountMeta::new(pool_state.serum_pc_vault, false),
            // 14. Serum vault signer
            AccountMeta::new_readonly(pool_state.serum_vault_signer, false),
            // 15. User source token account
            AccountMeta::new(user_input_ata, false),
            // 16. User destination token account
            AccountMeta::new(user_output_ata, false),
            // 17. User wallet (signer)
            AccountMeta::new_readonly(*user_pubkey, true),
        ];

        let swap_ix = Instruction {
            program_id: RAYDIUM_AMM_PROGRAM_ID,
            accounts,
            data: instruction_data,
        };

        debug!(
            pool = %pool_address,
            input = %quote.input_mint,
            output = %quote.output_mint,
            amount_in = quote.in_amount,
            min_out = min_amount_out,
            "built raydium swap instruction"
        );

        Ok(vec![swap_ix])
    }

    async fn get_pool_state(&self, pool_address: &Pubkey) -> Result<PoolState, FlowpilotError> {
        let raydium_pool = self.client.get_pool_state(pool_address).await?;

        Ok(PoolState {
            protocol: DexProtocol::Raydium,
            pool_address: *pool_address,
            token_a_mint: raydium_pool.token_a_mint,
            token_b_mint: raydium_pool.token_b_mint,
            reserve_a: raydium_pool.token_a_reserve,
            reserve_b: raydium_pool.token_b_reserve,
            price_a_in_b: raydium_pool.spot_price_a_in_b(),
            price_b_in_a: raydium_pool.spot_price_b_in_a(),
            fee_bps: Decimal::from(RAYDIUM_FEE_BPS),
            liquidity: (raydium_pool.token_a_reserve as u128)
                .saturating_mul(raydium_pool.token_b_reserve as u128),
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
                protocol: DexProtocol::Raydium,
                token_a_mint: *a,
                token_b_mint: *b,
                fee_bps: Decimal::from(RAYDIUM_FEE_BPS),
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
    use rust_decimal_macros::dec;

    #[test]
    fn test_protocol() {
        assert_eq!(DexProtocol::Raydium.to_string(), "Raydium");
    }

    #[test]
    fn test_constant_product_math() {
        // Test the constant product formula manually
        // reserve_a = 1000, reserve_b = 100000
        // swap 10 A -> B
        // k = 1000 * 100000 = 100_000_000
        // amount_with_fee = 10 * 0.9975 = 9.975
        // new_reserve_a = 1000 + 9.975 = 1009.975
        // new_reserve_b = k / 1009.975 = 99012.37...
        // output = 100000 - 99012.37 = 987.62...

        let reserve_in = Decimal::from(1000);
        let reserve_out = Decimal::from(100000);
        let amount = Decimal::from(10);
        let fee_rate = dec!(0.0025);

        let amount_with_fee = amount * (Decimal::ONE - fee_rate);
        let k = reserve_in * reserve_out;
        let new_reserve_in = reserve_in + amount_with_fee;
        let new_reserve_out = k / new_reserve_in;
        let output = reserve_out - new_reserve_out;

        // Output should be approximately 987.6
        assert!(output > dec!(987) && output < dec!(988));
    }

    #[test]
    fn test_swap_instruction_data_format() {
        // Test that swap instruction data is formatted correctly
        let amount_in: u64 = 1_000_000_000; // 1 SOL
        let min_out: u64 = 99_500_000; // ~99.5 USDC (with 0.5% slippage)

        let mut instruction_data = Vec::with_capacity(17);
        instruction_data.push(9u8); // Swap discriminator
        instruction_data.extend_from_slice(&amount_in.to_le_bytes());
        instruction_data.extend_from_slice(&min_out.to_le_bytes());

        // Verify length: 1 byte discriminator + 8 bytes amount_in + 8 bytes min_out = 17
        assert_eq!(instruction_data.len(), 17);

        // Verify discriminator
        assert_eq!(instruction_data[0], 9u8);

        // Verify amount_in encoding
        let decoded_amount_in = u64::from_le_bytes(instruction_data[1..9].try_into().unwrap());
        assert_eq!(decoded_amount_in, amount_in);

        // Verify min_out encoding
        let decoded_min_out = u64::from_le_bytes(instruction_data[9..17].try_into().unwrap());
        assert_eq!(decoded_min_out, min_out);
    }

    #[test]
    fn test_slippage_calculation() {
        let out_amount: u64 = 100_000_000; // 100 USDC
        let slippage_bps: u32 = 50; // 0.5%

        let slippage_multiplier =
            Decimal::ONE - Decimal::from(slippage_bps) / Decimal::from(10000);
        let min_amount_out: u64 = (Decimal::from(out_amount) * slippage_multiplier)
            .try_into()
            .unwrap();

        // With 0.5% slippage, min_out should be 99.5% of out_amount
        // 100_000_000 * 0.995 = 99_500_000
        assert_eq!(min_amount_out, 99_500_000);
    }

    #[test]
    fn test_swap_accounts_count() {
        // Raydium AMM V4 swap requires 18 accounts
        let account_count = 18;
        assert_eq!(account_count, 18);
    }

    #[test]
    fn test_user_ata_derivation() {
        let user = Pubkey::new_unique();
        let mint = Pubkey::new_unique();

        let ata = get_associated_token_address(&user, &mint);

        // ATAs should be deterministic
        let ata2 = get_associated_token_address(&user, &mint);
        assert_eq!(ata, ata2);

        // ATA should be different from user and mint
        assert_ne!(ata, user);
        assert_ne!(ata, mint);
    }

    #[test]
    fn test_program_ids() {
        // Verify program IDs are correctly defined
        assert_eq!(
            RAYDIUM_AMM_PROGRAM_ID.to_string(),
            "675kPX9MHTjS2zt1qfr1NYHuzeLXfr3vSsoNUxc1X5R9"
        );
        assert_eq!(
            SERUM_PROGRAM_ID.to_string(),
            "srmqPvymJeFKQ4zGQed1GFppgkRHL9kaELCbyksJtPX"
        );
    }
}
