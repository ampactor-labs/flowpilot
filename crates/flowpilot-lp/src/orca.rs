//! Orca Whirlpool client for reading positions and pool state.
//!
//! Note: Instruction builders require many parameters to match Solana program account layouts.
#![allow(clippy::too_many_arguments)]

use crate::rebalance::tick_to_price;
use crate::types::{LPPosition, PoolInfo, PositionStatus, Protocol};
use async_trait::async_trait;
use chrono::Utc;
use flowpilot_solana::{SolanaClient, TransactionBuilder, Wallet};
use rust_decimal::Decimal;
use solana_client::rpc_client::RpcClient;
use solana_client::rpc_config::CommitmentConfig;
use solana_client::rpc_request::TokenAccountsFilter;
use solana_sdk::account::Account;
use solana_sdk::{
    instruction::{AccountMeta, Instruction},
    pubkey::Pubkey,
    signer::{Signer, keypair::Keypair},
    sysvar,
    transaction::Transaction,
};

use spl_associated_token_account::get_associated_token_address;
use std::str::FromStr;
use std::sync::Arc;
use thiserror::Error;
use tracing::{debug, info};

/// Orca Whirlpool program ID (mainnet)
pub const WHIRLPOOL_PROGRAM_ID: &str = "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc";

/// SPL Token program ID
pub const TOKEN_PROGRAM_ID: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";

/// SPL Associated Token Account program ID
pub const ASSOCIATED_TOKEN_PROGRAM_ID: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";

/// System Program ID
pub const SYSTEM_PROGRAM_ID: Pubkey = solana_sdk::pubkey!("11111111111111111111111111111111");

/// Memo program ID
pub const MEMO_PROGRAM_ID: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";

/// Whirlpool instruction discriminators
mod instruction_discriminator {
    /// open_position instruction discriminator
    pub const OPEN_POSITION: [u8; 8] = [0x87, 0x80, 0x2f, 0x4d, 0x0b, 0xa3, 0x6e, 0x59];
    /// increase_liquidity instruction discriminator
    pub const INCREASE_LIQUIDITY: [u8; 8] = [0x2e, 0x9c, 0xf3, 0x76, 0x0d, 0xc7, 0x61, 0xe3];
    /// decrease_liquidity instruction discriminator (reserved for future use)
    #[allow(dead_code)]
    pub const DECREASE_LIQUIDITY: [u8; 8] = [0xa0, 0x26, 0xd0, 0x6f, 0x68, 0x5b, 0x2c, 0x01];
    /// close_position instruction discriminator (reserved for future use)
    #[allow(dead_code)]
    pub const CLOSE_POSITION: [u8; 8] = [0x7b, 0x86, 0x51, 0x0f, 0x0f, 0x0e, 0xfc, 0x7a];
    /// update_fees_and_rewards instruction discriminator
    pub const UPDATE_FEES_AND_REWARDS: [u8; 8] = [154, 230, 250, 13, 236, 209, 75, 223];
    /// collect_fees_v2 instruction discriminator
    pub const COLLECT_FEES_V2: [u8; 8] = [207, 117, 95, 191, 229, 180, 226, 15];
}

/// Tick array size (number of ticks per array)
const TICK_ARRAY_SIZE: i32 = 88;

#[derive(Debug, Error)]
pub enum OrcaError {
    #[error("RPC error: {0}")]
    Rpc(String),
    #[error("Position not found: {0}")]
    PositionNotFound(String),
    #[error("Pool not found: {0}")]
    PoolNotFound(String),
    #[error("Invalid account data: {0}")]
    InvalidAccountData(String),
    #[error("Deserialization error: {0}")]
    Deserialization(String),
    #[error("Transaction error: {0}")]
    Transaction(String),
    #[error("Invalid pubkey: {0}")]
    InvalidPubkey(String),
}

pub type OrcaResult<T> = Result<T, OrcaError>;

/// Trait for reading LP positions from a protocol.
#[async_trait]
pub trait PositionReader: Send + Sync {
    /// Get a single position by its address.
    async fn get_position(&self, position_address: &str) -> OrcaResult<LPPosition>;

    /// Get all positions for a wallet.
    async fn get_positions_for_wallet(&self, wallet: &str) -> OrcaResult<Vec<LPPosition>>;

    /// Get pool state by pool address.
    async fn get_pool_state(&self, pool_address: &str) -> OrcaResult<PoolInfo>;
}

/// Whirlpool state parsed from on-chain account.
#[derive(Debug, Clone)]
pub struct WhirlpoolState {
    pub tick_spacing: i32,
    pub fee_rate: u16,
    pub liquidity: u128,
    pub sqrt_price: u128,
    pub tick_current_index: i32,
    pub token_mint_a: Pubkey,
    pub token_mint_b: Pubkey,
    pub token_vault_a: Pubkey,
    pub token_vault_b: Pubkey,
}

/// Position state parsed from on-chain account.
#[derive(Debug, Clone)]
pub struct PositionState {
    pub whirlpool: Pubkey,
    pub position_mint: Pubkey,
    pub liquidity: u128,
    pub tick_lower_index: i32,
    pub tick_upper_index: i32,
    pub fee_owed_a: u64,
    pub fee_owed_b: u64,
}

/// Result of building an open position transaction.
#[derive(Debug)]
pub struct OpenPositionResult {
    /// The unsigned transaction to open the position.
    pub transaction: Transaction,
    /// The keypair for the position mint (must be included when signing).
    pub position_mint_keypair: Keypair,
    /// The derived position PDA address.
    pub position_address: Pubkey,
    /// The position token account address.
    pub position_token_account: Pubkey,
}

/// Estimated fees for a position.
#[derive(Debug, Clone)]
pub struct EstimatedFees {
    /// Fees owed in token A (raw units, not adjusted for decimals).
    pub fee_owed_a: u64,
    /// Fees owed in token B (raw units, not adjusted for decimals).
    pub fee_owed_b: u64,
    /// Token A mint address.
    pub token_mint_a: Pubkey,
    /// Token B mint address.
    pub token_mint_b: Pubkey,
}

/// Result of building a collect fees transaction.
#[derive(Debug)]
pub struct CollectFeesResult {
    /// The unsigned transaction to collect fees.
    pub transaction: Transaction,
    /// Estimated fees that will be collected.
    pub estimated_fees: EstimatedFees,
}

/// Result of building an increase liquidity transaction.
#[derive(Debug)]
pub struct IncreaseLiquidityResult {
    /// The unsigned transaction to increase liquidity.
    pub transaction: Transaction,
    /// Amount of liquidity being added.
    pub liquidity_amount: u128,
    /// Maximum token A to spend (for slippage protection).
    pub token_max_a: u64,
    /// Maximum token B to spend (for slippage protection).
    pub token_max_b: u64,
}

/// Result of building a decrease liquidity transaction.
#[derive(Debug)]
pub struct DecreaseLiquidityResult {
    /// The unsigned transaction to decrease liquidity.
    pub transaction: Transaction,
    /// Amount of liquidity being removed.
    pub liquidity_amount: u128,
    /// Minimum token A expected (for slippage protection).
    pub token_min_a: u64,
    /// Minimum token B expected (for slippage protection).
    pub token_min_b: u64,
}

/// Result of building a close position transaction.
#[derive(Debug)]
pub struct ClosePositionResult {
    /// The unsigned transaction to close the position.
    /// This transaction includes: update_fees_and_rewards, collect_fees, decrease_liquidity (if any), and close_position.
    pub transaction: Transaction,
    /// The position being closed.
    pub position_address: Pubkey,
    /// The position mint (NFT) being burned.
    pub position_mint: Pubkey,
}

/// Client for interacting with Orca Whirlpools.
pub struct OrcaClient {
    rpc_url: String,
    rpc: Arc<RpcClient>,
    solana: Option<SolanaClient>,
}

impl OrcaClient {
    /// Create a new Orca client with the given RPC URL.
    pub fn new(rpc_url: impl Into<String>) -> Self {
        let url = rpc_url.into();
        let rpc = Arc::new(RpcClient::new_with_commitment(
            url.clone(),
            CommitmentConfig::confirmed(),
        ));
        Self {
            rpc_url: url,
            rpc,
            solana: None,
        }
    }

    /// Create a new Orca client with a SolanaClient for transaction building.
    pub fn with_solana_client(rpc_url: impl Into<String>, solana: SolanaClient) -> Self {
        let url = rpc_url.into();
        let rpc = Arc::new(RpcClient::new_with_commitment(
            url.clone(),
            CommitmentConfig::confirmed(),
        ));
        Self {
            rpc_url: url,
            rpc,
            solana: Some(solana),
        }
    }

    /// Get the RPC URL this client is connected to.
    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    /// Get a reference to the inner SolanaClient if available.
    pub fn solana(&self) -> Option<&SolanaClient> {
        self.solana.as_ref()
    }

