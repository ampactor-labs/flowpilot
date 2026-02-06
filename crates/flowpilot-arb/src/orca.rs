use flowpilot_core::FlowpilotError;
use flowpilot_solana::SolanaClient;
use rust_decimal::Decimal;
use solana_sdk::pubkey::Pubkey;
use tracing::debug;

/// Orca Whirlpool state parsed from on-chain account data.
#[derive(Debug, Clone)]
pub struct WhirlpoolState {
    pub pool_address: Pubkey,
    pub token_mint_a: Pubkey,
    pub token_mint_b: Pubkey,
    pub token_vault_a: Pubkey,
    pub token_vault_b: Pubkey,
    pub sqrt_price: u128,
    pub tick_current_index: i32,
    pub tick_spacing: u16,
    pub liquidity: u128,
}

// Orca Whirlpool account data layout offsets
// Layout: discriminator(8) + whirlpools_config(32) + token_mint_a(32) + token_vault_a(32) +
//         token_mint_b(32) + token_vault_b(32) + tick_spacing(2) + tick_spacing_seed(2) +
//         fee_rate(2) + protocol_fee_rate(2) + liquidity(16) + sqrt_price(16) + tick_current_index(4) + ...
const WHIRLPOOL_DISCRIMINATOR_SIZE: usize = 8;
const TOKEN_MINT_A_OFFSET: usize = WHIRLPOOL_DISCRIMINATOR_SIZE + 32; // after whirlpools_config
const TOKEN_VAULT_A_OFFSET: usize = TOKEN_MINT_A_OFFSET + 32;
const TOKEN_MINT_B_OFFSET: usize = TOKEN_VAULT_A_OFFSET + 32;
const TOKEN_VAULT_B_OFFSET: usize = TOKEN_MINT_B_OFFSET + 32;
const TICK_SPACING_OFFSET: usize = TOKEN_VAULT_B_OFFSET + 32;
const LIQUIDITY_OFFSET: usize = TICK_SPACING_OFFSET + 2 + 2 + 2 + 2; // after tick_spacing_seed, fee_rate, protocol_fee_rate
const SQRT_PRICE_OFFSET: usize = LIQUIDITY_OFFSET + 16;
const TICK_CURRENT_INDEX_OFFSET: usize = SQRT_PRICE_OFFSET + 16;

impl WhirlpoolState {
    /// Compute the price of token A in terms of token B from sqrt_price.
    /// sqrt_price is stored as a Q64.64 fixed-point number.
    /// price = (sqrt_price / 2^64)^2
    pub fn price_a_in_b(&self, decimals_a: u8, decimals_b: u8) -> Decimal {
        if self.sqrt_price == 0 {
            return Decimal::ZERO;
        }

        // sqrt_price is a Q64.64 fixed-point number
        // price = (sqrt_price / 2^64)^2
        let sqrt_price_dec = Decimal::from(self.sqrt_price);
        let q64 = Decimal::from(1u128 << 64);
        let normalized = sqrt_price_dec / q64;
        let raw_price = normalized * normalized;

        // Adjust for decimal differences
        let decimal_adjustment = Decimal::from(10u64.pow(decimals_a as u32))
            / Decimal::from(10u64.pow(decimals_b as u32));

        raw_price * decimal_adjustment
    }
}

/// Client for fetching Orca Whirlpool data from on-chain accounts.
pub struct OrcaClient {
    solana: std::sync::Arc<SolanaClient>,
}

impl OrcaClient {
    /// Create a new Orca client.
    pub fn new(solana: std::sync::Arc<SolanaClient>) -> Self {
        Self { solana }
    }

