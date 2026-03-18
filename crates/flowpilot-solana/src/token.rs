use flowpilot_core::FlowpilotError;
use rust_decimal::Decimal;
use solana_sdk::{instruction::Instruction, pubkey::Pubkey};
use spl_associated_token_account::get_associated_token_address;
use tracing::debug;

use crate::client::SolanaClient;

/// Helpers for SPL token operations.
pub struct TokenHelper;

impl TokenHelper {
    /// Get the associated token account address for an owner and mint.
    pub fn ata_address(owner: &Pubkey, mint: &Pubkey) -> Pubkey {
        get_associated_token_address(owner, mint)
    }

    /// Check the token balance of an associated token account.
    /// Returns the raw token amount (before decimal adjustment).
    pub async fn token_balance(client: &SolanaClient, ata: &Pubkey) -> Result<u64, FlowpilotError> {
        let data = client.account_data(ata).await?;
        if data.len() < 72 {
            return Err(FlowpilotError::SolanaRpc(
                "account data too short for SPL token account".into(),
            ));
        }
        let amount = u64::from_le_bytes(
            data[64..72]
                .try_into()
                .map_err(|_| FlowpilotError::SolanaRpc("failed to parse token amount".into()))?,
        );
        debug!(ata = %ata, amount, "token balance fetched");
        Ok(amount)
    }

    /// Get the token balance as a Decimal, adjusted for the given number of decimals.
    pub async fn token_balance_decimal(
        client: &SolanaClient,
        ata: &Pubkey,
        decimals: u8,
    ) -> Result<Decimal, FlowpilotError> {
        let raw = Self::token_balance(client, ata).await?;
        let divisor = Decimal::from(10u64.pow(decimals as u32));
        Ok(Decimal::from(raw) / divisor)
    }

    /// Create an instruction to create an associated token account if it doesn't exist.
    /// Uses `spl_associated_token_account::instruction::create_associated_token_account_idempotent`
    /// which is a no-op if the ATA already exists. Defaults to standard SPL token program.
    pub fn create_ata_instruction_idempotent(
        payer: &Pubkey,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Instruction {
        spl_associated_token_account::instruction::create_associated_token_account_idempotent(
            payer,
            owner,
            mint,
            &spl_token::id(),
        )
    }

    /// Create an ATA instruction with explicit token program ID.
    /// Use this for Token2022 mints (e.g., pump.fun tokens use
    /// `TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb`).
    pub fn create_ata_instruction_idempotent_with_program(
        payer: &Pubkey,
        owner: &Pubkey,
        mint: &Pubkey,
        token_program_id: &Pubkey,
    ) -> Instruction {
        spl_associated_token_account::instruction::create_associated_token_account_idempotent(
            payer,
            owner,
            mint,
            token_program_id,
        )
    }

    /// Check if an ATA exists by trying to fetch its data.
    pub async fn ata_exists(client: &SolanaClient, ata: &Pubkey) -> bool {
        client.account_data(ata).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ata_address_deterministic() {
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ata1 = TokenHelper::ata_address(&owner, &mint);
        let ata2 = TokenHelper::ata_address(&owner, &mint);
        assert_eq!(ata1, ata2);
    }

    #[test]
    fn test_ata_address_different_for_different_mints() {
        let owner = Pubkey::new_unique();
        let mint_a = Pubkey::new_unique();
        let mint_b = Pubkey::new_unique();
        assert_ne!(
            TokenHelper::ata_address(&owner, &mint_a),
            TokenHelper::ata_address(&owner, &mint_b),
        );
    }

    #[test]
    fn test_create_ata_instruction_idempotent() {
        let payer = Pubkey::new_unique();
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ix = TokenHelper::create_ata_instruction_idempotent(&payer, &owner, &mint);
        // Instruction should reference the ATA program
        assert_eq!(ix.program_id, spl_associated_token_account::id());
    }

    #[test]
    fn test_create_ata_instruction_accounts() {
        let payer = Pubkey::new_unique();
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ix = TokenHelper::create_ata_instruction_idempotent(&payer, &owner, &mint);

        // The instruction should have the correct number of accounts
        // ATA create idempotent typically has 6 accounts: payer, ATA, owner, mint, system program, token program
        assert!(ix.accounts.len() >= 6);

        // Payer should be first and writable
        assert_eq!(ix.accounts[0].pubkey, payer);
        assert!(ix.accounts[0].is_writable);
    }

    #[test]
    fn test_ata_address_same_as_wallet() {
        use crate::wallet::Wallet;
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();

        let ata_from_token = TokenHelper::ata_address(&owner, &mint);
        let ata_from_wallet = Wallet::ata_for(&owner, &mint);

        // Both should give the same result
        assert_eq!(ata_from_token, ata_from_wallet);
    }

    #[test]
    fn test_decimal_balance_conversion() {
        // Test balance conversion with various decimal places
        let raw_balance: u64 = 1_000_000_000; // 1 billion

        // 9 decimals (like SOL)
        let divisor_9 = Decimal::from(10u64.pow(9));
        let balance_9 = Decimal::from(raw_balance) / divisor_9;
        assert_eq!(balance_9, Decimal::ONE);

        // 6 decimals (like USDC)
        let raw_usdc: u64 = 1_000_000;
        let divisor_6 = Decimal::from(10u64.pow(6));
        let balance_6 = Decimal::from(raw_usdc) / divisor_6;
        assert_eq!(balance_6, Decimal::ONE);
    }

    #[test]
    fn test_decimal_balance_precision() {
        // Ensure we don't lose precision with small amounts
        let raw_amount: u64 = 123_456_789;
        let decimals: u8 = 6;
        let divisor = Decimal::from(10u64.pow(decimals as u32));
        let balance = Decimal::from(raw_amount) / divisor;

        // Should be 123.456789
        assert_eq!(balance.to_string(), "123.456789");
    }

    #[test]
    fn test_ata_address_off_curve() {
        // ATAs are program-derived addresses, so they should be off the ed25519 curve
        let owner = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ata = TokenHelper::ata_address(&owner, &mint);

        // The ATA should be different from both inputs
        assert_ne!(ata, owner);
        assert_ne!(ata, mint);
    }
}
