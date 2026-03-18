use flowpilot_core::FlowpilotError;
use solana_sdk::{
    pubkey::Pubkey,
    signer::{Signer, keypair::Keypair},
};
use spl_associated_token_account::{
    get_associated_token_address, get_associated_token_address_with_program_id,
};
use std::path::Path;
use tracing::info;

/// Solana wallet backed by a keypair loaded from a JSON file.
pub struct Wallet {
    keypair: Keypair,
}

impl Wallet {
    /// Load a wallet from a Solana keypair JSON file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, FlowpilotError> {
        let path = path.as_ref();
        let keypair = solana_sdk::signer::keypair::read_keypair_file(path).map_err(|e| {
            FlowpilotError::Config(format!(
                "failed to read keypair from {}: {}",
                path.display(),
                e
            ))
        })?;

        info!(pubkey = %keypair.pubkey(), "wallet loaded");

        Ok(Self { keypair })
    }

    /// Get the wallet's public key.
    pub fn pubkey(&self) -> Pubkey {
        self.keypair.pubkey()
    }

    /// Get a reference to the keypair for signing.
    pub fn keypair(&self) -> &Keypair {
        &self.keypair
    }

    /// Derive the associated token account (ATA) address for a given mint (standard SPL).
    pub fn ata(&self, mint: &Pubkey) -> Pubkey {
        get_associated_token_address(&self.pubkey(), mint)
    }

    /// Derive the ATA for a given mint with an explicit token program ID.
    /// Use this for Token2022 mints (e.g., pump.fun tokens).
    pub fn ata_with_program(&self, mint: &Pubkey, token_program_id: &Pubkey) -> Pubkey {
        get_associated_token_address_with_program_id(&self.pubkey(), mint, token_program_id)
    }

    /// Derive the ATA for an arbitrary owner and mint (standard SPL).
    pub fn ata_for(owner: &Pubkey, mint: &Pubkey) -> Pubkey {
        get_associated_token_address(owner, mint)
    }

    /// Derive the ATA for an arbitrary owner and mint with explicit token program.
    pub fn ata_for_with_program(
        owner: &Pubkey,
        mint: &Pubkey,
        token_program_id: &Pubkey,
    ) -> Pubkey {
        get_associated_token_address_with_program_id(owner, mint, token_program_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_file_missing() {
        let result = Wallet::from_file("/nonexistent/keypair.json");
        assert!(result.is_err());
    }

    #[test]
    fn test_ata_for_deterministic() {
        // ATA derivation should be deterministic for same inputs
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ata1 = Wallet::ata_for(&owner, &mint);
        let ata2 = Wallet::ata_for(&owner, &mint);
        assert_eq!(ata1, ata2);
    }

    #[test]
    fn test_ata_for_different_mints() {
        let owner = Pubkey::new_unique();
        let mint_a = Pubkey::new_unique();
        let mint_b = Pubkey::new_unique();
        let ata_a = Wallet::ata_for(&owner, &mint_a);
        let ata_b = Wallet::ata_for(&owner, &mint_b);
        assert_ne!(ata_a, ata_b);
    }

    #[test]
    fn test_ata_for_different_owners() {
        let owner_a = Pubkey::new_unique();
        let owner_b = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ata_a = Wallet::ata_for(&owner_a, &mint);
        let ata_b = Wallet::ata_for(&owner_b, &mint);
        assert_ne!(ata_a, ata_b);
    }

    #[test]
    fn test_from_file_invalid_json() {
        use std::io::Write;
        let dir = std::env::temp_dir();
        let path = dir.join("invalid_keypair.json");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"not valid json").unwrap();

        let result = Wallet::from_file(&path);
        assert!(result.is_err());

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn test_from_file_wrong_format() {
        use std::io::Write;
        let dir = std::env::temp_dir();
        let path = dir.join("wrong_format_keypair.json");
        let mut file = std::fs::File::create(&path).unwrap();
        // Valid JSON but not a keypair
        file.write_all(b"[1, 2, 3]").unwrap();

        let result = Wallet::from_file(&path);
        assert!(result.is_err());

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn test_ata_consistent_with_static() {
        // Known addresses should produce consistent ATAs
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();

        // Call multiple times to ensure consistency
        let ata1 = Wallet::ata_for(&owner, &mint);
        let ata2 = Wallet::ata_for(&owner, &mint);
        let ata3 = Wallet::ata_for(&owner, &mint);

        assert_eq!(ata1, ata2);
        assert_eq!(ata2, ata3);
    }

    #[test]
    fn test_ata_is_valid_pubkey() {
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ata = Wallet::ata_for(&owner, &mint);

        // ATA should be a valid pubkey (32 bytes)
        assert_eq!(ata.to_bytes().len(), 32);

        // ATA should not be the same as owner or mint
        assert_ne!(ata, owner);
        assert_ne!(ata, mint);
    }
}