    /// Fetch whirlpool state from an on-chain account.
    pub async fn get_pool_state(
        &self,
        pool_address: &Pubkey,
    ) -> Result<WhirlpoolState, FlowpilotError> {
        let data = self.solana.get_account_data(pool_address).await?;

        if data.len() < LIQUIDITY_OFFSET + 16 {
            return Err(FlowpilotError::SolanaRpc(format!(
                "whirlpool account data too small: {} bytes",
                data.len()
            )));
        }

        let token_mint_a = parse_pubkey(&data, TOKEN_MINT_A_OFFSET)?;
        let token_vault_a = parse_pubkey(&data, TOKEN_VAULT_A_OFFSET)?;
        let token_mint_b = parse_pubkey(&data, TOKEN_MINT_B_OFFSET)?;
        let token_vault_b = parse_pubkey(&data, TOKEN_VAULT_B_OFFSET)?;

        let tick_spacing = u16::from_le_bytes(
            data[TICK_SPACING_OFFSET..TICK_SPACING_OFFSET + 2]
                .try_into()
                .map_err(|_| FlowpilotError::SolanaRpc("invalid tick_spacing bytes".into()))?,
        );

        let sqrt_price = u128::from_le_bytes(
            data[SQRT_PRICE_OFFSET..SQRT_PRICE_OFFSET + 16]
                .try_into()
                .map_err(|_| FlowpilotError::SolanaRpc("invalid sqrt_price bytes".into()))?,
        );

        let tick_current_index = i32::from_le_bytes(
            data[TICK_CURRENT_INDEX_OFFSET..TICK_CURRENT_INDEX_OFFSET + 4]
                .try_into()
                .map_err(|_| {
                    FlowpilotError::SolanaRpc("invalid tick_current_index bytes".into())
                })?,
        );

        let liquidity = u128::from_le_bytes(
            data[LIQUIDITY_OFFSET..LIQUIDITY_OFFSET + 16]
                .try_into()
                .map_err(|_| FlowpilotError::SolanaRpc("invalid liquidity bytes".into()))?,
        );

        debug!(
            pool = %pool_address,
            sqrt_price,
            tick = tick_current_index,
            tick_spacing,
            liquidity,
            "orca whirlpool state fetched"
        );

        Ok(WhirlpoolState {
            pool_address: *pool_address,
            token_mint_a,
            token_vault_a,
            token_mint_b,
            token_vault_b,
            sqrt_price,
            tick_current_index,
            tick_spacing,
            liquidity,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_price_a_in_b_zero_sqrt() {
        let state = WhirlpoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_a: Pubkey::new_unique(),
            token_vault_a: Pubkey::new_unique(),
            token_mint_b: Pubkey::new_unique(),
            token_vault_b: Pubkey::new_unique(),
            sqrt_price: 0,
            tick_current_index: 0,
            tick_spacing: 64,
            liquidity: 0,
        };
        assert_eq!(state.price_a_in_b(9, 6), Decimal::ZERO);
    }

    #[test]
    fn test_price_a_in_b_unit_price() {
        // sqrt_price = 2^64 means price = 1.0 (before decimal adjustment)
        let state = WhirlpoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_a: Pubkey::new_unique(),
            token_vault_a: Pubkey::new_unique(),
            token_mint_b: Pubkey::new_unique(),
            token_vault_b: Pubkey::new_unique(),
            sqrt_price: 1u128 << 64,
            tick_current_index: 0,
            tick_spacing: 64,
            liquidity: 1_000_000,
        };
        // With same decimals, price should be 1.0
        let price = state.price_a_in_b(6, 6);
        assert_eq!(price, Decimal::ONE);
    }

    #[test]
    fn test_price_a_in_b_with_decimal_adjustment() {
        // SOL (9 decimals) / USDC (6 decimals)
        let state = WhirlpoolState {
            pool_address: Pubkey::new_unique(),
            token_mint_a: Pubkey::new_unique(),
            token_vault_a: Pubkey::new_unique(),
            token_mint_b: Pubkey::new_unique(),
            token_vault_b: Pubkey::new_unique(),
            sqrt_price: 1u128 << 64,
            tick_current_index: 0,
            tick_spacing: 64,
            liquidity: 1_000_000,
        };
        // price_raw = 1.0, adjustment = 10^9 / 10^6 = 1000
        let price = state.price_a_in_b(9, 6);
        assert_eq!(price, Decimal::from(1000));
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
    fn test_layout_offsets_order() {
        // Sanity check that offsets are in order
        const {
            assert!(TOKEN_MINT_A_OFFSET < TOKEN_VAULT_A_OFFSET);
            assert!(TOKEN_VAULT_A_OFFSET < TOKEN_MINT_B_OFFSET);
            assert!(TOKEN_MINT_B_OFFSET < TOKEN_VAULT_B_OFFSET);
            assert!(TOKEN_VAULT_B_OFFSET < TICK_SPACING_OFFSET);
            assert!(TICK_SPACING_OFFSET < LIQUIDITY_OFFSET);
            assert!(LIQUIDITY_OFFSET < SQRT_PRICE_OFFSET);
            assert!(SQRT_PRICE_OFFSET < TICK_CURRENT_INDEX_OFFSET);
        }
    }
}
