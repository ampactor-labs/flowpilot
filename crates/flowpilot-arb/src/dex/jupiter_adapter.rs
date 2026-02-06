//! Jupiter DEX adapter implementation.
//!
//! Wraps the Jupiter Quote API v6 to implement the [`DexAdapter`] trait.
//! Jupiter is an aggregator that routes across multiple DEXs for best execution.

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use solana_sdk::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;
use std::str::FromStr;
use tracing::debug;

use flowpilot_core::FlowpilotError;

use super::{DexAdapter, DexProtocol, DexQuote, PoolInfo, PoolState};
use crate::jupiter::{JupiterClient, QuoteResponse};

/// Jupiter aggregator adapter.
///
/// Uses the Jupiter Quote API to find the best route across multiple DEXs.
/// Note that Jupiter is an aggregator, not a direct liquidity source.
pub struct JupiterAdapter {
    client: JupiterClient,
}

impl JupiterAdapter {
    /// Create a new Jupiter adapter with default settings.
    pub fn new() -> Self {
        Self {
            client: JupiterClient::new(),
        }
    }

    /// Create a new Jupiter adapter with a custom base URL.
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            client: JupiterClient::with_base_url(base_url),
        }
    }

    /// Convert a QuoteResponse to a DexQuote.
    fn to_dex_quote(
        &self,
        quote: &QuoteResponse,
        input_mint: &Pubkey,
        output_mint: &Pubkey,
    ) -> Result<DexQuote, FlowpilotError> {
        let in_amount = u64::from_str(&quote.in_amount)
            .map_err(|e| FlowpilotError::Serialization(format!("invalid in_amount: {e}")))?;
        let out_amount = u64::from_str(&quote.out_amount)
            .map_err(|e| FlowpilotError::Serialization(format!("invalid out_amount: {e}")))?;
        let price_impact_pct = Decimal::from_str(&quote.price_impact_pct)
            .map_err(|e| FlowpilotError::Serialization(format!("invalid price_impact_pct: {e}")))?;

        // Convert price impact from percentage to basis points
        let price_impact_bps = price_impact_pct * Decimal::from(100);

        // Calculate total fees from route plan
        let total_fee: u64 = quote
            .route_plan
            .iter()
            .filter_map(|step| u64::from_str(&step.swap_info.fee_amount).ok())
            .sum();

        // Calculate effective price
        let price = if in_amount == 0 {
            Decimal::ZERO
        } else {
            Decimal::from(out_amount) / Decimal::from(in_amount)
        };

        // Estimate fee rate (rough approximation)
        let fee_bps = if in_amount > 0 {
            Decimal::from(total_fee) / Decimal::from(in_amount) * Decimal::from(10000)
        } else {
            Decimal::ZERO
        };

        // Serialize quote for later use in swap
        let quote_data = serde_json::to_vec(quote).map_err(|e| {
            FlowpilotError::Serialization(format!("failed to serialize quote: {e}"))
        })?;

        Ok(DexQuote {
            protocol: DexProtocol::Jupiter,
            input_mint: *input_mint,
            output_mint: *output_mint,
            in_amount,
            out_amount,
            price,
            price_impact_bps,
            fee_amount: total_fee,
            fee_bps,
            slippage_bps: quote.slippage_bps,
            timestamp: Utc::now(),
            pool_address: None, // Jupiter routes across multiple pools
            quote_data,
        })
    }
}

impl Default for JupiterAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DexAdapter for JupiterAdapter {
    fn protocol(&self) -> DexProtocol {
        DexProtocol::Jupiter
    }

    async fn get_quote(
        &self,
        input_mint: &Pubkey,
        output_mint: &Pubkey,
        amount: u64,
        slippage_bps: Option<u32>,
    ) -> Result<DexQuote, FlowpilotError> {
        debug!(
            input = %input_mint,
            output = %output_mint,
            amount,
            "getting jupiter quote"
        );

        let quote = self
            .client
            .get_quote(
                &input_mint.to_string(),
                &output_mint.to_string(),
                amount,
                slippage_bps,
            )
            .await?;

        self.to_dex_quote(&quote, input_mint, output_mint)
    }

    async fn build_swap_ix(
        &self,
        quote: &DexQuote,
        user_pubkey: &Pubkey,
    ) -> Result<Vec<Instruction>, FlowpilotError> {
        // Deserialize the stored quote
        let jupiter_quote: QuoteResponse = serde_json::from_slice(&quote.quote_data)
            .map_err(|e| FlowpilotError::Serialization(format!("invalid quote_data: {e}")))?;

        // Get swap transaction from Jupiter
        let swap_response = self
            .client
            .get_swap(&jupiter_quote, &user_pubkey.to_string())
            .await?;

        // Decode the base64 transaction
        let tx_bytes = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &swap_response.swap_transaction,
        )
        .map_err(|e| FlowpilotError::Serialization(format!("failed to decode transaction: {e}")))?;

