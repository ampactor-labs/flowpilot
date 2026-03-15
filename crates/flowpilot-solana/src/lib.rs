//! Solana blockchain integration for flowpilot.
//!
//! This crate provides connectivity to Solana for DEX arbitrage and LP management.
//! It includes RPC clients, Jito bundle submission for MEV protection, wallet management,
//! and transaction building utilities.
//!
//! # Main Types
//!
//! - [`SolanaClient`]: RPC client for Solana mainnet/devnet
//! - [`JitoClient`]: Jito block engine client for MEV-protected bundle submission
//! - [`Wallet`]: Keypair management and signing
//! - [`TransactionBuilder`]: Construct and sign Solana transactions
//! - [`TokenHelper`]: SPL token utilities (mint info, associated token accounts)
//!
//! # Example
//!
//! ```rust,ignore
//! use flowpilot_solana::{SolanaClient, Wallet, JitoClient};
//!
//! let wallet = Wallet::load_from_file(&keypair_path)?;
//! let client = SolanaClient::new(&rpc_url)?;
//! let jito = JitoClient::new(&block_engine_url);
//! ```

/// Solana RPC client for mainnet and devnet.
pub mod client;
/// Jito block engine client for MEV-protected bundles.
pub mod jito;
/// SPL token utilities (mint info, ATAs).
pub mod token;
/// Transaction building, signing, and submission.
pub mod tx;
/// Keypair loading and wallet management.
pub mod wallet;

/// Common swap types shared by alpha and edge strategies.
pub mod swap;

pub use client::{SignatureStatusInfo, SolanaClient, TOKEN_2022_PROGRAM_ID};
pub use jito::{BundleStatusInfo, JitoClient};
pub use token::TokenHelper;
pub use tx::TransactionBuilder;
pub use wallet::Wallet;

/// USDC mint address on Solana mainnet.
pub const USDC_MINT: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

/// Wrapped SOL mint address.
pub const WSOL_MINT: &str = "So11111111111111111111111111111111111111112";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_public_types_exported() {
        // Verify that all public types are accessible
        let _ = std::any::type_name::<SolanaClient>();
        let _ = std::any::type_name::<JitoClient>();
        let _ = std::any::type_name::<TokenHelper>();
        let _ = std::any::type_name::<TransactionBuilder>();
        let _ = std::any::type_name::<Wallet>();
    }

    #[test]
    fn test_module_reexports() {
        // Verify module paths work
        assert!(std::any::type_name::<client::SolanaClient>().contains("SolanaClient"));
        assert!(std::any::type_name::<jito::JitoClient>().contains("JitoClient"));
        assert!(std::any::type_name::<token::TokenHelper>().contains("TokenHelper"));
        assert!(std::any::type_name::<tx::TransactionBuilder>().contains("TransactionBuilder"));
        assert!(std::any::type_name::<wallet::Wallet>().contains("Wallet"));
    }
}
