//! Raydium CLMM client for reading positions and pool state.

use crate::orca::{OrcaError, OrcaResult, PositionReader};
use crate::types::{LPPosition, PoolInfo, PositionStatus, Protocol};
use flowpilot_solana::SolanaClient;
use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use solana_client::rpc_config::RpcProgramAccountsConfig;
use solana_client::rpc_filter::{Memcmp, MemcmpEncodedBytes, RpcFilterType};
use solana_sdk::pubkey::Pubkey;
use std::str::FromStr;
use std::sync::Arc;
use tracing::debug;

use crate::rebalance::tick_to_price;

/// Raydium CLMM program ID (mainnet).
pub const RAYDIUM_CLMM_PROGRAM_ID: &str = "CAMMCzo5YL8w4VFF8KVHrK22GGUsp5VTaW7grrKgrWqK";

/// Raydium CLMM pool state parsed from on-chain account data.
#[derive(Debug, Clone)]
pub struct PoolState {
    pub pool_address: Pubkey,
    pub token_mint_0: Pubkey,
    pub token_mint_1: Pubkey,
    pub token_vault_0: Pubkey,
    pub token_vault_1: Pubkey,
    pub sqrt_price_x64: u128,
    pub tick_current: i32,
    pub liquidity: u128,
    pub fee_rate: u32,
    pub tick_spacing: u16,
    pub mint_decimals_0: u8,
    pub mint_decimals_1: u8,
}

/// Raydium CLMM position (PersonalPosition) parsed from on-chain account data.
#[derive(Debug, Clone)]
pub struct Position {
    pub position_address: Pubkey,
    pub nft_mint: Pubkey,
    pub pool_id: Pubkey,
    pub tick_lower: i32,
    pub tick_upper: i32,
    pub liquidity: u128,
    pub fee_growth_inside_0_last: u128,
    pub fee_growth_inside_1_last: u128,
    pub tokens_owed_0: u64,
    pub tokens_owed_1: u64,
}

// Raydium CLMM PoolState account layout offsets
// Based on: https://github.com/raydium-io/raydium-clmm
// Anchor discriminator (8 bytes) + bump (1) + ammConfig (32) + owner (32) = 73
const POOL_DISCRIMINATOR_SIZE: usize = 8;
const POOL_AMM_CONFIG_OFFSET: usize = POOL_DISCRIMINATOR_SIZE + 1; // after bump
const POOL_OWNER_OFFSET: usize = POOL_AMM_CONFIG_OFFSET + 32;
const POOL_TOKEN_MINT_0_OFFSET: usize = POOL_OWNER_OFFSET + 32;
const POOL_TOKEN_MINT_1_OFFSET: usize = POOL_TOKEN_MINT_0_OFFSET + 32;
const POOL_TOKEN_VAULT_0_OFFSET: usize = POOL_TOKEN_MINT_1_OFFSET + 32;
const POOL_TOKEN_VAULT_1_OFFSET: usize = POOL_TOKEN_VAULT_0_OFFSET + 32;
const POOL_OBSERVATION_KEY_OFFSET: usize = POOL_TOKEN_VAULT_1_OFFSET + 32;
const POOL_MINT_DECIMALS_0_OFFSET: usize = POOL_OBSERVATION_KEY_OFFSET + 32;
const POOL_MINT_DECIMALS_1_OFFSET: usize = POOL_MINT_DECIMALS_0_OFFSET + 1;
const POOL_TICK_SPACING_OFFSET: usize = POOL_MINT_DECIMALS_1_OFFSET + 1;
const POOL_LIQUIDITY_OFFSET: usize = POOL_TICK_SPACING_OFFSET + 2;
const POOL_SQRT_PRICE_OFFSET: usize = POOL_LIQUIDITY_OFFSET + 16;
const POOL_TICK_CURRENT_OFFSET: usize = POOL_SQRT_PRICE_OFFSET + 16;
const POOL_MIN_SIZE: usize = POOL_TICK_CURRENT_OFFSET + 4;

