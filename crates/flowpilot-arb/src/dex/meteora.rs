//! Meteora DLMM (Dynamic Liquidity Market Maker) adapter.
//!
//! Meteora DLMM pools use bin-based liquidity distribution with dynamic fees
//! that adjust based on volatility. This creates unique arbitrage opportunities
//! as fees spike during volatile periods.
//!
//! ## Key Features
//!
//! - **Bin-based liquidity**: Liquidity is concentrated in discrete price bins
//! - **Dynamic fees**: Fees range from 0.01% to 2%+ based on volatility
//! - **Zero slippage within bins**: Swaps within a bin have zero price impact
//!
//! ## Account Layout
//!
//! DLMM pools have a complex on-chain structure:
//! - LbPair account: Main pool state
//! - BinArray accounts: Liquidity distribution across price bins
//! - Oracle account: Price and volatility tracking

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

/// Meteora DLMM program ID (mainnet)
pub const METEORA_DLMM_PROGRAM: &str = "LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo";

/// SPL Token program ID
const TOKEN_PROGRAM_ID: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

/// Meteora DLMM instruction discriminators (Anchor format - first 8 bytes of SHA256 hash)
mod instruction_discriminator {
    /// swap instruction discriminator: SHA256("global:swap")[0..8]
    pub const SWAP: [u8; 8] = [248, 198, 158, 145, 225, 117, 135, 200];
}

/// Number of bins per bin array in DLMM
const BINS_PER_ARRAY: i32 = 70;

/// Meteora LbPair (pool) account layout offsets
const LB_PAIR_DISCRIMINATOR: usize = 8;
const TOKEN_X_MINT_OFFSET: usize = LB_PAIR_DISCRIMINATOR + 32; // after parameters pubkey
const TOKEN_Y_MINT_OFFSET: usize = TOKEN_X_MINT_OFFSET + 32;
const RESERVE_X_OFFSET: usize = TOKEN_Y_MINT_OFFSET + 32 + 32 + 32; // after bin_step, active_id, bin_step_seed
const RESERVE_Y_OFFSET: usize = RESERVE_X_OFFSET + 32; // reserves are pubkeys to token accounts
const ACTIVE_ID_OFFSET: usize = LB_PAIR_DISCRIMINATOR + 32 + 32 + 32 + 2; // pubkey + 2 mints + bin_step
const BIN_STEP_OFFSET: usize = LB_PAIR_DISCRIMINATOR + 32 + 32 + 32; // after pubkey and 2 mints
const BASE_FEE_OFFSET: usize = 200; // Approximate, needs verification

/// Parsed Meteora DLMM pool state.
#[derive(Debug, Clone)]
pub struct MeteoraDlmmState {
    /// Pool account address.
    pub pool_address: Pubkey,
    /// Token X mint (base token).
    pub token_x_mint: Pubkey,
    /// Token Y mint (quote token).
    pub token_y_mint: Pubkey,
    /// Token X reserve vault.
    pub reserve_x: Pubkey,
    /// Token Y reserve vault.
    pub reserve_y: Pubkey,
    /// Currently active bin ID.
    pub active_id: i32,
    /// Bin step in basis points (determines price granularity).
    pub bin_step: u16,
    /// Base fee rate in basis points.
    pub base_fee_bps: u16,
    /// Current dynamic fee rate (base + variable).
    pub current_fee_bps: Decimal,
    /// Token X reserve amount.
    pub reserve_x_amount: u64,
    /// Token Y reserve amount.
    pub reserve_y_amount: u64,
}

impl MeteoraDlmmState {
    /// Calculate price from active bin ID.
    ///
    /// Price formula: price = (1 + bin_step/10000)^(active_id)
    /// For negative active_id, price < 1
    pub fn price_x_in_y(&self) -> Decimal {
        let bin_step_dec = Decimal::from(self.bin_step) / Decimal::from(10000);
        let base = Decimal::ONE + bin_step_dec;

        // For simplicity, use approximation for small exponents
        // In production, use proper fixed-point exponentiation
        if self.active_id == 0 {
            return Decimal::ONE;
        }

        let exp = self.active_id.unsigned_abs();
        let mut result = Decimal::ONE;

        for _ in 0..exp.min(100) {
            // Cap iterations to prevent overflow
            result *= base;
        }

        if self.active_id < 0 {
            if result.is_zero() {
                Decimal::ZERO
            } else {
                Decimal::ONE / result
            }
        } else {
            result
        }
    }

