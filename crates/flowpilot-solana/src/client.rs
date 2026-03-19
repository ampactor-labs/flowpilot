use flowpilot_core::FlowpilotError;
use rust_decimal::Decimal;
use solana_client::rpc_client::RpcClient;
use solana_client::rpc_config::CommitmentConfig;
use solana_client::rpc_request::TokenAccountsFilter;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::Signature;
use solana_sdk::transaction::Transaction;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, error, info, warn};

use flowpilot_core::config::SolanaConfig;

const MAX_RETRIES: u32 = 3;
const BASE_DELAY_MS: u64 = 500;

/// Token2022 program ID — used by pump.fun `create_v2` tokens.
pub const TOKEN_2022_PROGRAM_ID: Pubkey =
    solana_sdk::pubkey!("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");

/// On-chain transaction status information.
#[derive(Debug, Clone)]
pub struct SignatureStatusInfo {
    /// Confirmation level: "processed", "confirmed", or "finalized".
    pub confirmation_status: Option<String>,
    /// Transaction error, if the transaction failed on-chain.
    pub err: Option<serde_json::Value>,
}

/// Wrapper around Solana RPC client with retry and backoff.
pub struct SolanaClient {
    rpc: Arc<RpcClient>,
    commitment: CommitmentConfig,
}

impl SolanaClient {
    /// Create a new Solana client from config.
    pub fn new(config: &SolanaConfig) -> Result<Self, FlowpilotError> {
        let commitment = CommitmentConfig::from_str(&config.commitment)
            .map_err(|e| FlowpilotError::SolanaRpc(format!("invalid commitment level: {e}")))?;

        let rpc = RpcClient::new_with_commitment(config.rpc_url.clone(), commitment);

        info!(rpc_url = %config.rpc_url, commitment = %config.commitment, "solana client initialized");

        Ok(Self {
            rpc: Arc::new(rpc),
            commitment,
        })
    }

