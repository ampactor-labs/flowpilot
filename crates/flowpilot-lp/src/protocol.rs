//! Protocol abstraction layer for unified LP management.
//!
//! This module provides a unified interface for interacting with multiple
//! concentrated liquidity protocols (Orca Whirlpools, Raydium CLMM).

use crate::orca::{OrcaClient, OrcaError, OrcaResult, PositionReader};
use crate::raydium::RaydiumClient;
use crate::types::{LPPosition, PoolInfo, Protocol};
use flowpilot_solana::SolanaClient;
use async_trait::async_trait;
use rust_decimal::Decimal;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::transaction::Transaction;
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{debug, warn};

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
                let client = self.orca.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Orca client not configured".into())
                })?;
                client.get_position(position_address).await
            }
            Protocol::Raydium => {
                let client = self.raydium.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Raydium client not configured".into())
                })?;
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
                let client = self.orca.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Orca client not configured".into())
                })?;
                client.get_positions_for_wallet(wallet).await
            }
            Protocol::Raydium => {
                let client = self.raydium.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Raydium client not configured".into())
                })?;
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
                let client = self.orca.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Orca client not configured".into())
                })?;
                client.get_pool_state(pool_address).await
            }
            Protocol::Raydium => {
                let client = self.raydium.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Raydium client not configured".into())
                })?;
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
                let client = self.orca.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Orca client not configured".into())
                })?;
                client.build_open_position_tx(params, owner).await
            }
            Protocol::Raydium => {
                let client = self.raydium.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Raydium client not configured".into())
                })?;
                client.build_open_position_tx(params, owner).await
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
                let client = self.orca.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Orca client not configured".into())
                })?;
                client.build_close_position_tx(params, owner).await
            }
            Protocol::Raydium => {
                let client = self.raydium.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Raydium client not configured".into())
                })?;
                client.build_close_position_tx(params, owner).await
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
                let client = self.orca.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Orca client not configured".into())
                })?;
                client.build_collect_fees_tx(params, owner).await
            }
            Protocol::Raydium => {
                let client = self.raydium.as_ref().ok_or_else(|| {
                    OrcaError::Rpc("Raydium client not configured".into())
                })?;
                client.build_collect_fees_tx(params, owner).await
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

    async fn build_open_position_tx(
        &self,
        params: &OpenPositionParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        // TODO: Implement using OrcaClient::open_position
        // This requires a Wallet, not just a Pubkey, so we return not implemented for now
        Err(OrcaError::Transaction(format!(
            "open_position not yet implemented for pool {}",
            params.pool_address
        )))
    }

    async fn build_close_position_tx(
        &self,
        params: &ClosePositionParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "close_position not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn build_collect_fees_tx(
        &self,
        params: &CollectFeesParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "collect_fees not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn build_increase_liquidity_tx(
        &self,
        params: &IncreaseLiquidityParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "increase_liquidity not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn build_decrease_liquidity_tx(
        &self,
        params: &DecreaseLiquidityParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "decrease_liquidity not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn get_pools(&self) -> OrcaResult<Vec<PoolInfo>> {
        // TODO: Implement pool discovery
        Ok(vec![])
    }

    async fn get_pool_by_tokens(
        &self,
        _token_a_mint: &str,
        _token_b_mint: &str,
    ) -> OrcaResult<Option<PoolInfo>> {
        // TODO: Implement pool lookup by token pair
        Ok(None)
    }
}

#[async_trait]
impl LPProtocol for RaydiumClient {
    fn protocol(&self) -> Protocol {
        Protocol::Raydium
    }

    async fn build_open_position_tx(
        &self,
        params: &OpenPositionParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "open_position not yet implemented for pool {}",
            params.pool_address
        )))
    }

    async fn build_close_position_tx(
        &self,
        params: &ClosePositionParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "close_position not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn build_collect_fees_tx(
        &self,
        params: &CollectFeesParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "collect_fees not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn build_increase_liquidity_tx(
        &self,
        params: &IncreaseLiquidityParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "increase_liquidity not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn build_decrease_liquidity_tx(
        &self,
        params: &DecreaseLiquidityParams,
        _owner: &Pubkey,
    ) -> OrcaResult<Transaction> {
        Err(OrcaError::Transaction(format!(
            "decrease_liquidity not yet implemented for position {}",
            params.position_address
        )))
    }

    async fn get_pools(&self) -> OrcaResult<Vec<PoolInfo>> {
        // TODO: Implement pool discovery
        Ok(vec![])
    }

    async fn get_pool_by_tokens(
        &self,
        _token_a_mint: &str,
        _token_b_mint: &str,
    ) -> OrcaResult<Option<PoolInfo>> {
        // TODO: Implement pool lookup by token pair
        Ok(None)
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
    async fn test_orca_client_get_pools() {
        let client = OrcaClient::new("https://api.mainnet-beta.solana.com");
        let pools = client.get_pools().await.unwrap();
        assert!(pools.is_empty()); // Not implemented yet
    }

    #[tokio::test]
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
        let result = client.open_position(Protocol::Raydium, &params, &owner).await;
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
        let result = client.collect_fees(Protocol::Raydium, &params, &owner).await;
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