    /// Calculate the square root of a Decimal using Newton-Raphson.
    fn decimal_sqrt(value: Decimal) -> Decimal {
        if value <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let mut guess = value / Decimal::TWO;
        for _ in 0..20 {
            let new_guess = (guess + value / guess) / Decimal::TWO;
            if (new_guess - guess).abs() < Decimal::new(1, 12) {
                return new_guess;
            }
            guess = new_guess;
        }
        guess
    }

    /// Calculate token amounts for a position given its liquidity and tick range.
    fn calculate_position_amounts(
        liquidity: u128,
        tick_lower: i32,
        tick_upper: i32,
        current_tick: i32,
        current_price: Decimal,
        decimals_a: u8,
        decimals_b: u8,
    ) -> (Decimal, Decimal) {
        if liquidity == 0 {
            return (Decimal::ZERO, Decimal::ZERO);
        }

        let price_lower = tick_to_price(tick_lower);
        let price_upper = tick_to_price(tick_upper);
        let liquidity_dec = Decimal::from(liquidity);

        let (amount_a, amount_b) = if current_tick < tick_lower {
            let sqrt_price_lower = Self::decimal_sqrt(price_lower);
            let sqrt_price_upper = Self::decimal_sqrt(price_upper);
            let amount_a = if sqrt_price_upper > sqrt_price_lower {
                liquidity_dec * (sqrt_price_upper - sqrt_price_lower)
                    / (sqrt_price_lower * sqrt_price_upper)
            } else {
                Decimal::ZERO
            };
            (amount_a, Decimal::ZERO)
        } else if current_tick >= tick_upper {
            let sqrt_price_lower = Self::decimal_sqrt(price_lower);
            let sqrt_price_upper = Self::decimal_sqrt(price_upper);
            let amount_b = liquidity_dec * (sqrt_price_upper - sqrt_price_lower);
            (Decimal::ZERO, amount_b)
        } else {
            let sqrt_price = Self::decimal_sqrt(current_price);
            let sqrt_price_lower = Self::decimal_sqrt(price_lower);
            let sqrt_price_upper = Self::decimal_sqrt(price_upper);

            let amount_a = if sqrt_price > sqrt_price_lower && sqrt_price_upper > sqrt_price {
                liquidity_dec * (sqrt_price_upper - sqrt_price) / (sqrt_price * sqrt_price_upper)
            } else {
                Decimal::ZERO
            };

            let amount_b = if sqrt_price > sqrt_price_lower {
                liquidity_dec * (sqrt_price - sqrt_price_lower)
            } else {
                Decimal::ZERO
            };

            (amount_a, amount_b)
        };

        let scale_a = Decimal::from(10u64.pow(decimals_a as u32));
        let scale_b = Decimal::from(10u64.pow(decimals_b as u32));

        (amount_a / scale_a, amount_b / scale_b)
    }

    /// Convert a PositionState and WhirlpoolState to our LPPosition type.
    fn convert_to_lp_position(
        position_mint: &Pubkey,
        position: &PositionState,
        pool: &WhirlpoolState,
        pool_address: &Pubkey,
        owner: &str,
    ) -> LPPosition {
        let price_lower = tick_to_price(position.tick_lower_index);
        let price_upper = tick_to_price(position.tick_upper_index);

        let sqrt_price_f64 = pool.sqrt_price as f64 / (1u128 << 64) as f64;
        let price_f64 = sqrt_price_f64 * sqrt_price_f64;
        let current_price = Decimal::try_from(price_f64).unwrap_or(Decimal::ONE);

        let in_range = pool.tick_current_index >= position.tick_lower_index
            && pool.tick_current_index <= position.tick_upper_index;

        let status = if in_range {
            PositionStatus::Active
        } else {
            PositionStatus::OutOfRange
        };

        let decimals_a = 9u8;
        let decimals_b = 6u8;
        let (token_a_amount, token_b_amount) = Self::calculate_position_amounts(
            position.liquidity,
            position.tick_lower_index,
            position.tick_upper_index,
            pool.tick_current_index,
            current_price,
            decimals_a,
            decimals_b,
        );

        let fees_a_unclaimed =
            Decimal::from(position.fee_owed_a) / Decimal::from(10u64.pow(decimals_a as u32));
        let fees_b_unclaimed =
            Decimal::from(position.fee_owed_b) / Decimal::from(10u64.pow(decimals_b as u32));

        let now = Utc::now();

        LPPosition {
            id: position_mint.to_string(),
            protocol: Protocol::Orca,
            pool_address: pool_address.to_string(),
            owner: owner.to_string(),
            status,
            tick_lower: position.tick_lower_index,
            tick_upper: position.tick_upper_index,
            price_lower,
            price_upper,
            liquidity: Decimal::from(position.liquidity),
            token_a_amount,
            token_b_amount,
            fees_a_unclaimed,
            fees_b_unclaimed,
            fees_a_total: fees_a_unclaimed,
            fees_b_total: fees_b_unclaimed,
            token_a_deposited: token_a_amount,
            token_b_deposited: token_b_amount,
            entry_price: current_price,
            created_at: now,
            updated_at: now,
        }
    }

    /// Convert a WhirlpoolState to our PoolInfo type.
    fn convert_to_pool_info(address: &Pubkey, pool: &WhirlpoolState) -> PoolInfo {
        let sqrt_price_f64 = pool.sqrt_price as f64 / (1u128 << 64) as f64;
        let price_f64 = sqrt_price_f64 * sqrt_price_f64;
        let current_price = Decimal::try_from(price_f64).unwrap_or(Decimal::ONE);
        let fee_rate_bps = pool.fee_rate as u32 / 100;

        PoolInfo {
            address: address.to_string(),
            protocol: Protocol::Orca,
            token_a_mint: pool.token_mint_a.to_string(),
            token_b_mint: pool.token_mint_b.to_string(),
            token_a_symbol: String::new(),
            token_b_symbol: String::new(),
            token_a_decimals: 9,
            token_b_decimals: 6,
            current_price,
            current_tick: pool.tick_current_index,
            tick_spacing: pool.tick_spacing,
            fee_rate_bps,
            tvl_usd: None,
            volume_24h_usd: None,
            fetched_at: Utc::now(),
        }
    }

    /// Fetch pool state by address using the internal RPC client.
    async fn fetch_pool_state_rpc(&self, pool_address: &Pubkey) -> OrcaResult<WhirlpoolState> {
        let rpc = self.rpc.clone();
        let addr = *pool_address;

        let account = tokio::task::spawn_blocking(move || rpc.get_account(&addr))
            .await
            .map_err(|e| OrcaError::Rpc(format!("task join error: {e}")))?
            .map_err(|e| OrcaError::PoolNotFound(format!("failed to fetch pool: {e}")))?;

        Self::parse_whirlpool_state(&account.data)
    }

    /// Fetch position state by address using the internal RPC client.
    async fn fetch_position_state_rpc(
        &self,
        position_address: &Pubkey,
    ) -> OrcaResult<PositionState> {
        let rpc = self.rpc.clone();
        let addr = *position_address;

        let account = tokio::task::spawn_blocking(move || rpc.get_account(&addr))
            .await
            .map_err(|e| OrcaError::Rpc(format!("task join error: {e}")))?
            .map_err(|e| OrcaError::PositionNotFound(format!("failed to fetch position: {e}")))?;

        Self::parse_position_state(&account.data)
    }

    /// Get the Whirlpool program ID as a Pubkey.
    pub fn whirlpool_program_id() -> Pubkey {
        Pubkey::from_str(WHIRLPOOL_PROGRAM_ID).expect("valid program id")
    }

    /// Derive the position PDA for a given position mint.
    pub fn derive_position_pda(position_mint: &Pubkey) -> (Pubkey, u8) {
        Pubkey::find_program_address(
            &[b"position", position_mint.as_ref()],
            &Self::whirlpool_program_id(),
        )
    }

    /// Derive the tick array PDA for a given whirlpool and start tick index.
    pub fn derive_tick_array_pda(whirlpool: &Pubkey, start_tick_index: i32) -> (Pubkey, u8) {
        Pubkey::find_program_address(
            &[
                b"tick_array",
                whirlpool.as_ref(),
                start_tick_index.to_string().as_bytes(),
            ],
            &Self::whirlpool_program_id(),
        )
    }

    /// Calculate the start tick index for a tick array containing the given tick.
    pub fn get_tick_array_start_index(tick_index: i32, tick_spacing: i32) -> i32 {
        let ticks_per_array = TICK_ARRAY_SIZE * tick_spacing;
        let mut start = tick_index / ticks_per_array * ticks_per_array;
        if tick_index < 0 && tick_index % ticks_per_array != 0 {
            start -= ticks_per_array;
        }
        start
    }