    /// Get inverse price (Y in terms of X).
    pub fn price_y_in_x(&self) -> Decimal {
        let price = self.price_x_in_y();
        if price.is_zero() {
            Decimal::ZERO
        } else {
            Decimal::ONE / price
        }
    }
}

/// Meteora DLMM adapter.
///
/// Provides access to Meteora DLMM pools with dynamic fees.
/// Particularly useful for arbitrage during high volatility periods.
pub struct MeteoraAdapter {
    solana: Arc<SolanaClient>,
    /// Known pool addresses for quick lookup
    known_pools: Vec<(Pubkey, Pubkey, Pubkey)>, // (pool, token_x, token_y)
}

impl MeteoraAdapter {
    /// Create a new Meteora adapter.
    pub fn new(solana: Arc<SolanaClient>) -> Self {
        Self {
            solana,
            known_pools: Vec::new(),
        }
    }

    /// Create a new Meteora adapter with pre-registered pool addresses.
    pub fn with_pools(solana: Arc<SolanaClient>, pools: Vec<(Pubkey, Pubkey, Pubkey)>) -> Self {
        Self {
            solana,
            known_pools: pools,
        }
    }

    /// Register a pool for discovery.
    pub fn register_pool(&mut self, pool: Pubkey, token_x: Pubkey, token_y: Pubkey) {
        self.known_pools.push((pool, token_x, token_y));
    }

    /// Fetch DLMM pool state from on-chain account.
    pub async fn get_dlmm_state(
        &self,
        pool_address: &Pubkey,
    ) -> Result<MeteoraDlmmState, FlowpilotError> {
        let data = self.solana.get_account_data(pool_address).await?;

        if data.len() < 300 {
            return Err(FlowpilotError::SolanaRpc(format!(
                "meteora pool account too small: {} bytes",
                data.len()
            )));
        }

        let token_x_mint = parse_pubkey(&data, TOKEN_X_MINT_OFFSET)?;
        let token_y_mint = parse_pubkey(&data, TOKEN_Y_MINT_OFFSET)?;
        let reserve_x = parse_pubkey(&data, RESERVE_X_OFFSET)?;
        let reserve_y = parse_pubkey(&data, RESERVE_Y_OFFSET)?;

        let bin_step = u16::from_le_bytes(
            data[BIN_STEP_OFFSET..BIN_STEP_OFFSET + 2]
                .try_into()
                .map_err(|_| FlowpilotError::SolanaRpc("invalid bin_step bytes".into()))?,
        );

        let active_id = i32::from_le_bytes(
            data[ACTIVE_ID_OFFSET..ACTIVE_ID_OFFSET + 4]
                .try_into()
                .map_err(|_| FlowpilotError::SolanaRpc("invalid active_id bytes".into()))?,
        );

        // Parse base fee (approximate offset)
        let base_fee_bps = if data.len() > BASE_FEE_OFFSET + 2 {
            u16::from_le_bytes(
                data[BASE_FEE_OFFSET..BASE_FEE_OFFSET + 2]
                    .try_into()
                    .unwrap_or([0, 0]),
            )
        } else {
            10 // Default 0.1%
        };

        // Fetch reserve balances
        let (x_data, y_data) = tokio::join!(
            self.solana.get_account_data(&reserve_x),
            self.solana.get_account_data(&reserve_y),
        );

        let reserve_x_amount = parse_token_balance(&x_data?)?;
        let reserve_y_amount = parse_token_balance(&y_data?)?;

        debug!(
            pool = %pool_address,
            bin_step,
            active_id,
            base_fee_bps,
            "meteora dlmm state fetched"
        );

        Ok(MeteoraDlmmState {
            pool_address: *pool_address,
            token_x_mint,
            token_y_mint,
            reserve_x,
            reserve_y,
            active_id,
            bin_step,
            base_fee_bps,
            current_fee_bps: Decimal::from(base_fee_bps), // Would add variable fee in production
            reserve_x_amount,
            reserve_y_amount,
        })
    }