// Raydium CLMM PersonalPosition account layout offsets
const POSITION_DISCRIMINATOR_SIZE: usize = 8;
const POSITION_BUMP_OFFSET: usize = POSITION_DISCRIMINATOR_SIZE;
const POSITION_NF_TOKEN_MINT_OFFSET: usize = POSITION_BUMP_OFFSET + 1;
const POSITION_POOL_ID_OFFSET: usize = POSITION_NF_TOKEN_MINT_OFFSET + 32;
const POSITION_TICK_LOWER_OFFSET: usize = POSITION_POOL_ID_OFFSET + 32;
const POSITION_TICK_UPPER_OFFSET: usize = POSITION_TICK_LOWER_OFFSET + 4;
const POSITION_LIQUIDITY_OFFSET: usize = POSITION_TICK_UPPER_OFFSET + 4;
const POSITION_FEE_GROWTH_INSIDE_0_OFFSET: usize = POSITION_LIQUIDITY_OFFSET + 16;
const POSITION_FEE_GROWTH_INSIDE_1_OFFSET: usize = POSITION_FEE_GROWTH_INSIDE_0_OFFSET + 16;
const POSITION_TOKENS_OWED_0_OFFSET: usize = POSITION_FEE_GROWTH_INSIDE_1_OFFSET + 16;
const POSITION_TOKENS_OWED_1_OFFSET: usize = POSITION_TOKENS_OWED_0_OFFSET + 8;
const POSITION_MIN_SIZE: usize = POSITION_TOKENS_OWED_1_OFFSET + 8;

// Account discriminators (first 8 bytes of sha256("account:<AccountName>"))
const POOL_STATE_DISCRIMINATOR: [u8; 8] = [247, 237, 227, 245, 215, 195, 222, 70];
const PERSONAL_POSITION_DISCRIMINATOR: [u8; 8] = [70, 111, 150, 126, 230, 15, 21, 198];

impl PoolState {
    /// Compute the price of token0 in terms of token1 from sqrt_price_x64.
    /// sqrt_price_x64 is stored as a Q64.64 fixed-point number.
    /// price = (sqrt_price_x64 / 2^64)^2
    pub fn price_0_in_1(&self) -> Decimal {
        if self.sqrt_price_x64 == 0 {
            return Decimal::ZERO;
        }

        let sqrt_price_dec = Decimal::from(self.sqrt_price_x64);
        let q64 = Decimal::from(1u128 << 64);
        let normalized = sqrt_price_dec / q64;
        let raw_price = normalized * normalized;

        // Adjust for decimal differences
        let decimal_adjustment = Decimal::from(10u64.pow(self.mint_decimals_0 as u32))
            / Decimal::from(10u64.pow(self.mint_decimals_1 as u32));

        raw_price * decimal_adjustment
    }
}

impl Position {
    /// Check if the position is in range given the current pool tick.
    pub fn is_in_range(&self, current_tick: i32) -> bool {
        current_tick >= self.tick_lower && current_tick < self.tick_upper
    }
}

/// Client for interacting with Raydium CLMM.
pub struct RaydiumClient {
    solana: Arc<SolanaClient>,
    program_id: Pubkey,
}

impl RaydiumClient {
    /// Create a new Raydium client with the given Solana client.
    pub fn new(solana: Arc<SolanaClient>) -> Result<Self, OrcaError> {
        let program_id = Pubkey::from_str(RAYDIUM_CLMM_PROGRAM_ID)
            .map_err(|e| OrcaError::Rpc(format!("invalid raydium program id: {e}")))?;
        Ok(Self { solana, program_id })
    }

    /// Fetch raw pool state from an on-chain account.
    pub async fn get_raw_pool_state(
        &self,
        pool_pubkey: &Pubkey,
    ) -> Result<PoolState, OrcaError> {
        let data = self
            .solana
            .get_account_data(pool_pubkey)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        if data.len() < POOL_MIN_SIZE {
            return Err(OrcaError::InvalidAccountData(format!(
                "pool account data too small: {} bytes, expected at least {}",
                data.len(),
                POOL_MIN_SIZE
            )));
        }

        // Verify discriminator
        let discriminator: [u8; 8] = data[0..8]
            .try_into()
            .map_err(|_| OrcaError::InvalidAccountData("invalid discriminator bytes".into()))?;
        if discriminator != POOL_STATE_DISCRIMINATOR {
            return Err(OrcaError::InvalidAccountData(
                "account is not a Raydium CLMM pool".into(),
            ));
        }

        let token_mint_0 = parse_pubkey(&data, POOL_TOKEN_MINT_0_OFFSET)?;
        let token_mint_1 = parse_pubkey(&data, POOL_TOKEN_MINT_1_OFFSET)?;
        let token_vault_0 = parse_pubkey(&data, POOL_TOKEN_VAULT_0_OFFSET)?;
        let token_vault_1 = parse_pubkey(&data, POOL_TOKEN_VAULT_1_OFFSET)?;

        let mint_decimals_0 = data[POOL_MINT_DECIMALS_0_OFFSET];
        let mint_decimals_1 = data[POOL_MINT_DECIMALS_1_OFFSET];

        let tick_spacing = u16::from_le_bytes(
            data[POOL_TICK_SPACING_OFFSET..POOL_TICK_SPACING_OFFSET + 2]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("invalid tick_spacing bytes".into()))?,
        );

