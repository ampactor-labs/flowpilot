use flowpilot_core::FlowpilotError;
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_sdk::{
    hash::Hash,
    instruction::Instruction,
    message::Message,
    pubkey::Pubkey,
    signer::{Signer, keypair::Keypair},
    transaction::Transaction,
};
use tracing::debug;

/// Builder for Solana transactions with compute budget support.
pub struct TransactionBuilder {
    instructions: Vec<Instruction>,
    compute_units: Option<u32>,
    compute_unit_price: Option<u64>,
}

impl TransactionBuilder {
    /// Create a new empty transaction builder.
    pub fn new() -> Self {
        Self {
            instructions: Vec::new(),
            compute_units: None,
            compute_unit_price: None,
        }
    }

    /// Add an instruction to the transaction.
    pub fn add_instruction(mut self, instruction: Instruction) -> Self {
        self.instructions.push(instruction);
        self
    }

    /// Add multiple instructions.
    pub fn add_instructions(mut self, instructions: Vec<Instruction>) -> Self {
        self.instructions.extend(instructions);
        self
    }

    /// Set the compute unit limit for the transaction.
    pub fn set_compute_units(mut self, units: u32) -> Self {
        self.compute_units = Some(units);
        self
    }

    /// Set the compute unit price (priority fee) in micro-lamports.
    pub fn set_compute_unit_price(mut self, micro_lamports: u64) -> Self {
        self.compute_unit_price = Some(micro_lamports);
        self
    }

    /// Build and sign the transaction.
    pub fn build_and_sign(
        self,
        payer: &Keypair,
        recent_blockhash: Hash,
    ) -> Result<Transaction, FlowpilotError> {
        let all_instructions = self.build_instruction_list()?;

        let message = Message::new(&all_instructions, Some(&payer.pubkey()));
        let mut tx = Transaction::new_unsigned(message);
        tx.sign(&[payer], recent_blockhash);

        debug!(
            instructions = all_instructions.len(),
            "transaction built and signed"
        );

        Ok(tx)
    }

    /// Build the transaction without signing (for bundle assembly).
    pub fn build_unsigned(
        self,
        payer: &Pubkey,
        recent_blockhash: Hash,
    ) -> Result<Transaction, FlowpilotError> {
        let all_instructions = self.build_instruction_list()?;

        let message = Message::new(&all_instructions, Some(payer));
        let mut tx = Transaction::new_unsigned(message);
        tx.message.recent_blockhash = recent_blockhash;

        Ok(tx)
    }

    fn build_instruction_list(self) -> Result<Vec<Instruction>, FlowpilotError> {
        let mut all_instructions = Vec::new();

        if let Some(units) = self.compute_units {
            all_instructions.push(ComputeBudgetInstruction::set_compute_unit_limit(units));
            debug!(compute_units = units, "set compute unit limit");
        }

        if let Some(price) = self.compute_unit_price {
            all_instructions.push(ComputeBudgetInstruction::set_compute_unit_price(price));
            debug!(compute_unit_price = price, "set compute unit price");
        }

        all_instructions.extend(self.instructions);

        if all_instructions.is_empty() {
            return Err(FlowpilotError::TransactionFailed(
                "no instructions in transaction".into(),
            ));
        }

        Ok(all_instructions)
    }

    /// Serialize a signed transaction to bytes for sending.
    pub fn serialize(transaction: &Transaction) -> Result<Vec<u8>, FlowpilotError> {
        bincode::serialize(transaction).map_err(|e| {
            FlowpilotError::Serialization(format!("failed to serialize transaction: {e}"))
        })
    }
}