        // Parse versioned transaction to extract instructions
        let tx: solana_sdk::transaction::VersionedTransaction = bincode::deserialize(&tx_bytes)
            .map_err(|e| {
                FlowpilotError::Serialization(format!("failed to deserialize transaction: {e}"))
            })?;

        // Extract instructions from the transaction message
        let instructions = match tx.message {
            solana_sdk::message::VersionedMessage::Legacy(msg) => {
                let num_required_signatures = msg.header.num_required_signatures as usize;
                let num_readonly_signed = msg.header.num_readonly_signed_accounts as usize;
                let num_readonly_unsigned = msg.header.num_readonly_unsigned_accounts as usize;
                let num_accounts = msg.account_keys.len();

                msg.instructions
                    .iter()
                    .map(|ix| {
                        let program_id = msg.account_keys[ix.program_id_index as usize];
                        let accounts: Vec<_> = ix
                            .accounts
                            .iter()
                            .map(|&idx| {
                                let idx = idx as usize;
                                let is_signer = idx < num_required_signatures;
                                let is_writable = if idx < num_required_signatures {
                                    idx < num_required_signatures - num_readonly_signed
                                } else {
                                    idx < num_accounts - num_readonly_unsigned
                                };
                                solana_sdk::instruction::AccountMeta {
                                    pubkey: msg.account_keys[idx],
                                    is_signer,
                                    is_writable,
                                }
                            })
                            .collect();
                        Instruction {
                            program_id,
                            accounts,
                            data: ix.data.clone(),
                        }
                    })
                    .collect()
            }
            solana_sdk::message::VersionedMessage::V0(msg) => {
                let num_required_signatures = msg.header.num_required_signatures as usize;
                let num_readonly_signed = msg.header.num_readonly_signed_accounts as usize;
                let num_readonly_unsigned = msg.header.num_readonly_unsigned_accounts as usize;
                let num_accounts = msg.account_keys.len();

                msg.instructions
                    .iter()
                    .map(|ix| {
                        let program_id = msg.account_keys[ix.program_id_index as usize];
                        let accounts: Vec<_> = ix
                            .accounts
                            .iter()
                            .map(|&idx| {
                                let idx = idx as usize;
                                let is_signer = idx < num_required_signatures;
                                let is_writable = if idx < num_required_signatures {
                                    idx < num_required_signatures - num_readonly_signed
                                } else {
                                    idx < num_accounts - num_readonly_unsigned
                                };
                                solana_sdk::instruction::AccountMeta {
                                    pubkey: msg.account_keys[idx],
                                    is_signer,
                                    is_writable,
                                }
                            })
                            .collect();
                        Instruction {
                            program_id,
                            accounts,
                            data: ix.data.clone(),
                        }
                    })
                    .collect()
            }
        };

        Ok(instructions)
    }

    async fn get_pool_state(&self, _pool_address: &Pubkey) -> Result<PoolState, FlowpilotError> {
        // Jupiter is an aggregator, not a direct pool
        Err(FlowpilotError::NoOpportunity)
    }

    async fn find_pools(
        &self,
        _token_a: &Pubkey,
        _token_b: &Pubkey,
    ) -> Result<Vec<PoolInfo>, FlowpilotError> {
        // Jupiter routes across multiple pools but doesn't expose pool discovery
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jupiter_adapter_default() {
        let adapter = JupiterAdapter::default();
        assert_eq!(adapter.protocol(), DexProtocol::Jupiter);
    }

    #[test]
    fn test_to_dex_quote() {
        use crate::jupiter::{QuoteResponse, RoutePlanStep, SwapInfo};

        let adapter = JupiterAdapter::new();
        let input = Pubkey::new_unique();
        let output = Pubkey::new_unique();

        let quote_response = QuoteResponse {
            input_mint: input.to_string(),
            in_amount: "1000000000".into(),
            output_mint: output.to_string(),
            out_amount: "100000000".into(),
            other_amount_threshold: "99000000".into(),
            swap_mode: "ExactIn".into(),
            slippage_bps: 50,
            price_impact_pct: "0.05".into(),
            route_plan: vec![RoutePlanStep {
                swap_info: SwapInfo {
                    amm_key: Pubkey::new_unique().to_string(),
                    label: Some("Orca".into()),
                    input_mint: input.to_string(),
                    output_mint: output.to_string(),
                    in_amount: "1000000000".into(),
                    out_amount: "100000000".into(),
                    fee_amount: "250000".into(),
                    fee_mint: input.to_string(),
                },
                percent: 100,
            }],
        };

        let dex_quote = adapter
            .to_dex_quote(&quote_response, &input, &output)
            .unwrap();

        assert_eq!(dex_quote.protocol, DexProtocol::Jupiter);
        assert_eq!(dex_quote.in_amount, 1_000_000_000);
        assert_eq!(dex_quote.out_amount, 100_000_000);
        assert_eq!(dex_quote.fee_amount, 250_000);
        assert_eq!(dex_quote.slippage_bps, 50);
    }
}