        let liquidity = u128::from_le_bytes(
            data[POOL_LIQUIDITY_OFFSET..POOL_LIQUIDITY_OFFSET + 16]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("invalid liquidity bytes".into()))?,
        );

        let sqrt_price_x64 = u128::from_le_bytes(
            data[POOL_SQRT_PRICE_OFFSET..POOL_SQRT_PRICE_OFFSET + 16]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("invalid sqrt_price bytes".into()))?,
        );

        let tick_current = i32::from_le_bytes(
            data[POOL_TICK_CURRENT_OFFSET..POOL_TICK_CURRENT_OFFSET + 4]
                .try_into()
                .map_err(|_| OrcaError::InvalidAccountData("invalid tick_current bytes".into()))?,
        );

        // Fee rate is derived from amm_config; use 0 as placeholder
        let fee_rate = 0u32;

        debug!(
            pool = %pool_pubkey,
            sqrt_price = sqrt_price_x64,
            tick = tick_current,
            liquidity,
            tick_spacing,
            "raydium pool state fetched"
        );

        Ok(PoolState {
            pool_address: *pool_pubkey,
            token_mint_0,
            token_mint_1,
            token_vault_0,
            token_vault_1,
            sqrt_price_x64,
            tick_current,
            liquidity,
            fee_rate,
            tick_spacing,
            mint_decimals_0,
            mint_decimals_1,
        })
    }

    /// Fetch a raw position by its public key.
    pub async fn get_raw_position(
        &self,
        position_pubkey: &Pubkey,
    ) -> Result<Position, OrcaError> {
        let data = self
            .solana
            .get_account_data(position_pubkey)
            .await
            .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        if data.len() < POSITION_MIN_SIZE {
            return Err(OrcaError::InvalidAccountData(format!(
                "position account data too small: {} bytes, expected at least {}",
                data.len(),
                POSITION_MIN_SIZE
            )));
        }

        // Verify discriminator
        let discriminator: [u8; 8] = data[0..8]
            .try_into()
            .map_err(|_| OrcaError::InvalidAccountData("invalid discriminator bytes".into()))?;
        if discriminator != PERSONAL_POSITION_DISCRIMINATOR {
            return Err(OrcaError::InvalidAccountData(
                "account is not a Raydium CLMM position".into(),
            ));
        }

        parse_raw_position(&data, *position_pubkey)
    }

    /// Fetch all raw positions owned by a wallet.
    pub async fn get_raw_positions_for_wallet(
        &self,
        wallet: &Pubkey,
    ) -> Result<Vec<Position>, OrcaError> {
        let rpc = self.solana.rpc_arc();
        let wallet_copy = *wallet;
        let solana = Arc::clone(&self.solana);
        let program_id = self.program_id;

        let config = RpcProgramAccountsConfig {
            filters: Some(vec![
                RpcFilterType::Memcmp(Memcmp::new(
                    0,
                    MemcmpEncodedBytes::Bytes(PERSONAL_POSITION_DISCRIMINATOR.to_vec()),
                )),
                RpcFilterType::DataSize(POSITION_MIN_SIZE as u64),
            ]),
            ..Default::default()
        };

        #[allow(deprecated)]
        let accounts = tokio::task::spawn_blocking(move || {
            rpc.get_program_accounts_with_config(&program_id, config)
        })
        .await
        .map_err(|e| OrcaError::Rpc(format!("task join error: {e}")))?
        .map_err(|e| OrcaError::Rpc(e.to_string()))?;

        let mut positions = Vec::new();

        for (pubkey, account) in accounts {
            if let Ok(position) = parse_raw_position(&account.data, pubkey) {
                // Get the ATA for this NFT mint owned by the wallet
                let ata = spl_associated_token_account::get_associated_token_address(
                    &wallet_copy,
                    &position.nft_mint,
                );

                // Check if the ATA exists and has balance > 0
                if let Ok(token_data) = solana.get_account_data(&ata).await
                    && token_data.len() >= 72
                {
                    let amount =
                        u64::from_le_bytes(token_data[64..72].try_into().unwrap_or([0u8; 8]));
                    if amount > 0 {
                        positions.push(position);
                    }
                }
            }
        }

        debug!(
            wallet = %wallet,
            count = positions.len(),
            "fetched raydium positions for wallet"
        );

        Ok(positions)
    }
}