    /// Get SOL balance for an account in lamports.
    pub async fn balance(&self, pubkey: &Pubkey) -> Result<u64, FlowpilotError> {
        let rpc = self.rpc.clone();
        let pk = *pubkey;
        retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                tokio::task::spawn_blocking(move || rpc.get_balance(&pk))
                    .await
                    .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                    .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))
            }
        })
        .await
    }

    /// Get SOL balance as a Decimal (in SOL, not lamports).
    pub async fn balance_sol(&self, pubkey: &Pubkey) -> Result<Decimal, FlowpilotError> {
        let lamports = self.balance(pubkey).await?;
        Ok(Decimal::from(lamports) / Decimal::from(1_000_000_000u64))
    }

    /// Get SPL token balance for a specific mint (returns raw token units).
    ///
    /// Tries the standard SPL Token ATA first. If the account is not found,
    /// retries with the Token2022 ATA (used by pump.fun `create_v2` tokens).
    pub async fn token_balance(
        &self,
        owner: &Pubkey,
        mint: &Pubkey,
    ) -> Result<u64, FlowpilotError> {
        let standard_ata = spl_associated_token_account::get_associated_token_address(owner, mint);

        let token2022_ata =
            spl_associated_token_account::get_associated_token_address_with_program_id(
                owner,
                mint,
                &TOKEN_2022_PROGRAM_ID,
            );

        let rpc = self.rpc.clone();

        // Try standard ATA first, fall back to Token2022 ATA.
        let result: Result<u64, FlowpilotError> = retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                let balance = tokio::task::spawn_blocking(move || {
                    rpc.get_token_account_balance(&standard_ata)
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;

                balance
                    .amount
                    .parse::<u64>()
                    .map_err(|e| FlowpilotError::SolanaRpc(format!("invalid balance: {e}")))
            }
        })
        .await;

        match result {
            Ok(bal) => Ok(bal),
            Err(ref e) if e.to_string().contains("could not find account") => {
                debug!(
                    mint = %mint,
                    "standard ATA not found, trying Token2022 ATA"
                );
                let rpc = self.rpc.clone();
                retry_rpc(|| {
                    let rpc = rpc.clone();
                    async move {
                        let balance = tokio::task::spawn_blocking(move || {
                            rpc.get_token_account_balance(&token2022_ata)
                        })
                        .await
                        .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                        .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;

                        balance
                            .amount
                            .parse::<u64>()
                            .map_err(|e| FlowpilotError::SolanaRpc(format!("invalid balance: {e}")))
                    }
                })
                .await
            }
            Err(e) => Err(e),
        }
    }

    /// Get all SPL token accounts for a wallet.
    ///
    /// Queries both the standard SPL Token program and Token2022 program
    /// to capture all token accounts including pump.fun `create_v2` tokens.
    pub async fn token_accounts(
        &self,
        owner: &Pubkey,
    ) -> Result<Vec<(Pubkey, u64)>, FlowpilotError> {
        let rpc = self.rpc.clone();
        let owner = *owner;
        let token_program_id = spl_token::id();

        let mut result = retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                let accounts = tokio::task::spawn_blocking(move || {
                    rpc.get_token_accounts_by_owner(
                        &owner,
                        TokenAccountsFilter::ProgramId(token_program_id),
                    )
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;

                parse_token_accounts(accounts)
            }
        })
        .await?;

        // Also query Token2022 accounts.
        let rpc = self.rpc.clone();
        let token2022_result: Result<Vec<(Pubkey, u64)>, FlowpilotError> = retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                let accounts = tokio::task::spawn_blocking(move || {
                    rpc.get_token_accounts_by_owner(
                        &owner,
                        TokenAccountsFilter::ProgramId(TOKEN_2022_PROGRAM_ID),
                    )
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;

                parse_token_accounts(accounts)
            }
        })
        .await;

        match token2022_result {
            Ok(t22_accounts) => {
                if !t22_accounts.is_empty() {
                    debug!(count = t22_accounts.len(), "found Token2022 accounts");
                }
                result.extend(t22_accounts);
            }
            Err(e) => {
                warn!(error = %e, "failed to query Token2022 accounts, continuing with standard only");
            }
        }

        Ok(result)
    }

    /// Send a signed transaction.
    ///
    /// Retries on transient RPC errors using the same signed transaction. If the
    /// blockhash may have expired, use [`send_transaction_signed`] instead so
    /// each retry obtains a fresh blockhash and re-signs.
    pub async fn send_transaction(
        &self,
        transaction: &Transaction,
    ) -> Result<Signature, FlowpilotError> {
        let rpc = self.rpc.clone();
        let tx = transaction.clone();

        retry_rpc(|| {
            let rpc = rpc.clone();
            let tx = tx.clone();
            async move {
                let sig =
                    tokio::task::spawn_blocking(move || rpc.send_and_confirm_transaction(&tx))
                        .await
                        .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                        .map_err(|e| FlowpilotError::TransactionFailed(e.to_string()))?;

                info!(signature = %sig, "transaction confirmed");
                Ok(sig)
            }
        })
        .await
    }

    /// Send a transaction, fetching a fresh blockhash and re-signing on every retry.
    ///
    /// Use this when the transaction may live across slot boundaries and the
    /// original blockhash could expire before a retry. Each attempt fetches a
    /// new blockhash, re-signs the transaction with `keypair`, then submits.
    ///
    /// # Parameters
    /// - `transaction`: A signed or unsigned transaction whose message is used as
    ///   the template. The message's instructions and fee-payer are preserved; only
    ///   the blockhash and signature change on each retry.
    /// - `keypair`: The signer used to re-sign on every attempt.
    pub async fn send_transaction_signed(
        &self,
        transaction: &Transaction,
        keypair: &solana_sdk::signer::keypair::Keypair,
    ) -> Result<Signature, FlowpilotError> {
        let rpc = self.rpc.clone();
        // Clone the message so we can re-sign without the original borrow.
        let message = transaction.message.clone();
        // Arc-wrap the 64-byte keypair representation so the closure is Clone.
        // to_bytes() returns [secret_key (32) || public_key (32)].
        let keypair_bytes: std::sync::Arc<[u8; 64]> = std::sync::Arc::new(keypair.to_bytes());

        retry_rpc(|| {
            let rpc = rpc.clone();
            let message = message.clone();
            let keypair_bytes = keypair_bytes.clone();
            async move {
                // Fetch a fresh blockhash for this attempt.
                let blockhash = tokio::task::spawn_blocking({
                    let rpc = rpc.clone();
                    move || {
                        rpc.get_latest_blockhash()
                            .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))
                    }
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))??;

                // Re-sign with the fresh blockhash.
                // Keypair::try_from(&[u8]) accepts the 64-byte [secret || public] layout.
                let mut tx = Transaction::new_unsigned(message.clone());
                let keypair =
                    solana_sdk::signer::keypair::Keypair::try_from(keypair_bytes.as_ref() as &[u8])
                        .map_err(|e| {
                            FlowpilotError::SolanaRpc(format!("keypair reconstruction failed: {e}"))
                        })?;
                tx.sign(&[&keypair], blockhash);

                let sig =
                    tokio::task::spawn_blocking(move || rpc.send_and_confirm_transaction(&tx))
                        .await
                        .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                        .map_err(|e| FlowpilotError::TransactionFailed(e.to_string()))?;

                info!(signature = %sig, "transaction confirmed (fresh blockhash)");
                Ok(sig)
            }
        })
        .await
    }

    /// Confirm a transaction by signature.
    pub async fn confirm_transaction(&self, signature: &Signature) -> Result<bool, FlowpilotError> {
        let rpc = self.rpc.clone();
        let sig = *signature;
        let commitment = self.commitment;

        retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    rpc.confirm_transaction_with_commitment(&sig, commitment)
                        .map(|response| response.value)
                        .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
            }
        })
        .await
    }

    /// Get latest blockhash for transaction building.
    pub async fn latest_blockhash(&self) -> Result<solana_sdk::hash::Hash, FlowpilotError> {
        let rpc = self.rpc.clone();
        retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    rpc.get_latest_blockhash()
                        .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
            }
        })
        .await
    }

    /// Get an account's data bytes.
    pub async fn account_data(&self, pubkey: &Pubkey) -> Result<Vec<u8>, FlowpilotError> {
        let rpc = self.rpc.clone();
        let pk = *pubkey;
        retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                let account = tokio::task::spawn_blocking(move || rpc.get_account(&pk))
                    .await
                    .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                    .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;
                Ok(account.data)
            }
        })
        .await
    }

    /// Check the on-chain status of a transaction by signature.
    ///
    /// Returns `None` if the signature is not found. Returns `Some(info)` with
    /// confirmation status and any transaction error.
    /// Passes `searchTransactionHistory: true` to search beyond recent slots.
    pub async fn get_signature_status(
        &self,
        signature: &str,
    ) -> Result<Option<SignatureStatusInfo>, FlowpilotError> {
        let rpc = self.rpc.clone();
        let sig = Signature::from_str(signature)
            .map_err(|e| FlowpilotError::SolanaRpc(format!("invalid signature: {e}")))?;

        retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                let statuses = tokio::task::spawn_blocking(move || {
                    rpc.get_signature_statuses_with_history(&[sig])
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;

                let status = statuses.value.into_iter().next().flatten();

                Ok(status.map(|s| SignatureStatusInfo {
                    confirmation_status: s
                        .confirmation_status
                        .map(|c| format!("{c:?}").to_lowercase()),
                    err: s
                        .err
                        .map(|e| serde_json::to_value(e.to_string()).unwrap_or_default()),
                }))
            }
        })
        .await
    }

    /// Get reference to the inner RPC client.
    pub fn rpc(&self) -> &RpcClient {
        &self.rpc
    }

    /// Get a cloneable Arc to the inner RPC client.
    /// Useful for spawning blocking tasks.
    pub fn rpc_arc(&self) -> Arc<RpcClient> {
        self.rpc.clone()
    }

    /// Close empty SPL token accounts to recover rent SOL.
    ///
    /// Queries both the standard SPL Token program and Token2022 program for
    /// token accounts, filters to those with 0 balance (excluding the USDC ATA
    /// to avoid recreation costs), then builds and sends close-account
    /// transactions in batches. Returns the number of accounts closed and
    /// estimated SOL recovered (at ~0.00203928 SOL rent per ATA).
    ///
    /// Each close instruction is tiny, so we batch up to 20 per transaction to
    /// minimize RPC calls.
    pub async fn close_empty_token_accounts(
        &self,
        owner: &Pubkey,
        keypair: &solana_sdk::signer::keypair::Keypair,
        usdc_mint: &Pubkey,
    ) -> Result<(u32, f64), FlowpilotError> {
        use solana_sdk::message::Message;

        // 1. Fetch all token accounts with mint + balance + owning program
        let mut all_accounts: Vec<(Pubkey, Pubkey, u64, Pubkey)> = Vec::new();

        // Query standard SPL Token accounts
        let rpc = self.rpc.clone();
        let owner_pk = *owner;
        let token_program_id = spl_token::id();
        let standard_accounts = retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                let accounts = tokio::task::spawn_blocking(move || {
                    rpc.get_token_accounts_by_owner(
                        &owner_pk,
                        TokenAccountsFilter::ProgramId(token_program_id),
                    )
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;

                parse_token_accounts_with_mint(accounts)
            }
        })
        .await?;
        all_accounts.extend(
            standard_accounts
                .into_iter()
                .map(|(ata, mint, amount)| (ata, mint, amount, spl_token::id())),
        );

        // Query Token2022 accounts
        let rpc = self.rpc.clone();
        let t22_result: Result<Vec<(Pubkey, Pubkey, u64)>, FlowpilotError> = retry_rpc(|| {
            let rpc = rpc.clone();
            async move {
                let accounts = tokio::task::spawn_blocking(move || {
                    rpc.get_token_accounts_by_owner(
                        &owner_pk,
                        TokenAccountsFilter::ProgramId(TOKEN_2022_PROGRAM_ID),
                    )
                })
                .await
                .map_err(|e| FlowpilotError::SolanaRpc(format!("task join error: {e}")))?
                .map_err(|e| FlowpilotError::SolanaRpc(e.to_string()))?;

                parse_token_accounts_with_mint(accounts)
            }
        })
        .await;

        match t22_result {
            Ok(t22_accounts) => {
                all_accounts.extend(
                    t22_accounts
                        .into_iter()
                        .map(|(ata, mint, amount)| (ata, mint, amount, TOKEN_2022_PROGRAM_ID)),
                );
            }
            Err(e) => {
                warn!(error = %e, "failed to query Token2022 accounts for close, continuing");
            }
        }

        // 2. Filter to empty, non-USDC accounts (keep program ID for close instruction)
        let closeable: Vec<(Pubkey, Pubkey)> = all_accounts
            .into_iter()
            .filter(|(_, mint, amount, _)| *amount == 0 && mint != usdc_mint)
            .map(|(ata_pubkey, _, _, program_id)| (ata_pubkey, program_id))
            .collect();

        if closeable.is_empty() {
            return Ok((0, 0.0));
        }

        info!(
            count = closeable.len(),
            "found empty token accounts to close for rent recovery"
        );

        // 3. Build close instructions in batches of 20
        const BATCH_SIZE: usize = 20;
        let mut total_closed: u32 = 0;
        // ATA rent is ~0.00203928 SOL (2_039_280 lamports)
        const RENT_PER_ATA: f64 = 0.00203928;

        for batch in closeable.chunks(BATCH_SIZE) {
            let mut instructions = Vec::with_capacity(batch.len());
            for (ata, program_id) in batch {
                let ix = build_close_account_instruction(program_id, ata, owner, owner);
                instructions.push(ix);
            }

            let blockhash = self.latest_blockhash().await?;
            let message = Message::new(&instructions, Some(owner));
            let mut tx = Transaction::new_unsigned(message);
            tx.sign(&[keypair], blockhash);

            match self.send_transaction(&tx).await {
                Ok(sig) => {
                    let batch_count = batch.len() as u32;
                    total_closed += batch_count;
                    info!(
                        signature = %sig,
                        closed = batch_count,
                        "closed empty token accounts"
                    );
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        batch_size = batch.len(),
                        "failed to close empty token accounts batch, continuing"
                    );
                }
            }
        }

        let sol_recovered = total_closed as f64 * RENT_PER_ATA;
        Ok((total_closed, sol_recovered))
    }
}

