//! Protocol abstraction layer for unified LP management.
//!
//! This module provides a unified interface for interacting with multiple
//! concentrated liquidity protocols (Orca Whirlpools, Raydium CLMM).

use crate::orca::{OrcaClient, OrcaError, OrcaResult, PositionReader};
use crate::raydium::{RaydiumClient, RAYDIUM_CLMM_PROGRAM_ID};
use crate::types::{LPPosition, PoolInfo, Protocol};
use async_trait::async_trait;
use chrono::Utc;
use flowpilot_solana::SolanaClient;
use reqwest;
use rust_decimal::Decimal;
use serde::Deserialize;
use solana_client::rpc_config::RpcProgramAccountsConfig;
use solana_client::rpc_filter::{Memcmp, MemcmpEncodedBytes, RpcFilterType};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::transaction::Transaction;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use tracing::{debug, info, warn};

/// Parameters for opening a new LP position.
#[derive(Debug, Clone)]
pub struct OpenPositionParams {
    /// Pool address to open position in.
    pub pool_address: String,
    /// Lower tick boundary.
    pub tick_lower: i32,
    /// Upper tick boundary.
    pub tick_upper: i32,
    /// Amount of token A to deposit.
    pub token_a_amount: Decimal,
    /// Amount of token B to deposit.
    pub token_b_amount: Decimal,
    /// Maximum slippage tolerance (e.g., 0.01 for 1%).
    pub slippage_tolerance: Decimal,
}

/// Parameters for closing an LP position.
#[derive(Debug, Clone)]
pub struct ClosePositionParams {
    /// Position address to close.
    pub position_address: String,
    /// Minimum amount of token A to receive.
    pub min_token_a: Decimal,
    /// Minimum amount of token B to receive.
    pub min_token_b: Decimal,
}

/// Parameters for collecting fees from a position.
#[derive(Debug, Clone)]
pub struct CollectFeesParams {
    /// Position address to collect fees from.
    pub position_address: String,
}

/// Parameters for adding liquidity to an existing position.
#[derive(Debug, Clone)]
pub struct IncreaseLiquidityParams {
    /// Position address to add liquidity to.
    pub position_address: String,
    /// Amount of token A to add.
    pub token_a_amount: Decimal,
    /// Amount of token B to add.
    pub token_b_amount: Decimal,
    /// Maximum slippage tolerance.
    pub slippage_tolerance: Decimal,
}

/// Parameters for removing liquidity from a position.
#[derive(Debug, Clone)]
pub struct DecreaseLiquidityParams {
    /// Position address to remove liquidity from.
    pub position_address: String,
    /// Amount of liquidity to remove.
    pub liquidity_amount: Decimal,
    /// Minimum amount of token A to receive.
    pub min_token_a: Decimal,
    /// Minimum amount of token B to receive.
    pub min_token_b: Decimal,
}

/// Result of a position transaction.
#[derive(Debug, Clone)]
pub struct PositionTransactionResult {
    /// Transaction signature.
    pub signature: String,
    /// Position address (for open position, this is the new position).
    pub position_address: String,
    /// Amount of token A involved.
    pub token_a_amount: Decimal,
    /// Amount of token B involved.
    pub token_b_amount: Decimal,
}

// ============================================================================
// Orca API Response Types
// ============================================================================

/// Response from Orca's whirlpool list API.
#[derive(Debug, Deserialize)]
struct OrcaWhirlpoolListResponse {
    whirlpools: Vec<OrcaWhirlpoolInfo>,
}

/// Token info within Orca API response.
#[derive(Debug, Deserialize)]
struct OrcaTokenInfo {
    mint: String,
    symbol: String,
    #[serde(default)]
    decimals: u8,
}

/// Volume info within Orca API response.
#[derive(Debug, Deserialize)]
struct OrcaVolumeInfo {
    day: Option<Decimal>,
}

/// Individual whirlpool info from Orca API.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrcaWhirlpoolInfo {
    address: String,
    #[serde(rename = "tokenA")]
    token_a: OrcaTokenInfo,
    #[serde(rename = "tokenB")]
    token_b: OrcaTokenInfo,
    tick_spacing: u16,
    fee_rate: u32,
    #[serde(default)]
    price: Option<Decimal>,
    #[serde(default)]
    tick_current_index: Option<i32>,
    #[serde(default)]
    tvl: Option<Decimal>,
    #[serde(default)]
    volume: Option<OrcaVolumeInfo>,
}

// ============================================================================
// Raydium Pool State Discriminator (for pool discovery)
// ============================================================================

