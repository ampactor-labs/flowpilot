use flowpilot_core::FlowpilotError;
use flowpilot_solana::SolanaClient;
use rust_decimal::Decimal;
use solana_sdk::pubkey::Pubkey;
use tracing::{debug, warn};

/// Raydium AMM pool state, parsed from on-chain account data.
#[derive(Debug, Clone)]
pub struct RaydiumPoolState {
    pub pool_id: Pubkey,
    pub token_a_mint: Pubkey,
    pub token_b_mint: Pubkey,
    pub token_a_reserve: u64,
    pub token_b_reserve: u64,
}

impl RaydiumPoolState {
    /// Compute the spot price of token A in terms of token B.
    /// price = reserve_b / reserve_a
    pub fn spot_price_a_in_b(&self) -> Decimal {
        if self.token_a_reserve == 0 {
            return Decimal::ZERO;
        }
        Decimal::from(self.token_b_reserve) / Decimal::from(self.token_a_reserve)
    }

    /// Compute the spot price of token B in terms of token A.
    /// price = reserve_a / reserve_b
    pub fn spot_price_b_in_a(&self) -> Decimal {
        if self.token_b_reserve == 0 {
            return Decimal::ZERO;
        }
        Decimal::from(self.token_a_reserve) / Decimal::from(self.token_b_reserve)
    }
}

/// Client for fetching Raydium AMM pool states from on-chain data.
pub struct RaydiumClient {
    solana: std::sync::Arc<SolanaClient>,
}

// Raydium AMM V4 account data layout offsets
// Based on Raydium AMM program account structure
const STATUS_OFFSET: usize = 0;
const TOKEN_A_VAULT_OFFSET: usize = 336;
const TOKEN_B_VAULT_OFFSET: usize = 368;
const TOKEN_A_MINT_OFFSET: usize = 400;
const TOKEN_B_MINT_OFFSET: usize = 432;

impl RaydiumClient {
    /// Create a new Raydium client.
    pub fn new(solana: std::sync::Arc<SolanaClient>) -> Self {
        Self { solana }
    }

    /// Fetch pool state from on-chain account data.
    pub async fn get_pool_state(&self, pool_id: &Pubkey) -> Result<RaydiumPoolState, FlowpilotError> {
        let data = self.solana.get_account_data(pool_id).await?;

        if data.len() < 500 {
            return Err(FlowpilotError::SolanaRpc(format!(
                "raydium pool account too small: {} bytes",
                data.len()
            )));
        }

        let status = data[STATUS_OFFSET];
        if status == 0 {
            warn!(pool = %pool_id, "raydium pool is not initialized");
        }

        let token_a_mint = parse_pubkey(&data, TOKEN_A_MINT_OFFSET)?;
        let token_b_mint = parse_pubkey(&data, TOKEN_B_MINT_OFFSET)?;

        // Fetch vault balances to get current reserves
        let token_a_vault = parse_pubkey(&data, TOKEN_A_VAULT_OFFSET)?;
        let token_b_vault = parse_pubkey(&data, TOKEN_B_VAULT_OFFSET)?;

        let (a_data, b_data) = tokio::join!(
            self.solana.get_account_data(&token_a_vault),
            self.solana.get_account_data(&token_b_vault),
        );

        let token_a_reserve = parse_token_balance(&a_data?)?;
        let token_b_reserve = parse_token_balance(&b_data?)?;

        debug!(
            pool = %pool_id,
            reserve_a = token_a_reserve,
            reserve_b = token_b_reserve,
            "raydium pool state fetched"
        );

        Ok(RaydiumPoolState {
            pool_id: *pool_id,
            token_a_mint,
            token_b_mint,
            token_a_reserve,
            token_b_reserve,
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

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_spot_price_a_in_b() {
        let pool = RaydiumPoolState {
            pool_id: Pubkey::new_unique(),
            token_a_mint: Pubkey::new_unique(),
            token_b_mint: Pubkey::new_unique(),
            token_a_reserve: 1_000_000,
            token_b_reserve: 100_000_000,
        };
        // price = 100_000_000 / 1_000_000 = 100
        assert_eq!(pool.spot_price_a_in_b(), dec!(100));
    }

    #[test]
    fn test_spot_price_b_in_a() {
        let pool = RaydiumPoolState {
            pool_id: Pubkey::new_unique(),
            token_a_mint: Pubkey::new_unique(),
            token_b_mint: Pubkey::new_unique(),
            token_a_reserve: 1_000_000,
            token_b_reserve: 100_000_000,
        };
        // price = 1_000_000 / 100_000_000 = 0.01
        assert_eq!(pool.spot_price_b_in_a(), dec!(0.01));
    }

    #[test]
    fn test_spot_price_zero_reserve_a() {
        let pool = RaydiumPoolState {
            pool_id: Pubkey::new_unique(),
            token_a_mint: Pubkey::new_unique(),
            token_b_mint: Pubkey::new_unique(),
            token_a_reserve: 0,
            token_b_reserve: 100_000_000,
        };
        assert_eq!(pool.spot_price_a_in_b(), Decimal::ZERO);
    }

    #[test]
    fn test_spot_price_zero_reserve_b() {
        let pool = RaydiumPoolState {
            pool_id: Pubkey::new_unique(),
            token_a_mint: Pubkey::new_unique(),
            token_b_mint: Pubkey::new_unique(),
            token_a_reserve: 1_000_000,
            token_b_reserve: 0,
        };
        assert_eq!(pool.spot_price_b_in_a(), Decimal::ZERO);
    }

    #[test]
    fn test_parse_pubkey_valid() {
        let mut data = vec![0u8; 64];
        data[32..64].copy_from_slice(&[1u8; 32]);
        let pk = parse_pubkey(&data, 32).unwrap();
        assert_eq!(pk, Pubkey::from([1u8; 32]));
    }

    #[test]
    fn test_parse_pubkey_too_short() {
        let data = vec![0u8; 10];
        assert!(parse_pubkey(&data, 0).is_err());
    }

    #[test]
    fn test_parse_token_balance_valid() {
        let mut data = vec![0u8; 165];
        let amount: u64 = 42_000_000;
        data[64..72].copy_from_slice(&amount.to_le_bytes());
        assert_eq!(parse_token_balance(&data).unwrap(), 42_000_000);
    }

    #[test]
    fn test_parse_token_balance_too_short() {
        let data = vec![0u8; 50];
        assert!(parse_token_balance(&data).is_err());
    }
}