/// Parse token accounts from RPC response into (pubkey, amount) pairs.
fn parse_token_accounts(
    accounts: Vec<solana_client::rpc_response::RpcKeyedAccount>,
) -> Result<Vec<(Pubkey, u64)>, FlowpilotError> {
    let mut result = Vec::new();
    for keyed_account in accounts {
        let pubkey = Pubkey::from_str(&keyed_account.pubkey)
            .map_err(|e| FlowpilotError::SolanaRpc(format!("invalid pubkey: {e}")))?;
        let account: solana_sdk::account::Account = keyed_account
            .account
            .decode()
            .ok_or_else(|| FlowpilotError::SolanaRpc("failed to decode account".into()))?;
        let data = account.data;
        if data.len() >= 72 {
            let amount = u64::from_le_bytes(
                data[64..72]
                    .try_into()
                    .map_err(|_| FlowpilotError::SolanaRpc("invalid token data".into()))?,
            );
            result.push((pubkey, amount));
        }
    }
    Ok(result)
}

/// Parse token accounts from RPC response into (ata_pubkey, mint, amount) tuples.
/// Extracts the mint from the first 32 bytes of account data.
fn parse_token_accounts_with_mint(
    accounts: Vec<solana_client::rpc_response::RpcKeyedAccount>,
) -> Result<Vec<(Pubkey, Pubkey, u64)>, FlowpilotError> {
    let mut result = Vec::new();
    for keyed_account in accounts {
        let ata_pubkey = Pubkey::from_str(&keyed_account.pubkey)
            .map_err(|e| FlowpilotError::SolanaRpc(format!("invalid pubkey: {e}")))?;
        let account: solana_sdk::account::Account = keyed_account
            .account
            .decode()
            .ok_or_else(|| FlowpilotError::SolanaRpc("failed to decode account".into()))?;
        let data = account.data;
        if data.len() >= 72 {
            let mint = Pubkey::try_from(&data[0..32])
                .map_err(|_| FlowpilotError::SolanaRpc("invalid mint in token data".into()))?;
            let amount = u64::from_le_bytes(
                data[64..72]
                    .try_into()
                    .map_err(|_| FlowpilotError::SolanaRpc("invalid token data".into()))?,
            );
            result.push((ata_pubkey, mint, amount));
        }
    }
    Ok(result)
}