    /// Build a transaction to open a new liquidity position.
    ///
    /// # Arguments
    /// * `pool` - The Whirlpool pool address
    /// * `lower_tick` - Lower tick of the position range
    /// * `upper_tick` - Upper tick of the position range
    /// * `liquidity_amount` - Amount of liquidity to provide (0 for just opening position)
    /// * `wallet` - The wallet that will own the position
    ///
    /// # Returns
    /// An OpenPositionResult containing the unsigned transaction and position mint keypair
    pub async fn open_position(
        &self,
        pool: &Pubkey,
        lower_tick: i32,
        upper_tick: i32,
        liquidity_amount: u64,
        wallet: &Wallet,
    ) -> OrcaResult<OpenPositionResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Create a new keypair for the position mint
        let position_mint_keypair = Keypair::new();
        let position_mint_pubkey = position_mint_keypair.pubkey();

        // Derive the position PDA
        let (position_pda, position_bump) = Self::derive_position_pda(&position_mint_pubkey);

        // Derive the position token account (ATA for the wallet)
        let position_token_account =
            get_associated_token_address(&wallet.pubkey(), &position_mint_pubkey);

        // Get tick spacing from pool state
        let pool_state = self.get_whirlpool_state(pool).await?;
        let tick_spacing = pool_state.tick_spacing;

        // Calculate tick array start indices
        let lower_tick_array_start = Self::get_tick_array_start_index(lower_tick, tick_spacing);
        let upper_tick_array_start = Self::get_tick_array_start_index(upper_tick, tick_spacing);

        // Derive tick array PDAs
        let (lower_tick_array, _) = Self::derive_tick_array_pda(pool, lower_tick_array_start);
        let (upper_tick_array, _) = Self::derive_tick_array_pda(pool, upper_tick_array_start);

        // Build the open position instruction
        let open_position_ix = Self::build_open_position_instruction(
            pool,
            &wallet.pubkey(),
            &position_mint_pubkey,
            &position_pda,
            &position_token_account,
            lower_tick,
            upper_tick,
            position_bump,
        )?;

        let mut instructions = vec![open_position_ix];