    /// Get the DLMM program ID as a Pubkey.
    fn program_id() -> Pubkey {
        Pubkey::from_str(METEORA_DLMM_PROGRAM).expect("valid program id")
    }

    /// Derive the bin array PDA for a given lb_pair and bin array index.
    fn derive_bin_array_pda(lb_pair: &Pubkey, index: i32) -> (Pubkey, u8) {
        Pubkey::find_program_address(
            &[b"bin_array", lb_pair.as_ref(), &index.to_le_bytes()],
            &Self::program_id(),
        )
    }

    /// Derive the oracle PDA for a given lb_pair.
    fn derive_oracle_pda(lb_pair: &Pubkey) -> (Pubkey, u8) {
        Pubkey::find_program_address(&[b"oracle", lb_pair.as_ref()], &Self::program_id())
    }

    /// Derive the event authority PDA.
    fn derive_event_authority_pda() -> (Pubkey, u8) {
        Pubkey::find_program_address(&[b"__event_authority"], &Self::program_id())
    }

    /// Calculate bin array index from bin ID.
    fn bin_id_to_array_index(bin_id: i32) -> i32 {
        if bin_id >= 0 {
            bin_id / BINS_PER_ARRAY
        } else {
            // For negative bin IDs, we need to round toward negative infinity
            (bin_id - BINS_PER_ARRAY + 1) / BINS_PER_ARRAY
        }
    }

    /// Get the bin arrays needed for a swap based on the active bin and expected price movement.
    ///
    /// Returns a vector of bin array indices that need to be included in the swap instruction.
    fn get_required_bin_array_indices(
        active_id: i32,
        is_x_to_y: bool,
        max_arrays: usize,
    ) -> Vec<i32> {
        let active_array_idx = Self::bin_id_to_array_index(active_id);

        let mut arrays = Vec::with_capacity(max_arrays);
        arrays.push(active_array_idx);

        // Add adjacent arrays based on swap direction
        for i in 1..max_arrays as i32 {
            if is_x_to_y {
                // X to Y swaps move price down (lower bin IDs)
                arrays.push(active_array_idx - i);
            } else {
                // Y to X swaps move price up (higher bin IDs)
                arrays.push(active_array_idx + i);
            }
        }

        arrays
    }

    /// Build the swap instruction for Meteora DLMM.
    #[allow(clippy::too_many_arguments)]
    fn build_swap_instruction(
        lb_pair: &Pubkey,
        reserve_x: &Pubkey,
        reserve_y: &Pubkey,
        user_token_in: &Pubkey,
        user_token_out: &Pubkey,
        user_pubkey: &Pubkey,
        bin_arrays: &[Pubkey],
        amount_in: u64,
        min_amount_out: u64,
        is_x_to_y: bool,
    ) -> Result<Instruction, FlowpilotError> {
        let program_id = Self::program_id();
        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| FlowpilotError::SolanaRpc(format!("invalid token program id: {e}")))?;

        let (oracle, _) = Self::derive_oracle_pda(lb_pair);
        let (event_authority, _) = Self::derive_event_authority_pda();

        // Build accounts vector according to Meteora DLMM swap instruction layout
        let mut accounts = vec![
            AccountMeta::new(*lb_pair, false),            // lb_pair (writable)
            AccountMeta::new_readonly(program_id, false), // bin_array_bitmap_extension (optional, use program as placeholder)
            AccountMeta::new(*reserve_x, false),          // reserve_x (writable)
            AccountMeta::new(*reserve_y, false),          // reserve_y (writable)
            AccountMeta::new(*user_token_in, false),      // user_token_in (writable)
            AccountMeta::new(*user_token_out, false),     // user_token_out (writable)
            AccountMeta::new_readonly(token_program, false), // token_x_program
            AccountMeta::new_readonly(token_program, false), // token_y_program
            AccountMeta::new_readonly(*user_pubkey, true), // user (signer)
            AccountMeta::new_readonly(oracle, false),     // oracle
            AccountMeta::new_readonly(program_id, false), // host_fee_in (not used, pass program)
            AccountMeta::new_readonly(event_authority, false), // event_authority
            AccountMeta::new_readonly(program_id, false), // program
        ];

