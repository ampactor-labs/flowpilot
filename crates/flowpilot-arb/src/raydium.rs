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
    /// AMM authority PDA (derived from pool_id)
    pub amm_authority: Pubkey,
    /// AMM open orders account (Serum)
    pub amm_open_orders: Pubkey,
    /// AMM target orders account
    pub amm_target_orders: Pubkey,
    /// Token A vault (pool's token account)
    pub token_a_vault: Pubkey,
    /// Token B vault (pool's token account)
    pub token_b_vault: Pubkey,
    /// Serum/OpenBook market address
    pub serum_market: Pubkey,
    /// Serum bids account
    pub serum_bids: Pubkey,
    /// Serum asks account
    pub serum_asks: Pubkey,
    /// Serum event queue
    pub serum_event_queue: Pubkey,
    /// Serum coin vault (token A)
    pub serum_coin_vault: Pubkey,
    /// Serum PC vault (token B)
    pub serum_pc_vault: Pubkey,
    /// Serum vault signer PDA
    pub serum_vault_signer: Pubkey,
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
const AMM_OPEN_ORDERS_OFFSET: usize = 72;
const AMM_TARGET_ORDERS_OFFSET: usize = 104;
const TOKEN_A_VAULT_OFFSET: usize = 336;
const TOKEN_B_VAULT_OFFSET: usize = 368;
const TOKEN_A_MINT_OFFSET: usize = 400;
const TOKEN_B_MINT_OFFSET: usize = 432;
const SERUM_MARKET_OFFSET: usize = 464;

impl RaydiumClient {
    /// Create a new Raydium client.
    pub fn new(solana: std::sync::Arc<SolanaClient>) -> Self {
        Self { solana }
    }

    /// Fetch pool state from on-chain account data.
    pub async fn get_pool_state(
        &self,
        pool_id: &Pubkey,
    ) -> Result<RaydiumPoolState, FlowpilotError> {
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

        // Parse AMM accounts from pool data
        let amm_open_orders = parse_pubkey(&data, AMM_OPEN_ORDERS_OFFSET)?;
        let amm_target_orders = parse_pubkey(&data, AMM_TARGET_ORDERS_OFFSET)?;
        let token_a_vault = parse_pubkey(&data, TOKEN_A_VAULT_OFFSET)?;
        let token_b_vault = parse_pubkey(&data, TOKEN_B_VAULT_OFFSET)?;
        let token_a_mint = parse_pubkey(&data, TOKEN_A_MINT_OFFSET)?;
        let token_b_mint = parse_pubkey(&data, TOKEN_B_MINT_OFFSET)?;
        let serum_market = parse_pubkey(&data, SERUM_MARKET_OFFSET)?;

        // Derive AMM authority PDA
        let amm_authority = derive_amm_authority(pool_id);

        // Fetch Serum market data to get bids, asks, event queue, and vaults
        let serum_data = self.solana.get_account_data(&serum_market).await?;
        let (serum_bids, serum_asks, serum_event_queue, serum_coin_vault, serum_pc_vault) =
            parse_serum_market(&serum_data)?;

        // Derive Serum vault signer
        let serum_vault_signer = derive_serum_vault_signer(&serum_market, &serum_data)?;

        // Fetch vault balances to get current reserves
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
            amm_authority,
            amm_open_orders,
            amm_target_orders,
            token_a_vault,
            token_b_vault,
            serum_market,
            serum_bids,
            serum_asks,
            serum_event_queue,
            serum_coin_vault,
            serum_pc_vault,
            serum_vault_signer,
        })
    }
}

/// Raydium AMM V4 program ID (mainnet)
pub const RAYDIUM_AMM_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("675kPX9MHTjS2zt1qfr1NYHuzeLXfr3vSsoNUxc1X5R9");

/// OpenBook/Serum DEX program ID (mainnet)
pub const SERUM_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("srmqPvymJeFKQ4zGQed1GFppgkRHL9kaELCbyksJtPX");

/// Derive the AMM authority PDA for a given pool.
fn derive_amm_authority(pool_id: &Pubkey) -> Pubkey {
    let seeds: &[&[u8]] = &[
        b"amm authority",
        pool_id.as_ref(),
    ];
    let (authority, _bump) = Pubkey::find_program_address(seeds, &RAYDIUM_AMM_PROGRAM_ID);
    authority
}