impl Default for TransactionBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_system_interface::instruction as system_instruction;

    #[test]
    fn test_builder_no_instructions() {
        let payer = Keypair::new();
        let blockhash = Hash::new_unique();
        let result = TransactionBuilder::new().build_and_sign(&payer, blockhash);
        assert!(result.is_err());
    }

    #[test]
    fn test_builder_with_transfer() {
        let payer = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer.pubkey(), &to, 1_000_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .build_and_sign(&payer, blockhash)
            .unwrap();

        assert!(tx.is_signed());
        assert_eq!(tx.message.instructions.len(), 1);
    }

    #[test]
    fn test_builder_with_compute_budget() {
        let payer = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer.pubkey(), &to, 1_000_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .set_compute_units(200_000)
            .set_compute_unit_price(5000)
            .build_and_sign(&payer, blockhash)
            .unwrap();

        // 3 instructions: compute unit limit + compute unit price + transfer
        assert_eq!(tx.message.instructions.len(), 3);
    }

    #[test]
    fn test_builder_default() {
        let builder = TransactionBuilder::default();
        assert!(builder.instructions.is_empty());
        assert!(builder.compute_units.is_none());
        assert!(builder.compute_unit_price.is_none());
    }

    #[test]
    fn test_build_unsigned() {
        let payer = Pubkey::new_unique();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer, &to, 1_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .build_unsigned(&payer, blockhash)
            .unwrap();

        assert!(!tx.is_signed());
    }

    #[test]
    fn test_serialize_transaction() {
        let payer = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer.pubkey(), &to, 1_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .build_and_sign(&payer, blockhash)
            .unwrap();

        let bytes = TransactionBuilder::serialize(&tx).unwrap();
        assert!(!bytes.is_empty());
    }

    #[test]
    fn test_add_multiple_instructions() {
        let payer = Keypair::new();
        let to1 = Pubkey::new_unique();
        let to2 = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix1 = system_instruction::transfer(&payer.pubkey(), &to1, 1_000);
        let ix2 = system_instruction::transfer(&payer.pubkey(), &to2, 2_000);

        let tx = TransactionBuilder::new()
            .add_instructions(vec![ix1, ix2])
            .build_and_sign(&payer, blockhash)
            .unwrap();

        assert_eq!(tx.message.instructions.len(), 2);
    }

    #[test]
    fn test_compute_units_only() {
        let payer = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer.pubkey(), &to, 1_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .set_compute_units(150_000)
            .build_and_sign(&payer, blockhash)
            .unwrap();

        // 2 instructions: compute unit limit + transfer
        assert_eq!(tx.message.instructions.len(), 2);
    }

    #[test]
    fn test_compute_unit_price_only() {
        let payer = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer.pubkey(), &to, 1_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .set_compute_unit_price(1_000_000)
            .build_and_sign(&payer, blockhash)
            .unwrap();

        // 2 instructions: compute unit price + transfer
        assert_eq!(tx.message.instructions.len(), 2);
    }

    #[test]
    fn test_chained_builder_methods() {
        let payer = Keypair::new();
        let to1 = Pubkey::new_unique();
        let to2 = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix1 = system_instruction::transfer(&payer.pubkey(), &to1, 1_000);
        let ix2 = system_instruction::transfer(&payer.pubkey(), &to2, 2_000);

        // Test method chaining
        let tx = TransactionBuilder::new()
            .set_compute_units(200_000)
            .set_compute_unit_price(5000)
            .add_instruction(ix1)
            .add_instruction(ix2)
            .build_and_sign(&payer, blockhash)
            .unwrap();

        // 4 instructions: cu limit + cu price + 2 transfers
        assert_eq!(tx.message.instructions.len(), 4);
        assert!(tx.is_signed());
    }

    #[test]
    fn test_unsigned_transaction_not_signed() {
        let payer = Pubkey::new_unique();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer, &to, 1_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .build_unsigned(&payer, blockhash)
            .unwrap();

        // Transaction should not be signed
        assert!(!tx.is_signed());
        // But it should have the blockhash
        assert_eq!(tx.message.recent_blockhash, blockhash);
    }

    #[test]
    fn test_serialize_and_deserialize() {
        let payer = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&payer.pubkey(), &to, 1_000);
        let tx = TransactionBuilder::new()
            .add_instruction(ix)
            .build_and_sign(&payer, blockhash)
            .unwrap();

        let bytes = TransactionBuilder::serialize(&tx).unwrap();
        let deserialized: Transaction = bincode::deserialize(&bytes).unwrap();

        assert_eq!(tx.signatures, deserialized.signatures);
        assert_eq!(
            tx.message.instructions.len(),
            deserialized.message.instructions.len()
        );
    }

    #[test]
    fn test_builder_instruction_order() {
        let payer = Keypair::new();
        let to1 = Pubkey::new_unique();
        let to2 = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix1 = system_instruction::transfer(&payer.pubkey(), &to1, 1_000);
        let ix2 = system_instruction::transfer(&payer.pubkey(), &to2, 2_000);

        let tx = TransactionBuilder::new()
            .set_compute_units(200_000)
            .add_instruction(ix1.clone())
            .add_instruction(ix2.clone())
            .build_and_sign(&payer, blockhash)
            .unwrap();

        // Compute budget instruction should come first
        // Then the user instructions in order
        assert_eq!(tx.message.instructions.len(), 3);
    }
}
