//! Solana blockchain connection configuration.
//!
//! Contains [`SolanaConfig`] for RPC endpoints, wallet keypair path, and
//! Jito block engine integration.

use serde::{Deserialize, Serialize};

/// Configuration for Solana blockchain connection.
///
/// Required for arbitrage and LP strategies that operate on Solana DEXes.
/// Includes RPC endpoints, wallet keypair, and Jito integration.
///
/// ## Parameters
/// - `rpc_url`: Solana RPC endpoint URL. Required.
/// - `ws_url`: WebSocket URL for subscriptions. Optional; derived from rpc_url if omitted.
/// - `keypair_path`: Path to wallet keypair JSON file. Required.
/// - `jito_block_engine_url`: Jito block engine URL. Default: mainnet.
/// - `commitment`: Transaction commitment level. Default: "confirmed".
///
/// ## Security
/// - Never commit keypair files to version control
/// - Use appropriate file permissions (chmod 600) on keypair files
///
/// ## Example TOML
/// ```toml
/// [solana]
/// rpc_url = "https://api.mainnet-beta.solana.com"
/// ws_url = "wss://api.mainnet-beta.solana.com"
/// keypair_path = "/path/to/keypair.json"
/// commitment = "confirmed"
/// jito_block_engine_url = "https://mainnet.block-engine.jito.wtf"
/// ```
#[derive(Debug, Deserialize, Serialize)]
pub struct SolanaConfig {
    /// Solana RPC endpoint URL.
    /// Use a reliable RPC provider for production (Helius, Triton, etc.).
    pub rpc_url: String,
    /// WebSocket URL for real-time subscriptions.
    /// If omitted, derived from rpc_url by replacing https with wss.
    pub ws_url: Option<String>,
    /// Path to the wallet keypair JSON file.
    /// This wallet will sign and pay for all transactions.
    pub keypair_path: String,
    /// Jito block engine URL for MEV-protected transactions.
    /// Default: `https://mainnet.block-engine.jito.wtf`.
    #[serde(default = "default_jito_url")]
    pub jito_block_engine_url: String,
    /// Transaction commitment level.
    /// Options: "processed", "confirmed", "finalized".
    /// Default: "confirmed" (good balance of speed and reliability).
    #[serde(default = "default_commitment")]
    pub commitment: String,
}

pub(super) fn default_jito_url() -> String {
    "https://mainnet.block-engine.jito.wtf".into()
}

pub(super) fn default_commitment() -> String {
    "confirmed".into()
}