        // If liquidity_amount > 0, also build increase_liquidity instruction
        if liquidity_amount > 0 {
            let token_owner_account_a =
                get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_a);
            let token_owner_account_b =
                get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_b);

            let increase_liquidity_ix = Self::build_increase_liquidity_instruction(
                pool,
                &position_pda,
                &position_token_account,
                &token_owner_account_a,
                &token_owner_account_b,
                &pool_state.token_vault_a,
                &pool_state.token_vault_b,
                &lower_tick_array,
                &upper_tick_array,
                &wallet.pubkey(),
                liquidity_amount as u128,
                u64::MAX, // token_max_a - set to max for simplicity
                u64::MAX, // token_max_b - set to max for simplicity
            )?;

            instructions.push(increase_liquidity_ix);
        }

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the transaction
        let transaction = TransactionBuilder::new()
            .add_instructions(instructions)
            .set_compute_units(400_000) // Open position needs substantial compute
            .build_unsigned(&wallet.pubkey(), recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        info!(
            pool = %pool,
            lower_tick = lower_tick,
            upper_tick = upper_tick,
            position_mint = %position_mint_pubkey,
            liquidity_amount = liquidity_amount,
            "open position transaction built"
        );

        Ok(OpenPositionResult {
            transaction,
            position_mint_keypair,
            position_address: position_pda,
            position_token_account,
        })
    }

    /// Build the open_position instruction.
    fn build_open_position_instruction(
        whirlpool: &Pubkey,
        funder: &Pubkey,
        position_mint: &Pubkey,
        position: &Pubkey,
        position_token_account: &Pubkey,
        tick_lower_index: i32,
        tick_upper_index: i32,
        bump: u8,
    ) -> OrcaResult<Instruction> {
        let program_id = Self::whirlpool_program_id();
        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(e.to_string()))?;
        let associated_token_program = Pubkey::from_str(ASSOCIATED_TOKEN_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(e.to_string()))?;

        // Build instruction data
        // Format: discriminator (8) + bump (1) + tick_lower_index (4) + tick_upper_index (4)
        let mut data = Vec::with_capacity(17);
        data.extend_from_slice(&instruction_discriminator::OPEN_POSITION);
        data.push(bump);
        data.extend_from_slice(&tick_lower_index.to_le_bytes());
        data.extend_from_slice(&tick_upper_index.to_le_bytes());

        // Account metas for open_position instruction
        let accounts = vec![
            AccountMeta::new(*funder, true), // funder (signer, writable)
            AccountMeta::new_readonly(*funder, false), // owner
            AccountMeta::new(*position, false), // position (writable)
            AccountMeta::new(*position_mint, true), // position_mint (signer, writable)
            AccountMeta::new(*position_token_account, false), // position_token_account (writable)
            AccountMeta::new_readonly(*whirlpool, false), // whirlpool
            AccountMeta::new_readonly(token_program, false), // token_program
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false), // system_program
            AccountMeta::new_readonly(sysvar::rent::ID, false), // rent
            AccountMeta::new_readonly(associated_token_program, false), // associated_token_program
        ];

        Ok(Instruction {
            program_id,
            accounts,
            data,
        })
    }

    /// Build the increase_liquidity instruction.
    fn build_increase_liquidity_instruction(
        whirlpool: &Pubkey,
        position: &Pubkey,
        position_token_account: &Pubkey,
        token_owner_account_a: &Pubkey,
        token_owner_account_b: &Pubkey,
        token_vault_a: &Pubkey,
        token_vault_b: &Pubkey,
        tick_array_lower: &Pubkey,
        tick_array_upper: &Pubkey,
        position_authority: &Pubkey,
        liquidity_amount: u128,
        token_max_a: u64,
        token_max_b: u64,
    ) -> OrcaResult<Instruction> {
        let program_id = Self::whirlpool_program_id();
        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(e.to_string()))?;

        // Build instruction data
        // Format: discriminator (8) + liquidity_amount (16) + token_max_a (8) + token_max_b (8)
        let mut data = Vec::with_capacity(40);
        data.extend_from_slice(&instruction_discriminator::INCREASE_LIQUIDITY);
        data.extend_from_slice(&liquidity_amount.to_le_bytes());
        data.extend_from_slice(&token_max_a.to_le_bytes());
        data.extend_from_slice(&token_max_b.to_le_bytes());

        let accounts = vec![
            AccountMeta::new_readonly(*whirlpool, false), // whirlpool
            AccountMeta::new_readonly(token_program, false), // token_program
            AccountMeta::new_readonly(*position_authority, true), // position_authority (signer)
            AccountMeta::new(*position, false),           // position (writable)
            AccountMeta::new_readonly(*position_token_account, false), // position_token_account
            AccountMeta::new(*token_owner_account_a, false), // token_owner_account_a (writable)
            AccountMeta::new(*token_owner_account_b, false), // token_owner_account_b (writable)
            AccountMeta::new(*token_vault_a, false),      // token_vault_a (writable)
            AccountMeta::new(*token_vault_b, false),      // token_vault_b (writable)
            AccountMeta::new(*tick_array_lower, false),   // tick_array_lower (writable)
            AccountMeta::new(*tick_array_upper, false),   // tick_array_upper (writable)
        ];

        Ok(Instruction {
            program_id,
            accounts,
            data,
        })
    }

    /// Parse whirlpool state from account data.
    pub async fn get_whirlpool_state(&self, pool: &Pubkey) -> OrcaResult<WhirlpoolState> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        let data = solana
            .get_account_data(pool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        Self::parse_whirlpool_state(&data)
    }

    /// Parse whirlpool state from raw account data.
    pub fn parse_whirlpool_state(data: &[u8]) -> OrcaResult<WhirlpoolState> {
        if data.len() < 245 {
            return Err(OrcaError::InvalidAccountData(format!(
                "whirlpool data too short: {} bytes",
                data.len()
            )));
        }

        let tick_spacing = u16::from_le_bytes([data[41], data[42]]) as i32;
        let fee_rate = u16::from_le_bytes([data[45], data[46]]);
        let liquidity = u128::from_le_bytes(
            data[49..65]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("failed to parse liquidity".into()))?,
        );
        let sqrt_price = u128::from_le_bytes(
            data[65..81]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("failed to parse sqrt_price".into()))?,
        );
        let tick_current_index = i32::from_le_bytes(data[81..85].try_into().map_err(|_| {
            OrcaError::InvalidAccountData("failed to parse tick_current_index".into())
        })?);
        let token_mint_a = Pubkey::try_from(&data[101..133])
            .map_err(|_| OrcaError::InvalidAccountData("failed to parse token_mint_a".into()))?;
        let token_vault_a = Pubkey::try_from(&data[133..165])
            .map_err(|_| OrcaError::InvalidAccountData("failed to parse token_vault_a".into()))?;
        let token_mint_b = Pubkey::try_from(&data[181..213])
            .map_err(|_| OrcaError::InvalidAccountData("failed to parse token_mint_b".into()))?;
        let token_vault_b = Pubkey::try_from(&data[213..245])
            .map_err(|_| OrcaError::InvalidAccountData("failed to parse token_vault_b".into()))?;

        debug!(
            tick_spacing = tick_spacing,
            fee_rate = fee_rate,
            tick_current = tick_current_index,
            "parsed whirlpool state"
        );

        Ok(WhirlpoolState {
            tick_spacing,
            fee_rate,
            liquidity,
            sqrt_price,
            tick_current_index,
            token_mint_a,
            token_mint_b,
            token_vault_a,
            token_vault_b,
        })
    }

    /// Parse position state from raw account data.
    pub fn parse_position_state(data: &[u8]) -> OrcaResult<PositionState> {
        if data.len() < 144 {
            return Err(OrcaError::InvalidAccountData(format!(
                "position data too short: {} bytes",
                data.len()
            )));
        }

        let whirlpool = Pubkey::try_from(&data[8..40]).map_err(|_| {
            OrcaError::InvalidAccountData("failed to parse whirlpool pubkey".into())
        })?;
        let position_mint = Pubkey::try_from(&data[40..72]).map_err(|_| {
            OrcaError::InvalidAccountData("failed to parse position_mint pubkey".into())
        })?;
        let liquidity = u128::from_le_bytes(
            data[72..88]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("failed to parse liquidity".into()))?,
        );
        let tick_lower_index = i32::from_le_bytes(data[88..92].try_into().map_err(|_| {
            OrcaError::InvalidAccountData("failed to parse tick_lower_index".into())
        })?);
        let tick_upper_index = i32::from_le_bytes(data[92..96].try_into().map_err(|_| {
            OrcaError::InvalidAccountData("failed to parse tick_upper_index".into())
        })?);
        let fee_owed_a = u64::from_le_bytes(
            data[112..120]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("failed to parse fee_owed_a".into()))?,
        );
        let fee_owed_b = u64::from_le_bytes(
            data[136..144]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("failed to parse fee_owed_b".into()))?,
        );

        Ok(PositionState {
            whirlpool,
            position_mint,
            liquidity,
            tick_lower_index,
            tick_upper_index,
            fee_owed_a,
            fee_owed_b,
        })
    }

    /// Estimate the fees that can be collected from a position.
    ///
    /// # Arguments
    /// * `position_address` - The position PDA address
    ///
    /// # Returns
    /// EstimatedFees containing the current fee_owed_a and fee_owed_b values
    ///
    /// # Note
    /// The fees returned are the currently recorded values. To get accurate
    /// fees including accrued but not yet recorded fees, call `update_fees_and_rewards`
    /// first (which happens automatically in `collect_fees`).
    pub async fn estimate_fees(&self, position_address: &Pubkey) -> OrcaResult<EstimatedFees> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data to get token mints
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        debug!(
            position = %position_address,
            fee_owed_a = position_state.fee_owed_a,
            fee_owed_b = position_state.fee_owed_b,
            "estimated fees for position"
        );

        Ok(EstimatedFees {
            fee_owed_a: position_state.fee_owed_a,
            fee_owed_b: position_state.fee_owed_b,
            token_mint_a: pool_state.token_mint_a,
            token_mint_b: pool_state.token_mint_b,
        })
    }

    /// Build a transaction to collect fees from a position.
    ///
    /// This builds a transaction with two instructions:
    /// 1. `update_fees_and_rewards` - Updates the position's fee accumulators
    /// 2. `collect_fees_v2` - Collects the fees to the wallet's token accounts
    ///
    /// # Arguments
    /// * `position_address` - The position PDA address
    /// * `position_mint` - The position's NFT mint address
    /// * `wallet` - The wallet that owns the position and will receive fees
    ///
    /// # Returns
    /// CollectFeesResult containing the unsigned transaction and estimated fees
    pub async fn collect_fees(
        &self,
        position_address: &Pubkey,
        position_mint: &Pubkey,
        wallet: &Wallet,
    ) -> OrcaResult<CollectFeesResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        // Calculate tick array addresses
        let lower_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_lower_index,
            pool_state.tick_spacing,
        );
        let upper_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_upper_index,
            pool_state.tick_spacing,
        );

        let (tick_array_lower, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, lower_tick_array_start);
        let (tick_array_upper, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, upper_tick_array_start);

        // Get wallet's token accounts (ATAs)
        let token_owner_account_a =
            get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_a);
        let token_owner_account_b =
            get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_b);

        // Get position token account (ATA for position NFT)
        let position_token_account = get_associated_token_address(&wallet.pubkey(), position_mint);

        // Build update_fees_and_rewards instruction
        let update_fees_ix = Self::build_update_fees_and_rewards_instruction(
            &position_state.whirlpool,
            position_address,
            &tick_array_lower,
            &tick_array_upper,
        )?;

        // Build collect_fees_v2 instruction
        let collect_fees_ix = Self::build_collect_fees_v2_instruction(
            &position_state.whirlpool,
            &wallet.pubkey(),
            position_address,
            &position_token_account,
            &pool_state.token_mint_a,
            &pool_state.token_mint_b,
            &token_owner_account_a,
            &pool_state.token_vault_a,
            &token_owner_account_b,
            &pool_state.token_vault_b,
        )?;

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the transaction
        let transaction = TransactionBuilder::new()
            .add_instruction(update_fees_ix)
            .add_instruction(collect_fees_ix)
            .set_compute_units(200_000)
            .build_unsigned(&wallet.pubkey(), recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        let estimated_fees = EstimatedFees {
            fee_owed_a: position_state.fee_owed_a,
            fee_owed_b: position_state.fee_owed_b,
            token_mint_a: pool_state.token_mint_a,
            token_mint_b: pool_state.token_mint_b,
        };

        info!(
            position = %position_address,
            fee_owed_a = position_state.fee_owed_a,
            fee_owed_b = position_state.fee_owed_b,
            "collect fees transaction built"
        );

        Ok(CollectFeesResult {
            transaction,
            estimated_fees,
        })
    }

    /// Build the update_fees_and_rewards instruction.
    fn build_update_fees_and_rewards_instruction(
        whirlpool: &Pubkey,
        position: &Pubkey,
        tick_array_lower: &Pubkey,
        tick_array_upper: &Pubkey,
    ) -> OrcaResult<Instruction> {
        let program_id = Self::whirlpool_program_id();

        // Build instruction data (just the discriminator)
        let data = instruction_discriminator::UPDATE_FEES_AND_REWARDS.to_vec();

        let accounts = vec![
            AccountMeta::new(*whirlpool, false), // whirlpool (writable)
            AccountMeta::new(*position, false),  // position (writable)
            AccountMeta::new_readonly(*tick_array_lower, false), // tick_array_lower
            AccountMeta::new_readonly(*tick_array_upper, false), // tick_array_upper
        ];

        Ok(Instruction {
            program_id,
            accounts,
            data,
        })
    }

    /// Build the collect_fees_v2 instruction.
    fn build_collect_fees_v2_instruction(
        whirlpool: &Pubkey,
        position_authority: &Pubkey,
        position: &Pubkey,
        position_token_account: &Pubkey,
        token_mint_a: &Pubkey,
        token_mint_b: &Pubkey,
        token_owner_account_a: &Pubkey,
        token_vault_a: &Pubkey,
        token_owner_account_b: &Pubkey,
        token_vault_b: &Pubkey,
    ) -> OrcaResult<Instruction> {
        let program_id = Self::whirlpool_program_id();
        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(e.to_string()))?;
        let memo_program = Pubkey::from_str(MEMO_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(e.to_string()))?;

        // Build instruction data
        // Format: discriminator (8) + remaining_accounts_info (Option<RemainingAccountsInfo>)
        // For simple case with no transfer hooks, remaining_accounts_info is None (serialized as 0)
        let mut data = Vec::with_capacity(9);
        data.extend_from_slice(&instruction_discriminator::COLLECT_FEES_V2);
        data.push(0); // Option::None for remaining_accounts_info

        let accounts = vec![
            AccountMeta::new_readonly(*whirlpool, false), // whirlpool
            AccountMeta::new_readonly(*position_authority, true), // position_authority (signer)
            AccountMeta::new(*position, false),           // position (writable)
            AccountMeta::new_readonly(*position_token_account, false), // position_token_account
            AccountMeta::new_readonly(*token_mint_a, false), // token_mint_a
            AccountMeta::new_readonly(*token_mint_b, false), // token_mint_b
            AccountMeta::new(*token_owner_account_a, false), // token_owner_account_a (writable)
            AccountMeta::new(*token_vault_a, false),      // token_vault_a (writable)
            AccountMeta::new(*token_owner_account_b, false), // token_owner_account_b (writable)
            AccountMeta::new(*token_vault_b, false),      // token_vault_b (writable)
            AccountMeta::new_readonly(token_program, false), // token_program_a
            AccountMeta::new_readonly(token_program, false), // token_program_b
            AccountMeta::new_readonly(memo_program, false), // memo_program
        ];

        Ok(Instruction {
            program_id,
            accounts,
            data,
        })
    }

    /// Build a transaction to decrease liquidity from a position.
    ///
    /// # Arguments
    /// * `position_address` - The position PDA address
    /// * `position_mint` - The position's NFT mint address
    /// * `liquidity_amount` - Amount of liquidity to remove
    /// * `token_min_a` - Minimum token A to receive (slippage protection)
    /// * `token_min_b` - Minimum token B to receive (slippage protection)
    /// * `wallet` - The wallet that owns the position
    ///
    /// # Returns
    /// DecreaseLiquidityResult containing the unsigned transaction
    pub async fn decrease_liquidity(
        &self,
        position_address: &Pubkey,
        position_mint: &Pubkey,
        liquidity_amount: u128,
        token_min_a: u64,
        token_min_b: u64,
        wallet: &Wallet,
    ) -> OrcaResult<DecreaseLiquidityResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        // Calculate tick array addresses
        let lower_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_lower_index,
            pool_state.tick_spacing,
        );
        let upper_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_upper_index,
            pool_state.tick_spacing,
        );

        let (tick_array_lower, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, lower_tick_array_start);
        let (tick_array_upper, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, upper_tick_array_start);

        // Get wallet's token accounts (ATAs)
        let token_owner_account_a =
            get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_a);
        let token_owner_account_b =
            get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_b);

        // Get position token account (ATA for position NFT)
        let position_token_account = get_associated_token_address(&wallet.pubkey(), position_mint);

        // Build decrease_liquidity instruction
        let decrease_liquidity_ix = Self::build_decrease_liquidity_instruction(
            &position_state.whirlpool,
            position_address,
            &position_token_account,
            &token_owner_account_a,
            &token_owner_account_b,
            &pool_state.token_vault_a,
            &pool_state.token_vault_b,
            &tick_array_lower,
            &tick_array_upper,
            &wallet.pubkey(),
            liquidity_amount,
            token_min_a,
            token_min_b,
        )?;

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the transaction
        let transaction = TransactionBuilder::new()
            .add_instruction(decrease_liquidity_ix)
            .set_compute_units(200_000)
            .build_unsigned(&wallet.pubkey(), recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        info!(
            position = %position_address,
            liquidity_amount = liquidity_amount,
            "decrease liquidity transaction built"
        );

        Ok(DecreaseLiquidityResult {
            transaction,
            liquidity_amount,
            token_min_a,
            token_min_b,
        })
    }

    /// Build the decrease_liquidity instruction.
    fn build_decrease_liquidity_instruction(
        whirlpool: &Pubkey,
        position: &Pubkey,
        position_token_account: &Pubkey,
        token_owner_account_a: &Pubkey,
        token_owner_account_b: &Pubkey,
        token_vault_a: &Pubkey,
        token_vault_b: &Pubkey,
        tick_array_lower: &Pubkey,
        tick_array_upper: &Pubkey,
        position_authority: &Pubkey,
        liquidity_amount: u128,
        token_min_a: u64,
        token_min_b: u64,
    ) -> OrcaResult<Instruction> {
        let program_id = Self::whirlpool_program_id();
        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(e.to_string()))?;

        // Build instruction data
        // Format: discriminator (8) + liquidity_amount (16) + token_min_a (8) + token_min_b (8)
        let mut data = Vec::with_capacity(40);
        data.extend_from_slice(&instruction_discriminator::DECREASE_LIQUIDITY);
        data.extend_from_slice(&liquidity_amount.to_le_bytes());
        data.extend_from_slice(&token_min_a.to_le_bytes());
        data.extend_from_slice(&token_min_b.to_le_bytes());

        let accounts = vec![
            AccountMeta::new(*whirlpool, false), // whirlpool (writable)
            AccountMeta::new_readonly(token_program, false), // token_program
            AccountMeta::new_readonly(*position_authority, true), // position_authority (signer)
            AccountMeta::new(*position, false),  // position (writable)
            AccountMeta::new_readonly(*position_token_account, false), // position_token_account
            AccountMeta::new(*token_owner_account_a, false), // token_owner_account_a (writable)
            AccountMeta::new(*token_owner_account_b, false), // token_owner_account_b (writable)
            AccountMeta::new(*token_vault_a, false), // token_vault_a (writable)
            AccountMeta::new(*token_vault_b, false), // token_vault_b (writable)
            AccountMeta::new(*tick_array_lower, false), // tick_array_lower (writable)
            AccountMeta::new(*tick_array_upper, false), // tick_array_upper (writable)
        ];

        Ok(Instruction {
            program_id,
            accounts,
            data,
        })
    }

    /// Build a transaction to close a position entirely.
    ///
    /// This builds a comprehensive transaction that:
    /// 1. Updates fees and rewards
    /// 2. Collects any unclaimed fees
    /// 3. Removes all remaining liquidity (if any)
    /// 4. Closes the position account and burns the NFT
    ///
    /// # Arguments
    /// * `position_address` - The position PDA address
    /// * `position_mint` - The position's NFT mint address
    /// * `wallet` - The wallet that owns the position and will receive rent
    ///
    /// # Returns
    /// ClosePositionResult containing the unsigned transaction
    pub async fn close_position(
        &self,
        position_address: &Pubkey,
        position_mint: &Pubkey,
        wallet: &Wallet,
    ) -> OrcaResult<ClosePositionResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        // Calculate tick array addresses
        let lower_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_lower_index,
            pool_state.tick_spacing,
        );
        let upper_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_upper_index,
            pool_state.tick_spacing,
        );

        let (tick_array_lower, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, lower_tick_array_start);
        let (tick_array_upper, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, upper_tick_array_start);

        // Get wallet's token accounts (ATAs)
        let token_owner_account_a =
            get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_a);
        let token_owner_account_b =
            get_associated_token_address(&wallet.pubkey(), &pool_state.token_mint_b);

        // Get position token account (ATA for position NFT)
        let position_token_account = get_associated_token_address(&wallet.pubkey(), position_mint);

        let mut instructions = Vec::new();

        // 1. Update fees and rewards
        let update_fees_ix = Self::build_update_fees_and_rewards_instruction(
            &position_state.whirlpool,
            position_address,
            &tick_array_lower,
            &tick_array_upper,
        )?;
        instructions.push(update_fees_ix);

        // 2. Collect fees (if any)
        if position_state.fee_owed_a > 0 || position_state.fee_owed_b > 0 {
            let collect_fees_ix = Self::build_collect_fees_v2_instruction(
                &position_state.whirlpool,
                &wallet.pubkey(),
                position_address,
                &position_token_account,
                &pool_state.token_mint_a,
                &pool_state.token_mint_b,
                &token_owner_account_a,
                &pool_state.token_vault_a,
                &token_owner_account_b,
                &pool_state.token_vault_b,
            )?;
            instructions.push(collect_fees_ix);
        }

        // 3. Decrease liquidity to zero (if any liquidity remains)
        if position_state.liquidity > 0 {
            let decrease_liquidity_ix = Self::build_decrease_liquidity_instruction(
                &position_state.whirlpool,
                position_address,
                &position_token_account,
                &token_owner_account_a,
                &token_owner_account_b,
                &pool_state.token_vault_a,
                &pool_state.token_vault_b,
                &tick_array_lower,
                &tick_array_upper,
                &wallet.pubkey(),
                position_state.liquidity,
                0, // token_min_a = 0 for closing
                0, // token_min_b = 0 for closing
            )?;
            instructions.push(decrease_liquidity_ix);
        }

        // 4. Close position
        let close_position_ix = Self::build_close_position_instruction(
            position_address,
            position_mint,
            &position_token_account,
            &wallet.pubkey(),
        )?;
        instructions.push(close_position_ix);

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the transaction
        let transaction = TransactionBuilder::new()
            .add_instructions(instructions)
            .set_compute_units(400_000) // Close position with all steps needs more compute
            .build_unsigned(&wallet.pubkey(), recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        info!(
            position = %position_address,
            position_mint = %position_mint,
            liquidity = position_state.liquidity,
            "close position transaction built"
        );

        Ok(ClosePositionResult {
            transaction,
            position_address: *position_address,
            position_mint: *position_mint,
        })
    }

    /// Build the close_position instruction.
    fn build_close_position_instruction(
        position: &Pubkey,
        position_mint: &Pubkey,
        position_token_account: &Pubkey,
        position_authority: &Pubkey,
    ) -> OrcaResult<Instruction> {
        let program_id = Self::whirlpool_program_id();
        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(e.to_string()))?;

        // Build instruction data (just the discriminator)
        let data = instruction_discriminator::CLOSE_POSITION.to_vec();

        let accounts = vec![
            AccountMeta::new_readonly(*position_authority, true), // position_authority (signer)
            AccountMeta::new(*position_authority, false), // receiver (writable) - receives rent
            AccountMeta::new(*position, false),           // position (writable)
            AccountMeta::new(*position_mint, false),      // position_mint (writable)
            AccountMeta::new(*position_token_account, false), // position_token_account (writable)
            AccountMeta::new_readonly(token_program, false), // token_program
        ];

        Ok(Instruction {
            program_id,
            accounts,
            data,
        })
    }

    // =========================================================================
    // Unsigned Transaction Builders (for LPProtocol trait)
    // These methods take &Pubkey instead of &Wallet to enable trait-based usage.
    // =========================================================================

    /// Build an unsigned transaction to open a new liquidity position.
    ///
    /// This variant takes only a `Pubkey` for the owner, making it suitable for
    /// use with the `LPProtocol` trait. The transaction must be signed externally.
    ///
    /// ## Arguments
    /// * `pool` - The Whirlpool pool address
    /// * `lower_tick` - Lower tick of the position range
    /// * `upper_tick` - Upper tick of the position range
    /// * `liquidity_amount` - Amount of liquidity to provide (0 for position-only)
    /// * `owner` - The public key that will own the position
    ///
    /// ## Returns
    /// An `OpenPositionResult` containing:
    /// - The unsigned transaction
    /// - The position mint keypair (must be added as signer)
    /// - The derived position PDA address
    /// - The position token account address
    ///
    /// ## Units
    /// - `liquidity_amount`: Raw liquidity units as defined by Whirlpool program
    pub async fn build_open_position_unsigned(
        &self,
        pool: &Pubkey,
        lower_tick: i32,
        upper_tick: i32,
        liquidity_amount: u64,
        owner: &Pubkey,
    ) -> OrcaResult<OpenPositionResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Create a new keypair for the position mint
        let position_mint_keypair = Keypair::new();
        let position_mint_pubkey = position_mint_keypair.pubkey();

        // Derive the position PDA
        let (position_pda, position_bump) = Self::derive_position_pda(&position_mint_pubkey);

        // Derive the position token account (ATA for the owner)
        let position_token_account = get_associated_token_address(owner, &position_mint_pubkey);

        // Get tick spacing from pool state
        let pool_state = self.get_whirlpool_state(pool).await?;
        let tick_spacing = pool_state.tick_spacing;

        // Calculate tick array start indices
        let lower_tick_array_start = Self::get_tick_array_start_index(lower_tick, tick_spacing);
        let upper_tick_array_start = Self::get_tick_array_start_index(upper_tick, tick_spacing);

        // Derive tick array PDAs
        let (lower_tick_array, _) = Self::derive_tick_array_pda(pool, lower_tick_array_start);
        let (upper_tick_array, _) = Self::derive_tick_array_pda(pool, upper_tick_array_start);

        // Build the open position instruction
        let open_position_ix = Self::build_open_position_instruction(
            pool,
            owner,
            &position_mint_pubkey,
            &position_pda,
            &position_token_account,
            lower_tick,
            upper_tick,
            position_bump,
        )?;

        let mut instructions = vec![open_position_ix];

        // If liquidity_amount > 0, also build increase_liquidity instruction
        if liquidity_amount > 0 {
            let token_owner_account_a =
                get_associated_token_address(owner, &pool_state.token_mint_a);
            let token_owner_account_b =
                get_associated_token_address(owner, &pool_state.token_mint_b);

            let increase_liquidity_ix = Self::build_increase_liquidity_instruction(
                pool,
                &position_pda,
                &position_token_account,
                &token_owner_account_a,
                &token_owner_account_b,
                &pool_state.token_vault_a,
                &pool_state.token_vault_b,
                &lower_tick_array,
                &upper_tick_array,
                owner,
                liquidity_amount as u128,
                u64::MAX, // token_max_a
                u64::MAX, // token_max_b
            )?;

            instructions.push(increase_liquidity_ix);
        }

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the unsigned transaction
        let transaction = TransactionBuilder::new()
            .add_instructions(instructions)
            .set_compute_units(400_000)
            .build_unsigned(owner, recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        debug!(
            pool = %pool,
            lower_tick = lower_tick,
            upper_tick = upper_tick,
            position_mint = %position_mint_pubkey,
            liquidity_amount = liquidity_amount,
            "unsigned open position transaction built"
        );

        Ok(OpenPositionResult {
            transaction,
            position_mint_keypair,
            position_address: position_pda,
            position_token_account,
        })
    }

    /// Build an unsigned transaction to collect fees from a position.
    ///
    /// This variant takes only a `Pubkey` for the owner, making it suitable for
    /// use with the `LPProtocol` trait. The transaction must be signed externally.
    ///
    /// ## Arguments
    /// * `position_address` - The position PDA address
    /// * `position_mint` - The position's NFT mint address
    /// * `owner` - The public key of the position owner
    ///
    /// ## Returns
    /// A `CollectFeesResult` containing the unsigned transaction and estimated fees.
    ///
    /// ## Units
    /// - `fee_owed_a`, `fee_owed_b`: Raw token units (not adjusted for decimals)
    pub async fn build_collect_fees_unsigned(
        &self,
        position_address: &Pubkey,
        position_mint: &Pubkey,
        owner: &Pubkey,
    ) -> OrcaResult<CollectFeesResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        // Calculate tick array addresses
        let lower_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_lower_index,
            pool_state.tick_spacing,
        );
        let upper_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_upper_index,
            pool_state.tick_spacing,
        );

        let (tick_array_lower, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, lower_tick_array_start);
        let (tick_array_upper, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, upper_tick_array_start);

        // Get owner's token accounts (ATAs)
        let token_owner_account_a = get_associated_token_address(owner, &pool_state.token_mint_a);
        let token_owner_account_b = get_associated_token_address(owner, &pool_state.token_mint_b);

        // Get position token account (ATA for position NFT)
        let position_token_account = get_associated_token_address(owner, position_mint);

        // Build update_fees_and_rewards instruction
        let update_fees_ix = Self::build_update_fees_and_rewards_instruction(
            &position_state.whirlpool,
            position_address,
            &tick_array_lower,
            &tick_array_upper,
        )?;

        // Build collect_fees_v2 instruction
        let collect_fees_ix = Self::build_collect_fees_v2_instruction(
            &position_state.whirlpool,
            owner,
            position_address,
            &position_token_account,
            &pool_state.token_mint_a,
            &pool_state.token_mint_b,
            &token_owner_account_a,
            &pool_state.token_vault_a,
            &token_owner_account_b,
            &pool_state.token_vault_b,
        )?;

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the unsigned transaction
        let transaction = TransactionBuilder::new()
            .add_instruction(update_fees_ix)
            .add_instruction(collect_fees_ix)
            .set_compute_units(200_000)
            .build_unsigned(owner, recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        let estimated_fees = EstimatedFees {
            fee_owed_a: position_state.fee_owed_a,
            fee_owed_b: position_state.fee_owed_b,
            token_mint_a: pool_state.token_mint_a,
            token_mint_b: pool_state.token_mint_b,
        };

        debug!(
            position = %position_address,
            fee_owed_a = position_state.fee_owed_a,
            fee_owed_b = position_state.fee_owed_b,
            "unsigned collect fees transaction built"
        );

        Ok(CollectFeesResult {
            transaction,
            estimated_fees,
        })
    }

    /// Build an unsigned transaction to decrease liquidity from a position.
    ///
    /// This variant takes only a `Pubkey` for the owner, making it suitable for
    /// use with the `LPProtocol` trait. The transaction must be signed externally.
    ///
    /// ## Arguments
    /// * `position_address` - The position PDA address
    /// * `position_mint` - The position's NFT mint address
    /// * `liquidity_amount` - Amount of liquidity to remove
    /// * `token_min_a` - Minimum token A to receive (slippage protection)
    /// * `token_min_b` - Minimum token B to receive (slippage protection)
    /// * `owner` - The public key of the position owner
    ///
    /// ## Returns
    /// A `DecreaseLiquidityResult` containing the unsigned transaction.
    ///
    /// ## Units
    /// - `liquidity_amount`: Liquidity units as defined by Whirlpool program
    /// - `token_min_a`, `token_min_b`: Raw token units (not adjusted for decimals)
    pub async fn build_decrease_liquidity_unsigned(
        &self,
        position_address: &Pubkey,
        position_mint: &Pubkey,
        liquidity_amount: u128,
        token_min_a: u64,
        token_min_b: u64,
        owner: &Pubkey,
    ) -> OrcaResult<DecreaseLiquidityResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        // Calculate tick array addresses
        let lower_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_lower_index,
            pool_state.tick_spacing,
        );
        let upper_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_upper_index,
            pool_state.tick_spacing,
        );

        let (tick_array_lower, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, lower_tick_array_start);
        let (tick_array_upper, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, upper_tick_array_start);

        // Get owner's token accounts (ATAs)
        let token_owner_account_a = get_associated_token_address(owner, &pool_state.token_mint_a);
        let token_owner_account_b = get_associated_token_address(owner, &pool_state.token_mint_b);

        // Get position token account (ATA for position NFT)
        let position_token_account = get_associated_token_address(owner, position_mint);

        // Build decrease_liquidity instruction
        let decrease_liquidity_ix = Self::build_decrease_liquidity_instruction(
            &position_state.whirlpool,
            position_address,
            &position_token_account,
            &token_owner_account_a,
            &token_owner_account_b,
            &pool_state.token_vault_a,
            &pool_state.token_vault_b,
            &tick_array_lower,
            &tick_array_upper,
            owner,
            liquidity_amount,
            token_min_a,
            token_min_b,
        )?;

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the unsigned transaction
        let transaction = TransactionBuilder::new()
            .add_instruction(decrease_liquidity_ix)
            .set_compute_units(200_000)
            .build_unsigned(owner, recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        debug!(
            position = %position_address,
            liquidity_amount = liquidity_amount,
            "unsigned decrease liquidity transaction built"
        );

        Ok(DecreaseLiquidityResult {
            transaction,
            liquidity_amount,
            token_min_a,
            token_min_b,
        })
    }

    /// Build an unsigned transaction to increase liquidity in a position.
    ///
    /// This variant takes only a `Pubkey` for the owner, making it suitable for
    /// use with the `LPProtocol` trait. The transaction must be signed externally.
    ///
    /// ## Arguments
    /// * `position_address` - The position PDA address
    /// * `position_mint` - The position's NFT mint address
    /// * `liquidity_amount` - Amount of liquidity to add
    /// * `token_max_a` - Maximum token A to deposit (slippage protection)
    /// * `token_max_b` - Maximum token B to deposit (slippage protection)
    /// * `owner` - The public key of the position owner
    ///
    /// ## Returns
    /// An `IncreaseLiquidityResult` containing the unsigned transaction.
    ///
    /// ## Units
    /// - `liquidity_amount`: Liquidity units as defined by Whirlpool program
    /// - `token_max_a`, `token_max_b`: Raw token units (not adjusted for decimals)
    pub async fn build_increase_liquidity_unsigned(
        &self,
        position_address: &Pubkey,
        position_mint: &Pubkey,
        liquidity_amount: u128,
        token_max_a: u64,
        token_max_b: u64,
        owner: &Pubkey,
    ) -> OrcaResult<IncreaseLiquidityResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        // Calculate tick array addresses
        let lower_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_lower_index,
            pool_state.tick_spacing,
        );
        let upper_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_upper_index,
            pool_state.tick_spacing,
        );

        let (tick_array_lower, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, lower_tick_array_start);
        let (tick_array_upper, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, upper_tick_array_start);

        // Get owner's token accounts (ATAs)
        let token_owner_account_a = get_associated_token_address(owner, &pool_state.token_mint_a);
        let token_owner_account_b = get_associated_token_address(owner, &pool_state.token_mint_b);

        // Get position token account (ATA for position NFT)
        let position_token_account = get_associated_token_address(owner, position_mint);

        // Build increase_liquidity instruction
        let increase_liquidity_ix = Self::build_increase_liquidity_instruction(
            &position_state.whirlpool,
            position_address,
            &position_token_account,
            &token_owner_account_a,
            &token_owner_account_b,
            &pool_state.token_vault_a,
            &pool_state.token_vault_b,
            &tick_array_lower,
            &tick_array_upper,
            owner,
            liquidity_amount,
            token_max_a,
            token_max_b,
        )?;

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the unsigned transaction
        let transaction = TransactionBuilder::new()
            .add_instruction(increase_liquidity_ix)
            .set_compute_units(200_000)
            .build_unsigned(owner, recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        debug!(
            position = %position_address,
            liquidity_amount = liquidity_amount,
            "unsigned increase liquidity transaction built"
        );

        Ok(IncreaseLiquidityResult {
            transaction,
            liquidity_amount,
            token_max_a,
            token_max_b,
        })
    }

    /// Build an unsigned transaction to close a position entirely.
    ///
    /// This variant takes only a `Pubkey` for the owner, making it suitable for
    /// use with the `LPProtocol` trait. The transaction must be signed externally.
    ///
    /// This builds a comprehensive transaction that:
    /// 1. Updates fees and rewards
    /// 2. Collects any unclaimed fees
    /// 3. Removes all remaining liquidity
    /// 4. Closes the position account and burns the NFT
    ///
    /// ## Arguments
    /// * `position_address` - The position PDA address
    /// * `position_mint` - The position's NFT mint address
    /// * `owner` - The public key of the position owner (receives rent)
    ///
    /// ## Returns
    /// A `ClosePositionResult` containing the unsigned transaction.
    pub async fn build_close_position_unsigned(
        &self,
        position_address: &Pubkey,
        position_mint: &Pubkey,
        owner: &Pubkey,
    ) -> OrcaResult<ClosePositionResult> {
        let solana = self
            .solana
            .as_ref()
            .ok_or_else(|| OrcaError::Rpc("SolanaClient not configured".into()))?;

        // Fetch position data
        let position_data = solana
            .get_account_data(position_address)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let position_state = Self::parse_position_state(&position_data)?;

        // Fetch pool data
        let pool_data = solana
            .get_account_data(&position_state.whirlpool)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let pool_state = Self::parse_whirlpool_state(&pool_data)?;

        // Calculate tick array addresses
        let lower_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_lower_index,
            pool_state.tick_spacing,
        );
        let upper_tick_array_start = Self::get_tick_array_start_index(
            position_state.tick_upper_index,
            pool_state.tick_spacing,
        );

        let (tick_array_lower, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, lower_tick_array_start);
        let (tick_array_upper, _) =
            Self::derive_tick_array_pda(&position_state.whirlpool, upper_tick_array_start);

        // Get owner's token accounts (ATAs)
        let token_owner_account_a = get_associated_token_address(owner, &pool_state.token_mint_a);
        let token_owner_account_b = get_associated_token_address(owner, &pool_state.token_mint_b);

        // Get position token account (ATA for position NFT)
        let position_token_account = get_associated_token_address(owner, position_mint);

        let mut instructions = Vec::new();

        // 1. Update fees and rewards
        let update_fees_ix = Self::build_update_fees_and_rewards_instruction(
            &position_state.whirlpool,
            position_address,
            &tick_array_lower,
            &tick_array_upper,
        )?;
        instructions.push(update_fees_ix);

        // 2. Collect fees (if any)
        if position_state.fee_owed_a > 0 || position_state.fee_owed_b > 0 {
            let collect_fees_ix = Self::build_collect_fees_v2_instruction(
                &position_state.whirlpool,
                owner,
                position_address,
                &position_token_account,
                &pool_state.token_mint_a,
                &pool_state.token_mint_b,
                &token_owner_account_a,
                &pool_state.token_vault_a,
                &token_owner_account_b,
                &pool_state.token_vault_b,
            )?;
            instructions.push(collect_fees_ix);
        }

        // 3. Decrease liquidity to zero (if any liquidity remains)
        if position_state.liquidity > 0 {
            let decrease_liquidity_ix = Self::build_decrease_liquidity_instruction(
                &position_state.whirlpool,
                position_address,
                &position_token_account,
                &token_owner_account_a,
                &token_owner_account_b,
                &pool_state.token_vault_a,
                &pool_state.token_vault_b,
                &tick_array_lower,
                &tick_array_upper,
                owner,
                position_state.liquidity,
                0, // token_min_a = 0 for closing
                0, // token_min_b = 0 for closing
            )?;
            instructions.push(decrease_liquidity_ix);
        }

        // 4. Close position
        let close_position_ix = Self::build_close_position_instruction(
            position_address,
            position_mint,
            &position_token_account,
            owner,
        )?;
        instructions.push(close_position_ix);

        // Get recent blockhash
        let recent_blockhash = solana
            .get_latest_blockhash()
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        // Build the unsigned transaction
        let transaction = TransactionBuilder::new()
            .add_instructions(instructions)
            .set_compute_units(400_000)
            .build_unsigned(owner, recent_blockhash)
            .map_err(|e| OrcaError::Transaction(e.to_string()))?;

        debug!(
            position = %position_address,
            position_mint = %position_mint,
            liquidity = position_state.liquidity,
            "unsigned close position transaction built"
        );

        Ok(ClosePositionResult {
            transaction,
            position_address: *position_address,
            position_mint: *position_mint,
        })
    }
}