/// Parse Serum/OpenBook market account to extract bids, asks, event queue, and vaults.
fn parse_serum_market(
    data: &[u8],
) -> Result<(Pubkey, Pubkey, Pubkey, Pubkey, Pubkey), FlowpilotError> {
    // OpenBook/Serum DEX v3 market account layout offsets
    // Layout: [5 discriminator][8 padding][32 own_address][8 vault_signer_nonce]
    //         [32 base_mint][32 quote_mint][32 base_vault][32 quote_vault]
    //         [8 base_deposits_total][8 base_fees_accrued][8 quote_deposits_total][8 quote_fees_accrued]
    //         [8 base_lot_size][8 quote_lot_size][8 fee_rate_bps][8 referrer_rebates_accrued]
    //         [32 request_queue][32 event_queue][32 bids][32 asks]
    const COIN_VAULT_OFFSET: usize = 77; // base_vault offset
    const PC_VAULT_OFFSET: usize = 109; // quote_vault offset
    const EVENT_QUEUE_OFFSET: usize = 229; // event_queue offset
    const BIDS_OFFSET: usize = 261; // bids offset
    const ASKS_OFFSET: usize = 293; // asks offset

    if data.len() < PC_VAULT_OFFSET + 32 {
        return Err(FlowpilotError::SolanaRpc(
            "serum market account too small".into(),
        ));
    }

    let bids = parse_pubkey(data, BIDS_OFFSET)?;
    let asks = parse_pubkey(data, ASKS_OFFSET)?;
    let event_queue = parse_pubkey(data, EVENT_QUEUE_OFFSET)?;
    let coin_vault = parse_pubkey(data, COIN_VAULT_OFFSET)?;
    let pc_vault = parse_pubkey(data, PC_VAULT_OFFSET)?;

    Ok((bids, asks, event_queue, coin_vault, pc_vault))
}

/// Derive Serum vault signer PDA from market data.
fn derive_serum_vault_signer(market: &Pubkey, data: &[u8]) -> Result<Pubkey, FlowpilotError> {
    // Vault signer nonce is stored at offset 45 in the market account
    const VAULT_SIGNER_NONCE_OFFSET: usize = 45;
    if data.len() < VAULT_SIGNER_NONCE_OFFSET + 8 {
        return Err(FlowpilotError::SolanaRpc(
            "serum market data too short for vault signer nonce".into(),
        ));
    }
    let nonce = u64::from_le_bytes(
        data[VAULT_SIGNER_NONCE_OFFSET..VAULT_SIGNER_NONCE_OFFSET + 8]
            .try_into()
            .map_err(|_| FlowpilotError::SolanaRpc("invalid vault signer nonce".into()))?,
    );

    // Create vault signer PDA using market address and nonce
    let vault_signer = Pubkey::create_program_address(
        &[market.as_ref(), &nonce.to_le_bytes()],
        &SERUM_PROGRAM_ID,
    )
    .map_err(|_| FlowpilotError::SolanaRpc("failed to derive serum vault signer".into()))?;

    Ok(vault_signer)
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

    fn create_test_pool(reserve_a: u64, reserve_b: u64) -> RaydiumPoolState {
        RaydiumPoolState {
            pool_id: Pubkey::new_unique(),
            token_a_mint: Pubkey::new_unique(),
            token_b_mint: Pubkey::new_unique(),
            token_a_reserve: reserve_a,
            token_b_reserve: reserve_b,
            amm_authority: Pubkey::new_unique(),
            amm_open_orders: Pubkey::new_unique(),
            amm_target_orders: Pubkey::new_unique(),
            token_a_vault: Pubkey::new_unique(),
            token_b_vault: Pubkey::new_unique(),
            serum_market: Pubkey::new_unique(),
            serum_bids: Pubkey::new_unique(),
            serum_asks: Pubkey::new_unique(),
            serum_event_queue: Pubkey::new_unique(),
            serum_coin_vault: Pubkey::new_unique(),
            serum_pc_vault: Pubkey::new_unique(),
            serum_vault_signer: Pubkey::new_unique(),
        }
    }

    #[test]
    fn test_spot_price_a_in_b() {
        let pool = create_test_pool(1_000_000, 100_000_000);
        // price = 100_000_000 / 1_000_000 = 100
        assert_eq!(pool.spot_price_a_in_b(), dec!(100));
    }

    #[test]
    fn test_spot_price_b_in_a() {
        let pool = create_test_pool(1_000_000, 100_000_000);
        // price = 1_000_000 / 100_000_000 = 0.01
        assert_eq!(pool.spot_price_b_in_a(), dec!(0.01));
    }

    #[test]
    fn test_spot_price_zero_reserve_a() {
        let pool = create_test_pool(0, 100_000_000);
        assert_eq!(pool.spot_price_a_in_b(), Decimal::ZERO);
    }

    #[test]
    fn test_spot_price_zero_reserve_b() {
        let pool = create_test_pool(1_000_000, 0);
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