/// Build a close-account instruction for any token program (SPL Token or Token2022).
///
/// The CloseAccount instruction layout is identical for both programs:
/// single byte `0x09` (CloseAccount discriminator). Only the `program_id` differs.
fn build_close_account_instruction(
    token_program_id: &Pubkey,
    account: &Pubkey,
    destination: &Pubkey,
    authority: &Pubkey,
) -> solana_sdk::instruction::Instruction {
    use solana_sdk::instruction::{AccountMeta, Instruction};

    Instruction {
        program_id: *token_program_id,
        accounts: vec![
            AccountMeta::new(*account, false),
            AccountMeta::new(*destination, false),
            AccountMeta::new_readonly(*authority, true),
        ],
        data: vec![9], // CloseAccount instruction discriminator
    }
}

/// Retry an async RPC call with exponential backoff.
async fn retry_rpc<F, Fut, T>(mut f: F) -> Result<T, FlowpilotError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, FlowpilotError>>,
{
    let mut attempt = 0;
    loop {
        match f().await {
            Ok(val) => return Ok(val),
            Err(e) => {
                attempt += 1;
                if attempt >= MAX_RETRIES {
                    error!(attempts = attempt, error = %e, "rpc call failed after max retries");
                    return Err(e);
                }
                let delay = BASE_DELAY_MS * 2u64.pow(attempt - 1);
                warn!(attempt, delay_ms = delay, error = %e, "rpc call failed, retrying");
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retry_config() {
        assert_eq!(MAX_RETRIES, 3);
        assert_eq!(BASE_DELAY_MS, 500);
    }

    #[test]
    fn test_exponential_backoff_delays() {
        assert_eq!(BASE_DELAY_MS * 2u64.pow(0), 500);
        assert_eq!(BASE_DELAY_MS * 2u64.pow(1), 1000);
        assert_eq!(BASE_DELAY_MS * 2u64.pow(2), 2000);
    }

    #[tokio::test]
    async fn test_retry_rpc_succeeds_first_try() {
        let result = retry_rpc(|| async { Ok::<_, FlowpilotError>(42) }).await;
        assert_eq!(result.unwrap(), 42);
    }

    #[tokio::test]
    async fn test_retry_rpc_fails_all_attempts() {
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter_clone = counter.clone();
        let result: Result<(), FlowpilotError> = retry_rpc(|| {
            let counter = counter_clone.clone();
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(FlowpilotError::SolanaRpc("test error".into()))
            }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(
            counter.load(std::sync::atomic::Ordering::SeqCst),
            MAX_RETRIES
        );
    }

    #[tokio::test]
    async fn test_retry_rpc_succeeds_on_second_try() {
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter_clone = counter.clone();
        let result = retry_rpc(|| {
            let counter = counter_clone.clone();
            async move {
                let attempt = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if attempt == 0 {
                    Err(FlowpilotError::SolanaRpc("transient error".into()))
                } else {
                    Ok(42)
                }
            }
        })
        .await;
        assert_eq!(result.unwrap(), 42);
        assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_retry_rpc_succeeds_on_last_try() {
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter_clone = counter.clone();
        let result = retry_rpc(|| {
            let counter = counter_clone.clone();
            async move {
                let attempt = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if attempt < MAX_RETRIES - 1 {
                    Err(FlowpilotError::SolanaRpc("transient error".into()))
                } else {
                    Ok("success")
                }
            }
        })
        .await;
        assert_eq!(result.unwrap(), "success");
        assert_eq!(
            counter.load(std::sync::atomic::Ordering::SeqCst),
            MAX_RETRIES
        );
    }

    #[test]
    fn test_balance_conversion_to_sol() {
        // Test that lamport to SOL conversion math is correct
        let lamports: u64 = 1_500_000_000; // 1.5 SOL
        let sol = Decimal::from(lamports) / Decimal::from(1_000_000_000u64);
        assert_eq!(sol, Decimal::new(15, 1)); // 1.5
    }

    #[test]
    fn test_balance_conversion_small_amounts() {
        // Test small lamport amounts
        let lamports: u64 = 1; // 1 lamport = 0.000000001 SOL
        let sol = Decimal::from(lamports) / Decimal::from(1_000_000_000u64);
        assert!(sol > Decimal::ZERO);
        assert!(sol < Decimal::new(1, 8)); // Less than 0.00000001
    }

    #[test]
    fn test_balance_conversion_max_lamports() {
        // Test max supply (~500M SOL = 500 * 10^9 * 10^9 lamports)
        let lamports: u64 = 500_000_000_000_000_000;
        let sol = Decimal::from(lamports) / Decimal::from(1_000_000_000u64);
        assert_eq!(sol, Decimal::from(500_000_000));
    }

    #[test]
    fn test_signature_status_info_confirmed() {
        let info = SignatureStatusInfo {
            confirmation_status: Some("confirmed".to_string()),
            err: None,
        };
        assert_eq!(info.confirmation_status.as_deref(), Some("confirmed"));
        assert!(info.err.is_none());
    }

    #[test]
    fn test_signature_status_info_with_error() {
        let info = SignatureStatusInfo {
            confirmation_status: Some("finalized".to_string()),
            err: Some(serde_json::json!({"InstructionError": [0, "InsufficientFunds"]})),
        };
        assert!(info.err.is_some());
        let err = info.err.unwrap();
        assert!(err["InstructionError"].is_array());
    }

    #[test]
    fn test_signature_status_info_none_status() {
        let info = SignatureStatusInfo {
            confirmation_status: None,
            err: None,
        };
        assert!(info.confirmation_status.is_none());
    }

    /// Verify that the keypair round-trip used by `send_transaction_signed` is
    /// lossless: `to_bytes()` followed by `TryFrom<&[u8]>` must recover the
    /// same public key.
    #[test]
    fn test_keypair_roundtrip_for_resign() {
        use solana_sdk::signer::{Signer, keypair::Keypair};
        let keypair = Keypair::new();
        let bytes: [u8; 64] = keypair.to_bytes();
        let recovered = Keypair::try_from(&bytes[..]).expect("round-trip should succeed");
        assert_eq!(keypair.pubkey(), recovered.pubkey());
    }
}