#[async_trait]
impl PositionReader for RaydiumClient {
    async fn get_position(&self, position_address: &str) -> OrcaResult<LPPosition> {
        let position_pubkey = Pubkey::from_str(position_address)
            .map_err(|e| OrcaError::InvalidAccountData(format!("invalid pubkey: {e}")))?;

        let raw_position = self.get_raw_position(&position_pubkey).await?;
        let pool_state = self.get_raw_pool_state(&raw_position.pool_id).await?;

        Ok(raw_to_lp_position(&raw_position, &pool_state))
    }

    async fn get_positions_for_wallet(&self, wallet: &str) -> OrcaResult<Vec<LPPosition>> {
        let wallet_pubkey = Pubkey::from_str(wallet)
            .map_err(|e| OrcaError::InvalidAccountData(format!("invalid wallet pubkey: {e}")))?;

        let raw_positions = self.get_raw_positions_for_wallet(&wallet_pubkey).await?;

        let mut positions = Vec::new();
        for raw_position in raw_positions {
            if let Ok(pool_state) = self.get_raw_pool_state(&raw_position.pool_id).await {
                positions.push(raw_to_lp_position(&raw_position, &pool_state));
            }
        }

        Ok(positions)
    }

    async fn get_pool_state(&self, pool_address: &str) -> OrcaResult<PoolInfo> {
        let pool_pubkey = Pubkey::from_str(pool_address)
            .map_err(|e| OrcaError::InvalidAccountData(format!("invalid pool pubkey: {e}")))?;

        let raw_pool = self.get_raw_pool_state(&pool_pubkey).await?;

        Ok(PoolInfo {
            address: pool_address.to_string(),
            protocol: Protocol::Raydium,
            token_a_mint: raw_pool.token_mint_0.to_string(),
            token_b_mint: raw_pool.token_mint_1.to_string(),
            token_a_symbol: "TOKEN0".to_string(), // Would need token registry lookup
            token_b_symbol: "TOKEN1".to_string(),
            token_a_decimals: raw_pool.mint_decimals_0,
            token_b_decimals: raw_pool.mint_decimals_1,
            current_price: raw_pool.price_0_in_1(),
            current_tick: raw_pool.tick_current,
            tick_spacing: raw_pool.tick_spacing as i32,
            fee_rate_bps: raw_pool.fee_rate,
            tvl_usd: None,
            volume_24h_usd: None,
            fetched_at: Utc::now(),
        })
    }
}

/// Convert a raw Raydium position to the protocol-agnostic LPPosition type.
fn raw_to_lp_position(raw: &Position, pool: &PoolState) -> LPPosition {
    let price_lower = tick_to_price(raw.tick_lower);
    let price_upper = tick_to_price(raw.tick_upper);
    let current_price = pool.price_0_in_1();

    let in_range = raw.is_in_range(pool.tick_current);
    let status = if in_range {
        PositionStatus::Active
    } else {
        PositionStatus::OutOfRange
    };

    // Calculate token amounts from liquidity
    // This is a simplified calculation; full implementation would use the
    // concentrated liquidity formulas from crate::il
    let liquidity_dec = Decimal::from(raw.liquidity);

    let (token_a_amount, token_b_amount) = if !in_range && pool.tick_current < raw.tick_lower {
        // All in token A
        (liquidity_dec / Decimal::from(1_000_000), Decimal::ZERO)
    } else if !in_range && pool.tick_current >= raw.tick_upper {
        // All in token B
        (Decimal::ZERO, liquidity_dec / Decimal::from(1_000_000))
    } else {
        // In range - split between tokens (simplified)
        (
            liquidity_dec / Decimal::from(2_000_000),
            liquidity_dec / Decimal::from(2_000_000) * current_price,
        )
    };

    let fees_a = Decimal::from(raw.tokens_owed_0)
        / Decimal::from(10u64.pow(pool.mint_decimals_0 as u32));
    let fees_b = Decimal::from(raw.tokens_owed_1)
        / Decimal::from(10u64.pow(pool.mint_decimals_1 as u32));

    let now = Utc::now();

    LPPosition {
        id: raw.position_address.to_string(),
        protocol: Protocol::Raydium,
        pool_address: raw.pool_id.to_string(),
        owner: raw.nft_mint.to_string(), // NFT mint represents ownership
        status,
        tick_lower: raw.tick_lower,
        tick_upper: raw.tick_upper,
        price_lower,
        price_upper,
        liquidity: liquidity_dec,
        token_a_amount,
        token_b_amount,
        fees_a_unclaimed: fees_a,
        fees_b_unclaimed: fees_b,
        fees_a_total: fees_a, // Would need historical data for total
        fees_b_total: fees_b,
        token_a_deposited: token_a_amount, // Would need historical data
        token_b_deposited: token_b_amount,
        entry_price: current_price, // Would need historical data
        created_at: now,            // Would need historical data
        updated_at: now,
    }
}