#[async_trait]
impl PositionReader for OrcaClient {
    async fn get_position(&self, position_mint_str: &str) -> OrcaResult<LPPosition> {
        let position_mint = Pubkey::from_str(position_mint_str)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position mint: {e}")))?;

        let (position_address, _) = Self::derive_position_pda(&position_mint);

        debug!(position_mint = %position_mint_str, position_address = %position_address, "fetching position");

        let position_state = self.fetch_position_state_rpc(&position_address).await?;
        let pool_state = self.fetch_pool_state_rpc(&position_state.whirlpool).await?;

        Ok(Self::convert_to_lp_position(
            &position_mint,
            &position_state,
            &pool_state,
            &position_state.whirlpool,
            "",
        ))
    }

    async fn get_positions_for_wallet(&self, wallet: &str) -> OrcaResult<Vec<LPPosition>> {
        let wallet_pubkey = Pubkey::from_str(wallet)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid wallet: {e}")))?;

        let token_program = Pubkey::from_str(TOKEN_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid token program id: {e}")))?;

        debug!(wallet = %wallet, "fetching positions for wallet");

        let rpc = self.rpc.clone();
        let owner = wallet_pubkey;

        let token_accounts = tokio::task::spawn_blocking(move || {
            rpc.get_token_accounts_by_owner(&owner, TokenAccountsFilter::ProgramId(token_program))
        })
        .await
        .map_err(|e| OrcaError::Rpc(format!("task join error: {e}")))?
        .map_err(|e| OrcaError::Rpc(format!("failed to fetch token accounts: {e}")))?;

        debug!(wallet = %wallet, token_accounts = token_accounts.len(), "found token accounts");

        let mut positions = Vec::new();

        for keyed_account in token_accounts {
            let account: Account = keyed_account.account.decode().ok_or_else(|| {
                OrcaError::InvalidAccountData("failed to decode token account".into())
            })?;

            if account.data.len() < 72 {
                continue;
            }

            // Check if amount is 1 (NFT)
            let amount = u64::from_le_bytes(
                account.data[64..72]
                    .try_into()
                    .map_err(|_| OrcaError::InvalidAccountData("invalid token data".into()))?,
            );
            if amount != 1 {
                continue;
            }

            let mint = Pubkey::try_from(&account.data[0..32])
                .map_err(|e| OrcaError::InvalidAccountData(format!("invalid mint pubkey: {e}")))?;

            match self.get_position(&mint.to_string()).await {
                Ok(mut position) => {
                    position.owner = wallet.to_string();
                    debug!(position_id = %position.id, pool = %position.pool_address, "found position");
                    positions.push(position);
                }
                Err(_) => {
                    // Not all NFTs are whirlpool positions
                    debug!(mint = %mint, "skipping non-position NFT");
                }
            }
        }

        info!(wallet = %wallet, positions = positions.len(), "found whirlpool positions");
        Ok(positions)
    }

    async fn get_pool_state(&self, pool_address: &str) -> OrcaResult<PoolInfo> {
        let pool_pubkey = Pubkey::from_str(pool_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid pool address: {e}")))?;

        debug!(pool = %pool_address, "fetching pool state");

        let pool_state = self.fetch_pool_state_rpc(&pool_pubkey).await?;
        Ok(Self::convert_to_pool_info(&pool_pubkey, &pool_state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_orca_client_creation() {
        let client = OrcaClient::new("https://api.mainnet-beta.solana.com");
        assert_eq!(client.rpc_url(), "https://api.mainnet-beta.solana.com");
    }

    #[test]
    fn test_whirlpool_program_id() {
        let program_id = OrcaClient::whirlpool_program_id();
        assert_eq!(program_id.to_string(), WHIRLPOOL_PROGRAM_ID);
    }

    #[test]
    fn test_derive_position_pda() {
        let mint = Pubkey::new_unique();
        let (pda, bump) = OrcaClient::derive_position_pda(&mint);
        assert!(bump <= 255);
        assert!(!pda.is_on_curve());
    }

    #[test]
    fn test_derive_tick_array_pda() {
        let whirlpool = Pubkey::new_unique();
        let (pda, bump) = OrcaClient::derive_tick_array_pda(&whirlpool, 0);
        assert!(bump <= 255);
        assert!(!pda.is_on_curve());
    }

    #[test]
    fn test_get_tick_array_start_index_positive() {
        let tick_spacing = 64;
        assert_eq!(OrcaClient::get_tick_array_start_index(0, tick_spacing), 0);
        assert_eq!(OrcaClient::get_tick_array_start_index(100, tick_spacing), 0);
        assert_eq!(
            OrcaClient::get_tick_array_start_index(5631, tick_spacing),
            0
        );
        assert_eq!(
            OrcaClient::get_tick_array_start_index(5632, tick_spacing),
            5632
        );
        assert_eq!(
            OrcaClient::get_tick_array_start_index(10000, tick_spacing),
            5632
        );
    }

    #[test]
    fn test_get_tick_array_start_index_negative() {
        let tick_spacing = 64;
        assert_eq!(
            OrcaClient::get_tick_array_start_index(-1, tick_spacing),
            -5632
        );
        assert_eq!(
            OrcaClient::get_tick_array_start_index(-100, tick_spacing),
            -5632
        );
        assert_eq!(
            OrcaClient::get_tick_array_start_index(-5632, tick_spacing),
            -5632
        );
        assert_eq!(
            OrcaClient::get_tick_array_start_index(-5633, tick_spacing),
            -11264
        );
    }

    #[test]
    fn test_instruction_discriminator_lengths() {
        assert_eq!(instruction_discriminator::OPEN_POSITION.len(), 8);
        assert_eq!(instruction_discriminator::INCREASE_LIQUIDITY.len(), 8);
        assert_eq!(instruction_discriminator::DECREASE_LIQUIDITY.len(), 8);
        assert_eq!(instruction_discriminator::CLOSE_POSITION.len(), 8);
    }

    #[test]
    fn test_build_decrease_liquidity_instruction() {
        let whirlpool = Pubkey::new_unique();
        let position = Pubkey::new_unique();
        let position_token_account = Pubkey::new_unique();
        let token_owner_account_a = Pubkey::new_unique();
        let token_owner_account_b = Pubkey::new_unique();
        let token_vault_a = Pubkey::new_unique();
        let token_vault_b = Pubkey::new_unique();
        let tick_array_lower = Pubkey::new_unique();
        let tick_array_upper = Pubkey::new_unique();
        let position_authority = Pubkey::new_unique();

        let result = OrcaClient::build_decrease_liquidity_instruction(
            &whirlpool,
            &position,
            &position_token_account,
            &token_owner_account_a,
            &token_owner_account_b,
            &token_vault_a,
            &token_vault_b,
            &tick_array_lower,
            &tick_array_upper,
            &position_authority,
            1000000,
            100,
            200,
        );

        assert!(result.is_ok());
        let ix = result.unwrap();
        assert_eq!(ix.program_id, OrcaClient::whirlpool_program_id());
        assert_eq!(ix.accounts.len(), 11);
        // discriminator (8) + liquidity (16) + token_min_a (8) + token_min_b (8) = 40
        assert_eq!(ix.data.len(), 40);
    }

    #[test]
    fn test_build_close_position_instruction() {
        let position = Pubkey::new_unique();
        let position_mint = Pubkey::new_unique();
        let position_token_account = Pubkey::new_unique();
        let position_authority = Pubkey::new_unique();

        let result = OrcaClient::build_close_position_instruction(
            &position,
            &position_mint,
            &position_token_account,
            &position_authority,
        );

        assert!(result.is_ok());
        let ix = result.unwrap();
        assert_eq!(ix.program_id, OrcaClient::whirlpool_program_id());
        assert_eq!(ix.accounts.len(), 6);
        // discriminator only = 8
        assert_eq!(ix.data.len(), 8);
    }

    #[test]
    fn test_parse_whirlpool_state_too_short() {
        let data = vec![0u8; 100];
        let result = OrcaClient::parse_whirlpool_state(&data);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_position_state_too_short() {
        let data = vec![0u8; 100];
        let result = OrcaClient::parse_position_state(&data);
        assert!(result.is_err());
    }

    #[tokio::test]
    #[ignore = "requires network access to Solana RPC"]
    async fn test_get_positions_for_wallet_returns_empty() {
        let client = OrcaClient::new("https://api.mainnet-beta.solana.com");
        let positions = client
            .get_positions_for_wallet("11111111111111111111111111111111")
            .await
            .unwrap();
        assert!(positions.is_empty());
    }
}