        // Add bin array accounts (writable) - these are traversed during the swap
        for bin_array in bin_arrays {
            accounts.push(AccountMeta::new(*bin_array, false));
        }

        // Build instruction data
        // Format: discriminator (8) + amount_in (8) + min_amount_out (8) + swap_for_y (1)
        let mut data = Vec::with_capacity(25);
        data.extend_from_slice(&instruction_discriminator::SWAP);
        data.extend_from_slice(&amount_in.to_le_bytes());
        data.extend_from_slice(&min_amount_out.to_le_bytes());
        data.push(u8::from(is_x_to_y)); // swap_for_y flag

        Ok(Instruction {
            program_id,
            accounts,
            data,
        })
    }

    /// Estimate swap output using bin-based pricing.
    ///
    /// Simplified estimation - real implementation would walk through bins.
    fn estimate_output(
        &self,
        pool_state: &MeteoraDlmmState,
        input_mint: &Pubkey,
        amount: u64,
    ) -> Result<(u64, Decimal, Decimal), FlowpilotError> {
        let is_x_to_y = input_mint == &pool_state.token_x_mint;

        // Get price based on direction
        let price = if is_x_to_y {
            pool_state.price_x_in_y()
        } else {
            pool_state.price_y_in_x()
        };

        if price.is_zero() {
            return Err(FlowpilotError::NoOpportunity);
        }

        // Apply fee
        let fee_rate = pool_state.current_fee_bps / Decimal::from(10000);
        let amount_dec = Decimal::from(amount);
        let output_before_fee = amount_dec * price;
        let fee = output_before_fee * fee_rate;
        let output_dec = output_before_fee - fee;

        // For DLMM, price impact depends on how many bins are crossed
        // Simplified: estimate based on amount relative to reserves
        let (reserve_in, _reserve_out) = if is_x_to_y {
            (pool_state.reserve_x_amount, pool_state.reserve_y_amount)
        } else {
            (pool_state.reserve_y_amount, pool_state.reserve_x_amount)
        };

        let impact_ratio = if reserve_in > 0 {
            Decimal::from(amount) / Decimal::from(reserve_in)
        } else {
            Decimal::ZERO
        };

        // Price impact in bps (rough estimate)
        let price_impact_bps = impact_ratio * Decimal::from(10000);

        let output = output_dec
            .try_into()
            .map_err(|_| FlowpilotError::Serialization("output overflow".into()))?;

        Ok((output, price, price_impact_bps))
    }
}

/// Parse a Pubkey from account data at a given offset.
fn parse_pubkey(data: &[u8], offset: usize) -> Result<Pubkey, FlowpilotError> {
    if data.len() < offset + 32 {
        return Err(FlowpilotError::SolanaRpc(format!(
            "account data too short to read pubkey at offset {offset}"
        )));
    }
    let bytes: [u8; 32] = data[offset..offset + 32]
        .try_into()
        .map_err(|_| FlowpilotError::SolanaRpc("invalid pubkey bytes".into()))?;
    Ok(Pubkey::from(bytes))
}

/// Parse token balance from SPL token account data.
fn parse_token_balance(data: &[u8]) -> Result<u64, FlowpilotError> {
    if data.len() < 72 {
        return Err(FlowpilotError::SolanaRpc(
            "token account data too short".into(),
        ));
    }
    let amount = u64::from_le_bytes(
        data[64..72]
            .try_into()
            .map_err(|_| FlowpilotError::SolanaRpc("invalid token balance bytes".into()))?,
    );
    Ok(amount)
}

#[async_trait]
impl DexAdapter for MeteoraAdapter {
    fn protocol(&self) -> DexProtocol {
        DexProtocol::Meteora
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
            "getting meteora quote"
        );

        // Find a pool that supports this pair
        let pool_address = self
            .known_pools
            .iter()
            .find(|(_, x, y)| {
                (x == input_mint && y == output_mint) || (x == output_mint && y == input_mint)
            })
            .map(|(p, _, _)| *p)
            .ok_or(FlowpilotError::NoOpportunity)?;