/// Parse a Pubkey from account data at a given offset.
fn parse_pubkey(data: &[u8], offset: usize) -> Result<Pubkey, OrcaError> {
    if data.len() < offset + 32 {
        return Err(OrcaError::InvalidAccountData(format!(
            "account data too short to read pubkey at offset {offset}"
        )));
    }
    let bytes: [u8; 32] = data[offset..offset + 32]
        .try_into()
        .map_err(|_| OrcaError::InvalidAccountData("invalid pubkey bytes".into()))?;
    Ok(Pubkey::from(bytes))
}

/// Parse a raw PersonalPosition from account data.
fn parse_raw_position(data: &[u8], position_address: Pubkey) -> Result<Position, OrcaError> {
    let nft_mint = parse_pubkey(data, POSITION_NF_TOKEN_MINT_OFFSET)?;
    let pool_id = parse_pubkey(data, POSITION_POOL_ID_OFFSET)?;

    let tick_lower = i32::from_le_bytes(
        data[POSITION_TICK_LOWER_OFFSET..POSITION_TICK_LOWER_OFFSET + 4]
            .try_into()
            .map_err(|_| OrcaError::InvalidAccountData("invalid tick_lower bytes".into()))?,
    );

    let tick_upper = i32::from_le_bytes(
        data[POSITION_TICK_UPPER_OFFSET..POSITION_TICK_UPPER_OFFSET + 4]
            .try_into()
            .map_err(|_| OrcaError::InvalidAccountData("invalid tick_upper bytes".into()))?,
    );

    let liquidity = u128::from_le_bytes(
        data[POSITION_LIQUIDITY_OFFSET..POSITION_LIQUIDITY_OFFSET + 16]
            .try_into()
            .map_err(|_| OrcaError::InvalidAccountData("invalid liquidity bytes".into()))?,
    );

    let fee_growth_inside_0_last = u128::from_le_bytes(
        data[POSITION_FEE_GROWTH_INSIDE_0_OFFSET..POSITION_FEE_GROWTH_INSIDE_0_OFFSET + 16]
            .try_into()
            .map_err(|_| {
                OrcaError::InvalidAccountData("invalid fee_growth_inside_0 bytes".into())
            })?,
    );

    let fee_growth_inside_1_last = u128::from_le_bytes(
        data[POSITION_FEE_GROWTH_INSIDE_1_OFFSET..POSITION_FEE_GROWTH_INSIDE_1_OFFSET + 16]
            .try_into()
            .map_err(|_| {
                OrcaError::InvalidAccountData("invalid fee_growth_inside_1 bytes".into())
            })?,
    );

    let tokens_owed_0 = u64::from_le_bytes(
        data[POSITION_TOKENS_OWED_0_OFFSET..POSITION_TOKENS_OWED_0_OFFSET + 8]
            .try_into()
            .map_err(|_| OrcaError::InvalidAccountData("invalid tokens_owed_0 bytes".into()))?,
    );

    let tokens_owed_1 = u64::from_le_bytes(
        data[POSITION_TOKENS_OWED_1_OFFSET..POSITION_TOKENS_OWED_1_OFFSET + 8]
            .try_into()
            .map_err(|_| OrcaError::InvalidAccountData("invalid tokens_owed_1 bytes".into()))?,
    );

    Ok(Position {
        position_address,
        nft_mint,
        pool_id,
        tick_lower,
        tick_upper,
        liquidity,
        fee_growth_inside_0_last,
        fee_growth_inside_1_last,
        tokens_owed_0,
        tokens_owed_1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_pool_state_price_zero_sqrt() {
        let state = PoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_0: Pubkey::new_unique(),
            token_mint_1: Pubkey::new_unique(),
            token_vault_0: Pubkey::new_unique(),
            token_vault_1: Pubkey::new_unique(),
            sqrt_price_x64: 0,
            tick_current: 0,
            liquidity: 0,
            fee_rate: 0,
            tick_spacing: 1,
            mint_decimals_0: 9,
            mint_decimals_1: 6,
        };
        assert_eq!(state.price_0_in_1(), Decimal::ZERO);
    }

    #[test]
    fn test_pool_state_price_unit() {
        // sqrt_price = 2^64 means price = 1.0 (before decimal adjustment)
        let state = PoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_0: Pubkey::new_unique(),
            token_mint_1: Pubkey::new_unique(),
            token_vault_0: Pubkey::new_unique(),
            token_vault_1: Pubkey::new_unique(),
            sqrt_price_x64: 1u128 << 64,
            tick_current: 0,
            liquidity: 1_000_000,
            fee_rate: 2500,
            tick_spacing: 60,
            mint_decimals_0: 6,
            mint_decimals_1: 6,
        };
        // With same decimals, price should be 1.0
        let price = state.price_0_in_1();
        assert_eq!(price, Decimal::ONE);
    }

    #[test]
    fn test_pool_state_price_with_decimal_adjustment() {
        // SOL (9 decimals) / USDC (6 decimals)
        let state = PoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_0: Pubkey::new_unique(),
            token_mint_1: Pubkey::new_unique(),
            token_vault_0: Pubkey::new_unique(),
            token_vault_1: Pubkey::new_unique(),
            sqrt_price_x64: 1u128 << 64,
            tick_current: 0,
            liquidity: 1_000_000,
            fee_rate: 2500,
            tick_spacing: 60,
            mint_decimals_0: 9,
            mint_decimals_1: 6,
        };
        // price_raw = 1.0, adjustment = 10^9 / 10^6 = 1000
        let price = state.price_0_in_1();
        assert_eq!(price, Decimal::from(1000));
    }

    #[test]
    fn test_position_is_in_range() {
        let position = Position {
            position_address: Pubkey::new_unique(),
            nft_mint: Pubkey::new_unique(),
            pool_id: Pubkey::new_unique(),
            tick_lower: -1000,
            tick_upper: 1000,
            liquidity: 1_000_000,
            fee_growth_inside_0_last: 0,
            fee_growth_inside_1_last: 0,
            tokens_owed_0: 0,
            tokens_owed_1: 0,
        };

        assert!(position.is_in_range(0));
        assert!(position.is_in_range(-1000)); // inclusive lower
        assert!(!position.is_in_range(1000)); // exclusive upper
        assert!(!position.is_in_range(-1001));
        assert!(!position.is_in_range(1001));
    }

    #[test]
    fn test_parse_pubkey_valid() {
        let mut data = vec![0u8; 64];
        data[10..42].copy_from_slice(&[42u8; 32]);
        let pk = parse_pubkey(&data, 10).unwrap();
        assert_eq!(pk, Pubkey::from([42u8; 32]));
    }

    #[test]
    fn test_parse_pubkey_short_data() {
        let data = vec![0u8; 10];
        assert!(parse_pubkey(&data, 0).is_err());
    }

    #[test]
    fn test_layout_offsets_order() {
        // Sanity check that pool offsets are in order
        const {
            assert!(POOL_TOKEN_MINT_0_OFFSET < POOL_TOKEN_MINT_1_OFFSET);
            assert!(POOL_TOKEN_MINT_1_OFFSET < POOL_TOKEN_VAULT_0_OFFSET);
            assert!(POOL_TOKEN_VAULT_0_OFFSET < POOL_TOKEN_VAULT_1_OFFSET);
            assert!(POOL_TICK_SPACING_OFFSET < POOL_LIQUIDITY_OFFSET);
            assert!(POOL_LIQUIDITY_OFFSET < POOL_SQRT_PRICE_OFFSET);
            assert!(POOL_SQRT_PRICE_OFFSET < POOL_TICK_CURRENT_OFFSET);
        }

        // Sanity check that position offsets are in order
        const {
            assert!(POSITION_NF_TOKEN_MINT_OFFSET < POSITION_POOL_ID_OFFSET);
            assert!(POSITION_POOL_ID_OFFSET < POSITION_TICK_LOWER_OFFSET);
            assert!(POSITION_TICK_LOWER_OFFSET < POSITION_TICK_UPPER_OFFSET);
            assert!(POSITION_TICK_UPPER_OFFSET < POSITION_LIQUIDITY_OFFSET);
            assert!(POSITION_LIQUIDITY_OFFSET < POSITION_FEE_GROWTH_INSIDE_0_OFFSET);
            assert!(POSITION_FEE_GROWTH_INSIDE_0_OFFSET < POSITION_FEE_GROWTH_INSIDE_1_OFFSET);
            assert!(POSITION_FEE_GROWTH_INSIDE_1_OFFSET < POSITION_TOKENS_OWED_0_OFFSET);
            assert!(POSITION_TOKENS_OWED_0_OFFSET < POSITION_TOKENS_OWED_1_OFFSET);
        }
    }

    #[test]
    fn test_discriminators() {
        assert_eq!(POOL_STATE_DISCRIMINATOR.len(), 8);
        assert_eq!(PERSONAL_POSITION_DISCRIMINATOR.len(), 8);
    }

    #[test]
    fn test_raydium_program_id() {
        let pk = Pubkey::from_str(RAYDIUM_CLMM_PROGRAM_ID).unwrap();
        assert_eq!(pk.to_string(), RAYDIUM_CLMM_PROGRAM_ID);
    }

    #[test]
    fn test_raw_to_lp_position_in_range() {
        let raw_position = Position {
            position_address: Pubkey::new_unique(),
            nft_mint: Pubkey::new_unique(),
            pool_id: Pubkey::new_unique(),
            tick_lower: -1000,
            tick_upper: 1000,
            liquidity: 1_000_000_000,
            fee_growth_inside_0_last: 0,
            fee_growth_inside_1_last: 0,
            tokens_owed_0: 1_000_000, // 1 token with 6 decimals
            tokens_owed_1: 2_000_000,
        };

        let pool_state = PoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_0: Pubkey::new_unique(),
            token_mint_1: Pubkey::new_unique(),
            token_vault_0: Pubkey::new_unique(),
            token_vault_1: Pubkey::new_unique(),
            sqrt_price_x64: 1u128 << 64,
            tick_current: 0, // In range
            liquidity: 1_000_000_000,
            fee_rate: 2500,
            tick_spacing: 60,
            mint_decimals_0: 6,
            mint_decimals_1: 6,
        };

        let lp_position = raw_to_lp_position(&raw_position, &pool_state);

        assert_eq!(lp_position.protocol, Protocol::Raydium);
        assert_eq!(lp_position.status, PositionStatus::Active);
        assert_eq!(lp_position.tick_lower, -1000);
        assert_eq!(lp_position.tick_upper, 1000);
        assert_eq!(lp_position.fees_a_unclaimed, dec!(1));
        assert_eq!(lp_position.fees_b_unclaimed, dec!(2));
    }

    #[test]
    fn test_raw_to_lp_position_out_of_range() {
        let raw_position = Position {
            position_address: Pubkey::new_unique(),
            nft_mint: Pubkey::new_unique(),
            pool_id: Pubkey::new_unique(),
            tick_lower: -1000,
            tick_upper: 1000,
            liquidity: 1_000_000_000,
            fee_growth_inside_0_last: 0,
            fee_growth_inside_1_last: 0,
            tokens_owed_0: 0,
            tokens_owed_1: 0,
        };

        let pool_state = PoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_0: Pubkey::new_unique(),
            token_mint_1: Pubkey::new_unique(),
            token_vault_0: Pubkey::new_unique(),
            token_vault_1: Pubkey::new_unique(),
            sqrt_price_x64: 1u128 << 64,
            tick_current: 2000, // Out of range (above)
            liquidity: 1_000_000_000,
            fee_rate: 2500,
            tick_spacing: 60,
            mint_decimals_0: 6,
            mint_decimals_1: 6,
        };

        let lp_position = raw_to_lp_position(&raw_position, &pool_state);

        assert_eq!(lp_position.status, PositionStatus::OutOfRange);
    }
}