/// Raydium CLMM PoolState discriminator (first 8 bytes of sha256("account:PoolState"))
const RAYDIUM_POOL_STATE_DISCRIMINATOR: [u8; 8] = [247, 237, 227, 245, 215, 195, 222, 70];

/// Minimum size for Raydium pool state account
const RAYDIUM_POOL_MIN_SIZE: usize = 277;

/// Unified trait for LP protocol operations.
///
/// This trait provides a protocol-agnostic interface for managing
/// concentrated liquidity positions across different DEXs.
#[async_trait]
pub trait LPProtocol: PositionReader + Send + Sync {
    /// Get the protocol type.
    fn protocol(&self) -> Protocol;

    /// Build a transaction to open a new position.
    ///
    /// Returns an unsigned transaction that must be signed before submission.
    async fn build_open_position_tx(
        &self,
        params: &OpenPositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction>;

    /// Build a transaction to close a position.
    ///
    /// This withdraws all liquidity and closes the position.
    async fn build_close_position_tx(
        &self,
        params: &ClosePositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction>;

    /// Build a transaction to collect fees from a position.
    async fn build_collect_fees_tx(
        &self,
        params: &CollectFeesParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction>;

    /// Build a transaction to add liquidity to a position.
    async fn build_increase_liquidity_tx(
        &self,
        params: &IncreaseLiquidityParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction>;

    /// Build a transaction to remove liquidity from a position.
    async fn build_decrease_liquidity_tx(
        &self,
        params: &DecreaseLiquidityParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction>;

    /// Get all pools available on this protocol.
    async fn get_pools(&self) -> OrcaResult<Vec<PoolInfo>>;

    /// Get a specific pool by token pair.
    async fn get_pool_by_tokens(
        &self,
        token_a_mint: &str,
        token_b_mint: &str,
    ) -> OrcaResult<Option<PoolInfo>>;
}

/// Multi-protocol client that provides unified access to multiple DEXs.
pub struct MultiProtocolClient {
    /// Orca Whirlpools client.
    orca: Option<OrcaClient>,
    /// Raydium CLMM client.
    raydium: Option<RaydiumClient>,
    /// Default protocol to use when not specified.
    default_protocol: Protocol,
}

impl MultiProtocolClient {
    /// Create a new multi-protocol client with Orca only.
    pub fn with_orca(rpc_url: impl Into<String>) -> Self {
        Self {
            orca: Some(OrcaClient::new(rpc_url)),
            raydium: None,
            default_protocol: Protocol::Orca,
        }
    }

    /// Create a new multi-protocol client with Raydium only.
    pub fn with_raydium(solana: Arc<SolanaClient>) -> OrcaResult<Self> {
        Ok(Self {
            orca: None,
            raydium: Some(RaydiumClient::new(solana)?),
            default_protocol: Protocol::Raydium,
        })
    }

    /// Create a new multi-protocol client with both protocols.
    pub fn new(rpc_url: impl Into<String>, solana: Arc<SolanaClient>) -> OrcaResult<Self> {
        let rpc_url = rpc_url.into();
        Ok(Self {
            orca: Some(OrcaClient::new(rpc_url)),
            raydium: Some(RaydiumClient::new(solana)?),
            default_protocol: Protocol::Orca,
        })
    }

    /// Set the default protocol.
    pub fn set_default_protocol(&mut self, protocol: Protocol) {
        self.default_protocol = protocol;
    }

    /// Get the default protocol.
    pub fn default_protocol(&self) -> Protocol {
        self.default_protocol
    }

    /// Check if a protocol is available.
    pub fn has_protocol(&self, protocol: Protocol) -> bool {
        match protocol {
            Protocol::Orca => self.orca.is_some(),
            Protocol::Raydium => self.raydium.is_some(),
        }
    }

    /// Get a reference to the Orca client if available.
    pub fn orca(&self) -> Option<&OrcaClient> {
        self.orca.as_ref()
    }

    /// Get a reference to the Raydium client if available.
    pub fn raydium(&self) -> Option<&RaydiumClient> {
        self.raydium.as_ref()
    }

    /// Get a protocol client as a trait object.
    ///
    /// Returns the appropriate client for the given protocol, allowing
    /// protocol-agnostic code to work with any supported DEX.
    pub fn client_for(&self, protocol: Protocol) -> OrcaResult<&dyn LPProtocol> {
        match protocol {
            Protocol::Orca => self
                .orca
                .as_ref()
                .map(|c| c as &dyn LPProtocol)
                .ok_or_else(|| OrcaError::Rpc("Orca client not configured".into())),
            Protocol::Raydium => self
                .raydium
                .as_ref()
                .map(|c| c as &dyn LPProtocol)
                .ok_or_else(|| OrcaError::Rpc("Raydium client not configured".into())),
        }
    }

    /// Get the default protocol client as a trait object.
    pub fn default_client(&self) -> OrcaResult<&dyn LPProtocol> {
        self.client_for(self.default_protocol)
    }

    /// Get a position by address from a specific protocol.
    pub async fn get_position(
        &self,
        protocol: Protocol,
        position_address: &str,
    ) -> OrcaResult<LPPosition> {
        match protocol {
            Protocol::Orca => {
                let client = self
                    .orca
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Orca client not configured".into()))?;
                client.get_position(position_address).await
            }
            Protocol::Raydium => {
                let client = self
                    .raydium
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Raydium client not configured".into()))?;
                client.get_position(position_address).await
            }
        }
    }

    /// Get all positions for a wallet from a specific protocol.
    pub async fn get_positions_for_wallet(
        &self,
        protocol: Protocol,
        wallet: &str,
    ) -> OrcaResult<Vec<LPPosition>> {
        match protocol {
            Protocol::Orca => {
                let client = self
                    .orca
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Orca client not configured".into()))?;
                client.get_positions_for_wallet(wallet).await
            }
            Protocol::Raydium => {
                let client = self
                    .raydium
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Raydium client not configured".into()))?;
                client.get_positions_for_wallet(wallet).await
            }
        }
    }

    /// Get all positions for a wallet across all configured protocols.
    pub async fn get_all_positions_for_wallet(
        &self,
        wallet: &str,
    ) -> OrcaResult<HashMap<Protocol, Vec<LPPosition>>> {
        let mut results = HashMap::new();

        if let Some(orca) = &self.orca {
            match orca.get_positions_for_wallet(wallet).await {
                Ok(positions) => {
                    debug!(
                        protocol = "orca",
                        wallet = wallet,
                        count = positions.len(),
                        "fetched positions"
                    );
                    results.insert(Protocol::Orca, positions);
                }
                Err(e) => {
                    warn!(protocol = "orca", error = %e, "failed to fetch positions");
                }
            }
        }

        if let Some(raydium) = &self.raydium {
            match raydium.get_positions_for_wallet(wallet).await {
                Ok(positions) => {
                    debug!(
                        protocol = "raydium",
                        wallet = wallet,
                        count = positions.len(),
                        "fetched positions"
                    );
                    results.insert(Protocol::Raydium, positions);
                }
                Err(e) => {
                    warn!(protocol = "raydium", error = %e, "failed to fetch positions");
                }
            }
        }

        Ok(results)
    }

    /// Get all positions for a wallet as a flat list.
    pub async fn get_all_positions_flat(&self, wallet: &str) -> OrcaResult<Vec<LPPosition>> {
        let by_protocol = self.get_all_positions_for_wallet(wallet).await?;
        Ok(by_protocol.into_values().flatten().collect())
    }

    /// Get pool state from a specific protocol.
    pub async fn get_pool_state(
        &self,
        protocol: Protocol,
        pool_address: &str,
    ) -> OrcaResult<PoolInfo> {
        match protocol {
            Protocol::Orca => {
                let client = self
                    .orca
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Orca client not configured".into()))?;
                client.get_pool_state(pool_address).await
            }
            Protocol::Raydium => {
                let client = self
                    .raydium
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Raydium client not configured".into()))?;
                client.get_pool_state(pool_address).await
            }
        }
    }

    /// Get total position count across all protocols for a wallet.
    pub async fn get_total_position_count(&self, wallet: &str) -> OrcaResult<usize> {
        let positions = self.get_all_positions_flat(wallet).await?;
        Ok(positions.len())
    }

    /// Get positions that are out of range across all protocols.
    pub async fn get_out_of_range_positions(&self, wallet: &str) -> OrcaResult<Vec<LPPosition>> {
        let all_positions = self.get_all_positions_flat(wallet).await?;
        Ok(all_positions
            .into_iter()
            .filter(|p| p.status == crate::types::PositionStatus::OutOfRange)
            .collect())
    }

    /// Get the list of available protocols.
    pub fn available_protocols(&self) -> Vec<Protocol> {
        let mut protocols = Vec::new();
        if self.orca.is_some() {
            protocols.push(Protocol::Orca);
        }
        if self.raydium.is_some() {
            protocols.push(Protocol::Raydium);
        }
        protocols
    }

    /// Open a position on a specific protocol.
    pub async fn open_position(
        &self,
        protocol: Protocol,
        params: &OpenPositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        match protocol {
            Protocol::Orca => {
                let client = self
                    .orca
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Orca client not configured".into()))?;
                LPProtocol::build_open_position_tx(client, params, owner).await
            }
            Protocol::Raydium => {
                let client = self
                    .raydium
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Raydium client not configured".into()))?;
                LPProtocol::build_open_position_tx(client, params, owner).await
            }
        }
    }

    /// Close a position on a specific protocol.
    pub async fn close_position(
        &self,
        protocol: Protocol,
        params: &ClosePositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        match protocol {
            Protocol::Orca => {
                let client = self
                    .orca
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Orca client not configured".into()))?;
                LPProtocol::build_close_position_tx(client, params, owner).await
            }
            Protocol::Raydium => {
                let client = self
                    .raydium
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Raydium client not configured".into()))?;
                LPProtocol::build_close_position_tx(client, params, owner).await
            }
        }
    }

    /// Collect fees from a position on a specific protocol.
    pub async fn collect_fees(
        &self,
        protocol: Protocol,
        params: &CollectFeesParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        match protocol {
            Protocol::Orca => {
                let client = self
                    .orca
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Orca client not configured".into()))?;
                LPProtocol::build_collect_fees_tx(client, params, owner).await
            }
            Protocol::Raydium => {
                let client = self
                    .raydium
                    .as_ref()
                    .ok_or_else(|| OrcaError::Rpc("Raydium client not configured".into()))?;
                LPProtocol::build_collect_fees_tx(client, params, owner).await
            }
        }
    }
}

// ============================================================================
// LPProtocol implementations for OrcaClient and RaydiumClient
// ============================================================================

#[async_trait]
impl LPProtocol for OrcaClient {
    fn protocol(&self) -> Protocol {
        Protocol::Orca
    }

    /// Build an unsigned transaction to open a new concentrated liquidity position.
    ///
    /// ## Parameters
    /// - `params.pool_address`: Whirlpool pool address (base58 string)
    /// - `params.tick_lower`: Lower tick boundary of the position range
    /// - `params.tick_upper`: Upper tick boundary of the position range
    /// - `params.token_a_amount`: Amount of token A to deposit (Decimal, native units)
    /// - `params.token_b_amount`: Amount of token B to deposit (Decimal, native units)
    /// - `params.slippage_tolerance`: Maximum slippage as decimal (0.01 = 1%)
    /// - `owner`: Public key of the position owner
    ///
    /// ## Returns
    /// Unsigned Transaction that must be signed by the owner before submission.
    /// The position mint keypair is generated internally and must be added as a signer.
    ///
    /// ## Note
    /// This method requires the OrcaClient to be configured with a SolanaClient
    /// (use `OrcaClient::with_solana_client`).
    async fn build_open_position_tx(
        &self,
        params: &OpenPositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let pool = Pubkey::from_str(&params.pool_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid pool address: {e}")))?;

        // Convert token amounts to liquidity using a simplified approach
        // In practice, liquidity calculation depends on current price and tick range
        // For now, we use token_a_amount as a proxy for initial liquidity
        let liquidity_amount = params
            .token_a_amount
            .to_string()
            .parse::<u64>()
            .unwrap_or(0);

        // Build the transaction using the unsigned transaction builder
        let result = self
            .build_open_position_unsigned(
                &pool,
                params.tick_lower,
                params.tick_upper,
                liquidity_amount,
                owner,
            )
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to close a position entirely.
    ///
    /// This builds a comprehensive transaction that:
    /// 1. Updates fees and rewards
    /// 2. Collects any unclaimed fees
    /// 3. Removes all remaining liquidity
    /// 4. Closes the position account and burns the NFT
    ///
    /// ## Parameters
    /// - `params.position_address`: Position mint address (base58 string)
    /// - `params.min_token_a`: Minimum token A to receive (slippage protection, Decimal)
    /// - `params.min_token_b`: Minimum token B to receive (slippage protection, Decimal)
    /// - `owner`: Public key of the position owner who will receive funds
    ///
    /// ## Returns
    /// Unsigned Transaction that must be signed by the owner before submission.
    ///
    /// ## Note
    /// This method requires the OrcaClient to be configured with a SolanaClient.
    async fn build_close_position_tx(
        &self,
        params: &ClosePositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_mint = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        let (position_address, _) = OrcaClient::derive_position_pda(&position_mint);

        let result = self
            .build_close_position_unsigned(&position_address, &position_mint, owner)
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to collect fees from a position.
    ///
    /// This builds a transaction with two instructions:
    /// 1. `update_fees_and_rewards` - Updates the position's fee accumulators
    /// 2. `collect_fees_v2` - Collects the fees to the wallet's token accounts
    ///
    /// ## Parameters
    /// - `params.position_address`: Position mint address (base58 string)
    /// - `owner`: Public key of the position owner who will receive fees
    ///
    /// ## Returns
    /// Unsigned Transaction that must be signed by the owner before submission.
    /// Fees are sent to the owner's associated token accounts for each pool token.
    ///
    /// ## Units
    /// Fees are in raw token units (not adjusted for decimals).
    async fn build_collect_fees_tx(
        &self,
        params: &CollectFeesParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_mint = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        let (position_address, _) = OrcaClient::derive_position_pda(&position_mint);

        let result = self
            .build_collect_fees_unsigned(&position_address, &position_mint, owner)
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to add liquidity to an existing position.
    ///
    /// ## Parameters
    /// - `params.position_address`: Position mint address (base58 string)
    /// - `params.token_a_amount`: Amount of token A to add (Decimal, native units)
    /// - `params.token_b_amount`: Amount of token B to add (Decimal, native units)
    /// - `params.slippage_tolerance`: Maximum slippage as decimal (0.01 = 1%)
    /// - `owner`: Public key of the position owner
    ///
    /// ## Returns
    /// Unsigned Transaction that must be signed by the owner before submission.
    ///
    /// ## Note
    /// Token amounts are specified as maximums. The actual amounts deposited
    /// depend on the current pool price and may be less than specified.
    async fn build_increase_liquidity_tx(
        &self,
        params: &IncreaseLiquidityParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_mint = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        let (position_address, _) = OrcaClient::derive_position_pda(&position_mint);

        // Convert token amounts to u64 for the instruction
        let token_max_a = params
            .token_a_amount
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX);
        let token_max_b = params
            .token_b_amount
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX);

        // Calculate liquidity from token amounts (simplified)
        let liquidity_amount = token_max_a as u128;

        let result = self
            .build_increase_liquidity_unsigned(
                &position_address,
                &position_mint,
                liquidity_amount,
                token_max_a,
                token_max_b,
                owner,
            )
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to remove liquidity from a position.
    ///
    /// ## Parameters
    /// - `params.position_address`: Position mint address (base58 string)
    /// - `params.liquidity_amount`: Amount of liquidity to remove (Decimal)
    /// - `params.min_token_a`: Minimum token A to receive (slippage protection, Decimal)
    /// - `params.min_token_b`: Minimum token B to receive (slippage protection, Decimal)
    /// - `owner`: Public key of the position owner
    ///
    /// ## Returns
    /// Unsigned Transaction that must be signed by the owner before submission.
    ///
    /// ## Units
    /// - liquidity_amount: Liquidity units as defined by the Whirlpool program
    /// - min_token amounts: Raw token units (not adjusted for decimals)
    async fn build_decrease_liquidity_tx(
        &self,
        params: &DecreaseLiquidityParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_mint = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        let (position_address, _) = OrcaClient::derive_position_pda(&position_mint);

        // Convert Decimal amounts to u128/u64
        let liquidity_amount = params
            .liquidity_amount
            .to_string()
            .parse::<u128>()
            .unwrap_or(0);
        let token_min_a = params.min_token_a.to_string().parse::<u64>().unwrap_or(0);
        let token_min_b = params.min_token_b.to_string().parse::<u64>().unwrap_or(0);

        let result = self
            .build_decrease_liquidity_unsigned(
                &position_address,
                &position_mint,
                liquidity_amount,
                token_min_a,
                token_min_b,
                owner,
            )
            .await?;

        Ok(result.transaction)
    }

    async fn get_pools(&self) -> OrcaResult<Vec<PoolInfo>> {
        // Query Orca REST API for whirlpool list
        let url = "https://api.orca.so/v1/whirlpool/list";

        let response = reqwest::get(url)
            .await
            .map_err(|e| OrcaError::Rpc(format!("failed to fetch Orca pools: {e}")))?;

        if !response.status().is_success() {
            return Err(OrcaError::Rpc(format!(
                "Orca API returned error status: {}",
                response.status()
            )));
        }

        let api_response: OrcaWhirlpoolListResponse = response
            .json()
            .await
            .map_err(|e| OrcaError::Deserialization(format!("failed to parse Orca API response: {e}")))?;

        let now = Utc::now();
        let pools: Vec<PoolInfo> = api_response
            .whirlpools
            .into_iter()
            .map(|wp| PoolInfo {
                address: wp.address,
                protocol: Protocol::Orca,
                token_a_mint: wp.token_a.mint,
                token_b_mint: wp.token_b.mint,
                token_a_symbol: wp.token_a.symbol,
                token_b_symbol: wp.token_b.symbol,
                token_a_decimals: wp.token_a.decimals,
                token_b_decimals: wp.token_b.decimals,
                current_price: wp.price.unwrap_or(Decimal::ZERO),
                current_tick: wp.tick_current_index.unwrap_or(0),
                tick_spacing: wp.tick_spacing as i32,
                fee_rate_bps: wp.fee_rate / 100, // Convert from 100ths of a bps to bps
                tvl_usd: wp.tvl,
                volume_24h_usd: wp.volume.and_then(|v| v.day),
                fetched_at: now,
            })
            .collect();

        info!(count = pools.len(), "fetched Orca pools from API");
        Ok(pools)
    }

    async fn get_pool_by_tokens(
        &self,
        token_a_mint: &str,
        token_b_mint: &str,
    ) -> OrcaResult<Option<PoolInfo>> {
        let pools = self.get_pools().await?;

        // Find pool matching the token pair (in either order)
        let pool = pools.into_iter().find(|p| {
            (p.token_a_mint == token_a_mint && p.token_b_mint == token_b_mint)
                || (p.token_a_mint == token_b_mint && p.token_b_mint == token_a_mint)
        });

        Ok(pool)
    }
}

#[async_trait]
impl LPProtocol for RaydiumClient {
    fn protocol(&self) -> Protocol {
        Protocol::Raydium
    }

    /// Build an unsigned transaction to open a new Raydium CLMM position.
    async fn build_open_position_tx(
        &self,
        params: &OpenPositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let pool = Pubkey::from_str(&params.pool_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid pool address: {e}")))?;

        // Convert token amounts to u64 for max amounts
        let amount_0_max = params
            .token_a_amount
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX);
        let amount_1_max = params
            .token_b_amount
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX);

        // Use token_a_amount as a proxy for initial liquidity
        let liquidity_amount = params
            .token_a_amount
            .to_string()
            .parse::<u128>()
            .unwrap_or(0);

        let result = self
            .build_open_position_tx(
                &pool,
                params.tick_lower,
                params.tick_upper,
                liquidity_amount,
                amount_0_max,
                amount_1_max,
                owner,
            )
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to close a Raydium CLMM position.
    async fn build_close_position_tx(
        &self,
        params: &ClosePositionParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_address = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        // Fetch the position to get the NFT mint
        let position = self.get_raw_position(&position_address).await?;

        let result = self
            .build_close_position_tx(&position_address, &position.nft_mint, owner)
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to collect fees from a Raydium position.
    async fn build_collect_fees_tx(
        &self,
        params: &CollectFeesParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_address = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        // Fetch the position to get the NFT mint
        let position = self.get_raw_position(&position_address).await?;

        let result = self
            .build_collect_fees_tx(&position_address, &position.nft_mint, owner)
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to add liquidity to a Raydium position.
    async fn build_increase_liquidity_tx(
        &self,
        params: &IncreaseLiquidityParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_address = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        // Fetch the position to get the NFT mint
        let position = self.get_raw_position(&position_address).await?;

        // Convert token amounts to u64 for max amounts
        let amount_0_max = params
            .token_a_amount
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX);
        let amount_1_max = params
            .token_b_amount
            .to_string()
            .parse::<u64>()
            .unwrap_or(u64::MAX);

        // Use token_a_amount as a proxy for liquidity
        let liquidity_amount = params
            .token_a_amount
            .to_string()
            .parse::<u128>()
            .unwrap_or(0);

        let result = self
            .build_increase_liquidity_tx(
                &position_address,
                &position.nft_mint,
                owner,
                liquidity_amount,
                amount_0_max,
                amount_1_max,
            )
            .await?;

        Ok(result.transaction)
    }

    /// Build an unsigned transaction to remove liquidity from a Raydium position.
    async fn build_decrease_liquidity_tx(
        &self,
        params: &DecreaseLiquidityParams,
        owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        let position_address = Pubkey::from_str(&params.position_address)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid position address: {e}")))?;

        // Fetch the position to get the NFT mint
        let position = self.get_raw_position(&position_address).await?;

        // Convert Decimal amounts to u128/u64
        let liquidity_amount = params
            .liquidity_amount
            .to_string()
            .parse::<u128>()
            .unwrap_or(0);
        let amount_0_min = params.min_token_a.to_string().parse::<u64>().unwrap_or(0);
        let amount_1_min = params.min_token_b.to_string().parse::<u64>().unwrap_or(0);

        let result = self
            .build_decrease_liquidity_tx(
                &position_address,
                &position.nft_mint,
                owner,
                liquidity_amount,
                amount_0_min,
                amount_1_min,
            )
            .await?;

        Ok(result.transaction)
    }

    async fn get_pools(&self) -> OrcaResult<Vec<PoolInfo>> {
        // Query Raydium CLMM program accounts to discover pools
        let program_id = Pubkey::from_str(RAYDIUM_CLMM_PROGRAM_ID)
            .map_err(|e| OrcaError::InvalidPubkey(format!("invalid raydium program id: {e}")))?;

        // Filter by pool state discriminator and minimum size
        let config = RpcProgramAccountsConfig {
            filters: Some(vec![
                RpcFilterType::Memcmp(Memcmp::new(
                    0,
                    MemcmpEncodedBytes::Bytes(RAYDIUM_POOL_STATE_DISCRIMINATOR.to_vec()),
                )),
                RpcFilterType::DataSize(RAYDIUM_POOL_MIN_SIZE as u64),
            ]),
            ..Default::default()
        };

        let rpc = self.solana().rpc_arc();

        #[allow(deprecated)]
        let accounts = tokio::task::spawn_blocking(move || {
            rpc.get_program_accounts_with_config(&program_id, config)
        })
        .await
        .map_err(|e| OrcaError::Rpc(format!("task join error: {e}")))?
        .map_err(|e| OrcaError::Rpc(format!("failed to fetch Raydium pools: {e}")))?;

        let now = Utc::now();
        let mut pools = Vec::new();

        for (pubkey, account) in accounts {
            // Parse the pool state to extract basic info
            if let Ok(pool_state) = self.parse_pool_state_from_data(&account.data) {
                pools.push(PoolInfo {
                    address: pubkey.to_string(),
                    protocol: Protocol::Raydium,
                    token_a_mint: pool_state.token_mint_0.to_string(),
                    token_b_mint: pool_state.token_mint_1.to_string(),
                    token_a_symbol: "TOKEN0".to_string(), // Would need token registry lookup
                    token_b_symbol: "TOKEN1".to_string(),
                    token_a_decimals: pool_state.mint_decimals_0,
                    token_b_decimals: pool_state.mint_decimals_1,
                    current_price: pool_state.price_0_in_1(),
                    current_tick: pool_state.tick_current,
                    tick_spacing: pool_state.tick_spacing as i32,
                    fee_rate_bps: pool_state.fee_rate,
                    tvl_usd: None,
                    volume_24h_usd: None,
                    fetched_at: now,
                });
            }
        }

        info!(count = pools.len(), "fetched Raydium pools from on-chain");
        Ok(pools)
    }

    async fn get_pool_by_tokens(
        &self,
        token_a_mint: &str,
        token_b_mint: &str,
    ) -> OrcaResult<Option<PoolInfo>> {
        let pools = self.get_pools().await?;

        // Find pool matching the token pair (in either order)
        let pool = pools.into_iter().find(|p| {
            (p.token_a_mint == token_a_mint && p.token_b_mint == token_b_mint)
                || (p.token_a_mint == token_b_mint && p.token_b_mint == token_a_mint)
        });

        Ok(pool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_multi_protocol_client_orca_only() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        assert!(client.has_protocol(Protocol::Orca));
        assert!(!client.has_protocol(Protocol::Raydium));
        assert_eq!(client.default_protocol(), Protocol::Orca);
        assert_eq!(client.available_protocols(), vec![Protocol::Orca]);
    }

    #[test]
    fn test_open_position_params() {
        let params = OpenPositionParams {
            pool_address: "pool123".into(),
            tick_lower: -1000,
            tick_upper: 1000,
            token_a_amount: Decimal::new(10, 0),
            token_b_amount: Decimal::new(1500, 0),
            slippage_tolerance: Decimal::new(1, 2), // 1%
        };
        assert_eq!(params.tick_lower, -1000);
        assert_eq!(params.tick_upper, 1000);
    }

    #[test]
    fn test_close_position_params() {
        let params = ClosePositionParams {
            position_address: "pos123".into(),
            min_token_a: Decimal::new(9, 0),
            min_token_b: Decimal::new(1400, 0),
        };
        assert_eq!(params.position_address, "pos123");
    }

    #[test]
    fn test_collect_fees_params() {
        let params = CollectFeesParams {
            position_address: "pos123".into(),
        };
        assert_eq!(params.position_address, "pos123");
    }

    #[test]
    fn test_increase_liquidity_params() {
        let params = IncreaseLiquidityParams {
            position_address: "pos123".into(),
            token_a_amount: Decimal::new(5, 0),
            token_b_amount: Decimal::new(750, 0),
            slippage_tolerance: Decimal::new(1, 2),
        };
        assert_eq!(params.token_a_amount, Decimal::new(5, 0));
    }

    #[test]
    fn test_decrease_liquidity_params() {
        let params = DecreaseLiquidityParams {
            position_address: "pos123".into(),
            liquidity_amount: Decimal::new(500, 0),
            min_token_a: Decimal::new(4, 0),
            min_token_b: Decimal::new(600, 0),
        };
        assert_eq!(params.liquidity_amount, Decimal::new(500, 0));
    }

    #[test]
    fn test_position_transaction_result() {
        let result = PositionTransactionResult {
            signature: "sig123".into(),
            position_address: "pos123".into(),
            token_a_amount: Decimal::new(10, 0),
            token_b_amount: Decimal::new(1500, 0),
        };
        assert_eq!(result.signature, "sig123");
        assert_eq!(result.position_address, "pos123");
    }

    #[test]
    fn test_set_default_protocol() {
        let mut client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        assert_eq!(client.default_protocol(), Protocol::Orca);

        client.set_default_protocol(Protocol::Raydium);
        assert_eq!(client.default_protocol(), Protocol::Raydium);
    }

    #[tokio::test]
    #[ignore] // Requires network access to Solana RPC
    async fn test_get_positions_for_wallet_orca() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        let positions = client
            .get_positions_for_wallet(Protocol::Orca, "11111111111111111111111111111111")
            .await
            .unwrap();
        // OrcaClient returns empty vec for wallet with no positions
        assert!(positions.is_empty());
    }

    #[tokio::test]
    #[ignore] // Requires network access to Solana RPC
    async fn test_get_all_positions_flat() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        let positions = client
            .get_all_positions_flat("11111111111111111111111111111111")
            .await
            .unwrap();
        assert!(positions.is_empty());
    }

    #[test]
    fn test_orca_client_protocol() {
        let client = OrcaClient::new("https://api.mainnet-beta.solana.com");
        assert_eq!(client.protocol(), Protocol::Orca);
    }

    #[tokio::test]
    #[ignore = "requires network access to Orca API"]
    async fn test_orca_client_get_pools() {
        let client = OrcaClient::new("https://api.mainnet-beta.solana.com");
        let pools = client.get_pools().await.unwrap();
        assert!(!pools.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires network access to Orca API"]
    async fn test_orca_client_get_pool_by_tokens() {
        let client = OrcaClient::new("https://api.mainnet-beta.solana.com");
        let pool = client
            .get_pool_by_tokens(
                "So11111111111111111111111111111111111111112",
                "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
            )
            .await
            .unwrap();
        assert!(pool.is_none()); // Not implemented yet
    }

    #[tokio::test]
    async fn test_multi_protocol_open_position_not_configured() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        let params = OpenPositionParams {
            pool_address: "pool123".into(),
            tick_lower: -1000,
            tick_upper: 1000,
            token_a_amount: Decimal::new(10, 0),
            token_b_amount: Decimal::new(1500, 0),
            slippage_tolerance: Decimal::new(1, 2),
        };
        let owner = Pubkey::new_unique();

        // Should fail because Raydium is not configured
        let result = client
            .open_position(Protocol::Raydium, &params, &owner)
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_multi_protocol_collect_fees_not_configured() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        let params = CollectFeesParams {
            position_address: "pos123".into(),
        };
        let owner = Pubkey::new_unique();

        // Should fail because Raydium is not configured
        let result = client
            .collect_fees(Protocol::Raydium, &params, &owner)
            .await;
        assert!(result.is_err());
    }

    #[test]
    fn test_client_for_orca() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        let orca_client = client.client_for(Protocol::Orca);
        assert!(orca_client.is_ok());
        assert_eq!(orca_client.unwrap().protocol(), Protocol::Orca);
    }

    #[test]
    fn test_client_for_not_configured() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        let raydium_client = client.client_for(Protocol::Raydium);
        assert!(raydium_client.is_err());
    }

    #[test]
    fn test_default_client() {
        let client = MultiProtocolClient::with_orca("https://api.mainnet-beta.solana.com");
        let default_client = client.default_client();
        assert!(default_client.is_ok());
        assert_eq!(default_client.unwrap().protocol(), Protocol::Orca);
    }
}