        let pool_state = self.get_dlmm_state(&pool_address).await?;

        let (out_amount, price, price_impact_bps) =
            self.estimate_output(&pool_state, input_mint, amount)?;

        let fee_bps = pool_state.current_fee_bps;
        let fee_amount = (Decimal::from(amount) * fee_bps / Decimal::from(10000))
            .try_into()
            .unwrap_or(0);

        Ok(DexQuote {
            protocol: DexProtocol::Meteora,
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
        // Get pool address from quote
        let pool_address = quote.pool_address.ok_or_else(|| {
            FlowpilotError::TransactionFailed("quote missing pool address".into())
        })?;

        // Fetch current pool state
        let pool_state = self.get_dlmm_state(&pool_address).await?;

        // Determine swap direction
        let is_x_to_y = quote.input_mint == pool_state.token_x_mint;

        // Derive user token accounts (ATAs)
        let user_token_in = get_associated_token_address(user_pubkey, &quote.input_mint);
        let user_token_out = get_associated_token_address(user_pubkey, &quote.output_mint);

        // Get the reserve accounts based on direction
        let (reserve_x, reserve_y) = (pool_state.reserve_x, pool_state.reserve_y);

        // Calculate minimum output with slippage
        let slippage_factor = Decimal::from(10000 - quote.slippage_bps) / Decimal::from(10000);
        let min_amount_out: u64 = (Decimal::from(quote.out_amount) * slippage_factor)
            .try_into()
            .map_err(|_| FlowpilotError::Serialization("min_amount_out overflow".into()))?;

        // Get required bin arrays for the swap
        // For most swaps, 2-3 bin arrays are sufficient
        let max_arrays = 3;
        let bin_array_indices =
            Self::get_required_bin_array_indices(pool_state.active_id, is_x_to_y, max_arrays);

        // Derive bin array PDAs
        let bin_arrays: Vec<Pubkey> = bin_array_indices
            .iter()
            .map(|&idx| Self::derive_bin_array_pda(&pool_address, idx).0)
            .collect();

        debug!(
            pool = %pool_address,
            is_x_to_y,
            amount_in = quote.in_amount,
            min_amount_out,
            bin_arrays = bin_arrays.len(),
            active_id = pool_state.active_id,
            "building meteora swap instruction"
        );

        // Build the swap instruction
        let swap_ix = Self::build_swap_instruction(
            &pool_address,
            &reserve_x,
            &reserve_y,
            &user_token_in,
            &user_token_out,
            user_pubkey,
            &bin_arrays,
            quote.in_amount,
            min_amount_out,
            is_x_to_y,
        )?;

        Ok(vec![swap_ix])
    }

    async fn get_pool_state(&self, pool_address: &Pubkey) -> Result<PoolState, FlowpilotError> {
        let dlmm = self.get_dlmm_state(pool_address).await?;

        Ok(PoolState {
            protocol: DexProtocol::Meteora,
            pool_address: *pool_address,
            token_a_mint: dlmm.token_x_mint,
            token_b_mint: dlmm.token_y_mint,
            reserve_a: dlmm.reserve_x_amount,
            reserve_b: dlmm.reserve_y_amount,
            price_a_in_b: dlmm.price_x_in_y(),
            price_b_in_a: dlmm.price_y_in_x(),
            fee_bps: dlmm.current_fee_bps,
            liquidity: (dlmm.reserve_x_amount as u128)
                .saturating_mul(dlmm.reserve_y_amount as u128),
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
            .filter(|(_, x, y)| (x == token_a && y == token_b) || (x == token_b && y == token_a))
            .map(|(pool, x, y)| PoolInfo {
                pool_address: *pool,
                protocol: DexProtocol::Meteora,
                token_a_mint: *x,
                token_b_mint: *y,
                fee_bps: Decimal::new(10, 2), // 10 bps base fee estimate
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
        assert_eq!(DexProtocol::Meteora.to_string(), "Meteora");
    }

    #[test]
    fn test_price_from_active_id_zero() {
        let state = MeteoraDlmmState {
            pool_address: Pubkey::new_unique(),
            token_x_mint: Pubkey::new_unique(),
            token_y_mint: Pubkey::new_unique(),
            reserve_x: Pubkey::new_unique(),
            reserve_y: Pubkey::new_unique(),
            active_id: 0,
            bin_step: 100, // 1%
            base_fee_bps: 10,
            current_fee_bps: dec!(10),
            reserve_x_amount: 1_000_000,
            reserve_y_amount: 1_000_000,
        };
        assert_eq!(state.price_x_in_y(), Decimal::ONE);
    }

    #[test]
    fn test_price_from_positive_active_id() {
        let state = MeteoraDlmmState {
            pool_address: Pubkey::new_unique(),
            token_x_mint: Pubkey::new_unique(),
            token_y_mint: Pubkey::new_unique(),
            reserve_x: Pubkey::new_unique(),
            reserve_y: Pubkey::new_unique(),
            active_id: 1,
            bin_step: 100, // 1%
            base_fee_bps: 10,
            current_fee_bps: dec!(10),
            reserve_x_amount: 1_000_000,
            reserve_y_amount: 1_000_000,
        };
        // (1 + 0.01)^1 = 1.01
        assert_eq!(state.price_x_in_y(), dec!(1.01));
    }

    #[test]
    fn test_price_from_negative_active_id() {
        let state = MeteoraDlmmState {
            pool_address: Pubkey::new_unique(),
            token_x_mint: Pubkey::new_unique(),
            token_y_mint: Pubkey::new_unique(),
            reserve_x: Pubkey::new_unique(),
            reserve_y: Pubkey::new_unique(),
            active_id: -1,
            bin_step: 100, // 1%
            base_fee_bps: 10,
            current_fee_bps: dec!(10),
            reserve_x_amount: 1_000_000,
            reserve_y_amount: 1_000_000,
        };
        // 1 / (1.01)^1 = 0.99009900...
        let price = state.price_x_in_y();
        assert!(price > dec!(0.99) && price < dec!(1.0));
    }

    #[test]
    fn test_price_inverse() {
        let state = MeteoraDlmmState {
            pool_address: Pubkey::new_unique(),
            token_x_mint: Pubkey::new_unique(),
            token_y_mint: Pubkey::new_unique(),
            reserve_x: Pubkey::new_unique(),
            reserve_y: Pubkey::new_unique(),
            active_id: 2,
            bin_step: 100,
            base_fee_bps: 10,
            current_fee_bps: dec!(10),
            reserve_x_amount: 1_000_000,
            reserve_y_amount: 1_000_000,
        };
        let price_xy = state.price_x_in_y();
        let price_yx = state.price_y_in_x();
        // price_xy * price_yx should be approximately 1
        let product = price_xy * price_yx;
        assert!(product > dec!(0.9999) && product < dec!(1.0001));
    }

    #[test]
    fn test_parse_pubkey_valid() {
        let mut data = vec![0u8; 64];
        data[0..32].copy_from_slice(&[42u8; 32]);
        let pk = parse_pubkey(&data, 0).unwrap();
        assert_eq!(pk, Pubkey::from([42u8; 32]));
    }

    #[test]
    fn test_parse_pubkey_short_data() {
        let data = vec![0u8; 10];
        assert!(parse_pubkey(&data, 0).is_err());
    }

    #[test]
    fn test_parse_token_balance_valid() {
        let mut data = vec![0u8; 165];
        let amount: u64 = 12_345_678;
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        assert_eq!(parse_token_balance(&data).unwrap(), 12_345_678);
    }

    #[test]
    fn test_program_id() {
        let program_id = MeteoraAdapter::program_id();
        assert_eq!(program_id.to_string(), METEORA_DLMM_PROGRAM);
    }

    #[test]
    fn test_bin_id_to_array_index_positive() {
        // Bin IDs 0-69 should be in array 0
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(0), 0);
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(1), 0);
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(69), 0);
        // Bin IDs 70-139 should be in array 1
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(70), 1);
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(139), 1);
        // Bin ID 140 should be in array 2
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(140), 2);
    }

    #[test]
    fn test_bin_id_to_array_index_negative() {
        // Bin IDs -70 to -1 should be in array -1
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(-1), -1);
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(-70), -1);
        // Bin IDs -140 to -71 should be in array -2
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(-71), -2);
        assert_eq!(MeteoraAdapter::bin_id_to_array_index(-140), -2);
    }

    #[test]
    fn test_get_required_bin_array_indices_x_to_y() {
        // X to Y swaps move price down (to lower bin IDs)
        let indices = MeteoraAdapter::get_required_bin_array_indices(100, true, 3);
        assert_eq!(indices.len(), 3);
        assert_eq!(indices[0], 1); // active array (100 / 70 = 1)
        assert_eq!(indices[1], 0); // one array lower
        assert_eq!(indices[2], -1); // two arrays lower
    }

    #[test]
    fn test_get_required_bin_array_indices_y_to_x() {
        // Y to X swaps move price up (to higher bin IDs)
        let indices = MeteoraAdapter::get_required_bin_array_indices(100, false, 3);
        assert_eq!(indices.len(), 3);
        assert_eq!(indices[0], 1); // active array (100 / 70 = 1)
        assert_eq!(indices[1], 2); // one array higher
        assert_eq!(indices[2], 3); // two arrays higher
    }

    #[test]
    fn test_derive_bin_array_pda() {
        let lb_pair = Pubkey::new_unique();
        let (pda, _bump) = MeteoraAdapter::derive_bin_array_pda(&lb_pair, 0);
        assert!(!pda.is_on_curve());
    }

    #[test]
    fn test_derive_oracle_pda() {
        let lb_pair = Pubkey::new_unique();
        let (pda, _bump) = MeteoraAdapter::derive_oracle_pda(&lb_pair);
        assert!(!pda.is_on_curve());
    }

    #[test]
    fn test_derive_event_authority_pda() {
        let (pda, _bump) = MeteoraAdapter::derive_event_authority_pda();
        assert!(!pda.is_on_curve());
    }

    #[test]
    fn test_build_swap_instruction() {
        let lb_pair = Pubkey::new_unique();
        let reserve_x = Pubkey::new_unique();
        let reserve_y = Pubkey::new_unique();
        let user_token_in = Pubkey::new_unique();
        let user_token_out = Pubkey::new_unique();
        let user_pubkey = Pubkey::new_unique();
        let bin_arrays = vec![Pubkey::new_unique(), Pubkey::new_unique()];

        let result = MeteoraAdapter::build_swap_instruction(
            &lb_pair,
            &reserve_x,
            &reserve_y,
            &user_token_in,
            &user_token_out,
            &user_pubkey,
            &bin_arrays,
            1_000_000,
            990_000,
            true, // X to Y
        );

        assert!(result.is_ok());
        let ix = result.unwrap();
        assert_eq!(ix.program_id, MeteoraAdapter::program_id());
        // 13 base accounts + 2 bin arrays = 15
        assert_eq!(ix.accounts.len(), 15);
        // discriminator (8) + amount_in (8) + min_amount_out (8) + swap_for_y (1) = 25
        assert_eq!(ix.data.len(), 25);
        // Check swap_for_y flag is 1 (true)
        assert_eq!(ix.data[24], 1);
    }

    #[test]
    fn test_build_swap_instruction_y_to_x() {
        let lb_pair = Pubkey::new_unique();
        let reserve_x = Pubkey::new_unique();
        let reserve_y = Pubkey::new_unique();
        let user_token_in = Pubkey::new_unique();
        let user_token_out = Pubkey::new_unique();
        let user_pubkey = Pubkey::new_unique();
        let bin_arrays = vec![Pubkey::new_unique()];

        let result = MeteoraAdapter::build_swap_instruction(
            &lb_pair,
            &reserve_x,
            &reserve_y,
            &user_token_in,
            &user_token_out,
            &user_pubkey,
            &bin_arrays,
            500_000,
            495_000,
            false, // Y to X
        );

        assert!(result.is_ok());
        let ix = result.unwrap();
        // Check swap_for_y flag is 0 (false)
        assert_eq!(ix.data[24], 0);
    }

    #[test]
    fn test_instruction_discriminator_length() {
        assert_eq!(instruction_discriminator::SWAP.len(), 8);
    }
}
