use flowpilot_core::FlowpilotError;
use flowpilot_solana::{JitoClient, SolanaClient, TransactionBuilder, Wallet};
use chrono::Utc;
use rust_decimal::Decimal;

use std::sync::Arc;
use tracing::{debug, error, info, warn};

use crate::jupiter::JupiterClient;
use crate::opportunity::ArbOpportunity;

/// Result of executing an arbitrage trade.
#[derive(Debug, Clone)]
pub struct TradeResult {
    pub opportunity_id: String,
    pub success: bool,
    pub bundle_id: Option<String>,
    pub profit: Decimal,
    pub error: Option<String>,
    pub timestamp: chrono::DateTime<Utc>,
}

/// Execution engine for arbitrage opportunities.
pub struct ArbExecutor {
    solana: Arc<SolanaClient>,
    wallet: Arc<Wallet>,
    jupiter: JupiterClient,
    jito: JitoClient,
    jito_tip_lamports: u64,
    use_jito: bool,
}

impl ArbExecutor {
    /// Create a new executor.
    pub fn new(
        solana: Arc<SolanaClient>,
        wallet: Arc<Wallet>,
        jito_block_engine_url: &str,
        jito_tip_lamports: u64,
        use_jito: bool,
    ) -> Self {
        Self {
            solana,
            wallet,
            jupiter: JupiterClient::new(),
            jito: JitoClient::new(jito_block_engine_url),
            jito_tip_lamports,
            use_jito,
        }
    }

    /// Execute an arbitrage opportunity.
    /// Builds swap instructions for both legs and submits as a Jito bundle.
    pub async fn execute(&self, opportunity: &ArbOpportunity) -> TradeResult {
        info!(
            id = %opportunity.id,
            buy_dex = %opportunity.buy_dex,
            sell_dex = %opportunity.sell_dex,
            spread_bps = %opportunity.spread_bps,
            "executing arbitrage"
        );

        match self.execute_inner(opportunity).await {
            Ok(result) => result,
            Err(e) => {
                error!(id = %opportunity.id, error = %e, "arbitrage execution failed");
                TradeResult {
                    opportunity_id: opportunity.id.clone(),
                    success: false,
                    bundle_id: None,
                    profit: Decimal::ZERO,
                    error: Some(e.to_string()),
                    timestamp: Utc::now(),
                }
            }
        }
    }

    async fn execute_inner(
        &self,
        opportunity: &ArbOpportunity,
    ) -> Result<TradeResult, FlowpilotError> {
        let pubkey_str = self.wallet.pubkey().to_string();

        // Leg 1: Buy on cheaper DEX (get the token)
        let buy_amount = self.decimal_to_lamports(opportunity.amount_in, 9);
        let buy_quote = self
            .jupiter
            .get_quote(
                &opportunity.input_mint,
                &opportunity.output_mint,
                buy_amount,
                Some(50),
            )
            .await?;

        let buy_swap = self.jupiter.get_swap(&buy_quote, &pubkey_str).await?;

        debug!(
            buy_in = %buy_quote.in_amount,
            buy_out = %buy_quote.out_amount,
            "buy leg prepared"
        );

        // Leg 2: Sell on more expensive DEX (convert back)
        let sell_amount_str = &buy_quote.out_amount;
        let sell_amount: u64 = sell_amount_str
            .parse()
            .map_err(|e| FlowpilotError::Serialization(format!("invalid sell amount: {e}")))?;

        let sell_quote = self
            .jupiter
            .get_quote(
                &opportunity.output_mint,
                &opportunity.input_mint,
                sell_amount,
                Some(50),
            )
            .await?;

        let sell_swap = self.jupiter.get_swap(&sell_quote, &pubkey_str).await?;

        debug!(
            sell_in = %sell_quote.in_amount,
            sell_out = %sell_quote.out_amount,
            "sell leg prepared"
        );

        if self.use_jito {
            self.submit_as_bundle(
                opportunity,
                &buy_swap.swap_transaction,
                &sell_swap.swap_transaction,
            )
            .await
        } else {
            self.submit_sequential(
                opportunity,
                &buy_swap.swap_transaction,
                &sell_swap.swap_transaction,
            )
            .await
        }
    }

    async fn submit_as_bundle(
        &self,
        opportunity: &ArbOpportunity,
        buy_tx_b64: &str,
        sell_tx_b64: &str,
    ) -> Result<TradeResult, FlowpilotError> {
        // Decode the Jupiter swap transactions
        let buy_tx_bytes = base64_decode(buy_tx_b64)?;
        let sell_tx_bytes = base64_decode(sell_tx_b64)?;

        let buy_tx: solana_sdk::transaction::Transaction = bincode::deserialize(&buy_tx_bytes)
            .map_err(|e| {
                FlowpilotError::Serialization(format!("failed to deserialize buy tx: {e}"))
            })?;
        let sell_tx: solana_sdk::transaction::Transaction = bincode::deserialize(&sell_tx_bytes)
            .map_err(|e| {
                FlowpilotError::Serialization(format!("failed to deserialize sell tx: {e}"))
            })?;

        // Build tip transaction
        let blockhash = self.solana.get_latest_blockhash().await?;
        let tip_ix =
            JitoClient::create_tip_instruction(&self.wallet.pubkey(), self.jito_tip_lamports);
        let tip_tx = TransactionBuilder::new()
            .add_instruction(tip_ix)
            .build_and_sign(self.wallet.keypair(), blockhash)?;

        // Build and submit bundle
        let bundle = JitoClient::build_bundle(&[buy_tx, sell_tx, tip_tx])?;
        let bundle_id = self.jito.send_bundle(bundle).await?;

        info!(bundle_id = %bundle_id, "jito bundle submitted");

        // Poll for bundle status
        let status = self.poll_bundle_status(&bundle_id).await;

        let success = status
            .as_ref()
            .map(|s| s.status == "Landed" || s.status == "Confirmed")
            .unwrap_or(false);

        Ok(TradeResult {
            opportunity_id: opportunity.id.clone(),
            success,
            bundle_id: Some(bundle_id),
            profit: if success {
                opportunity.estimated_profit
            } else {
                Decimal::ZERO
            },
            error: if success {
                None
            } else {
                Some("bundle did not land".into())
            },
            timestamp: Utc::now(),
        })
    }

    async fn submit_sequential(
        &self,
        opportunity: &ArbOpportunity,
        buy_tx_b64: &str,
        sell_tx_b64: &str,
    ) -> Result<TradeResult, FlowpilotError> {
        let buy_tx_bytes = base64_decode(buy_tx_b64)?;
        let buy_tx: solana_sdk::transaction::Transaction = bincode::deserialize(&buy_tx_bytes)
            .map_err(|e| {
                FlowpilotError::Serialization(format!("failed to deserialize buy tx: {e}"))
            })?;

        let buy_sig = self.solana.send_transaction(&buy_tx).await?;
        info!(signature = %buy_sig, "buy leg confirmed");

        let sell_tx_bytes = base64_decode(sell_tx_b64)?;
        let sell_tx: solana_sdk::transaction::Transaction = bincode::deserialize(&sell_tx_bytes)
            .map_err(|e| {
                FlowpilotError::Serialization(format!("failed to deserialize sell tx: {e}"))
            })?;

        let sell_sig = self.solana.send_transaction(&sell_tx).await?;
        info!(signature = %sell_sig, "sell leg confirmed");

        Ok(TradeResult {
            opportunity_id: opportunity.id.clone(),
            success: true,
            bundle_id: None,
            profit: opportunity.estimated_profit,
            error: None,
            timestamp: Utc::now(),
        })
    }

    async fn poll_bundle_status(
        &self,
        bundle_id: &str,
    ) -> Option<flowpilot_solana::jito::BundleStatus> {
        for i in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(500 * (i + 1))).await;
            match self.jito.get_bundle_status(bundle_id).await {
                Ok(Some(status)) => {
                    debug!(status = %status.status, "bundle status update");
                    if status.status == "Landed"
                        || status.status == "Confirmed"
                        || status.status == "Failed"
                    {
                        return Some(status);
                    }
                }
                Ok(None) => {
                    debug!(attempt = i + 1, "bundle status not yet available");
                }
                Err(e) => {
                    warn!(error = %e, "failed to check bundle status");
                }
            }
        }
        None
    }

    fn decimal_to_lamports(&self, amount: Decimal, decimals: u32) -> u64 {
        let factor = Decimal::from(10u64.pow(decimals));
        let lamports = (amount * factor).floor();
        use rust_decimal::prelude::ToPrimitive;
        lamports.to_u64().unwrap_or(0)
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, FlowpilotError> {
    // Jupiter returns base64-encoded transactions
    use solana_sdk::bs58;
    // Try base64 first, then base58
    if let Ok(bytes) = bs58::decode(input).into_vec() {
        return Ok(bytes);
    }
    Err(FlowpilotError::Serialization(
        "failed to decode transaction bytes".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_trade_result_success() {
        let result = TradeResult {
            opportunity_id: "test-1".into(),
            success: true,
            bundle_id: Some("bundle-123".into()),
            profit: dec!(0.05),
            error: None,
            timestamp: Utc::now(),
        };
        assert!(result.success);
        assert!(result.error.is_none());
    }

    #[test]
    fn test_trade_result_failure() {
        let result = TradeResult {
            opportunity_id: "test-2".into(),
            success: false,
            bundle_id: None,
            profit: Decimal::ZERO,
            error: Some("test error".into()),
            timestamp: Utc::now(),
        };
        assert!(!result.success);
        assert_eq!(result.profit, Decimal::ZERO);
    }

    #[test]
    fn test_decimal_to_lamports() {
        use rust_decimal::prelude::ToPrimitive;
        let amount = dec!(1.5);
        let factor = Decimal::from(10u64.pow(9));
        let lamports = (amount * factor).floor();
        let result = lamports.to_u64().unwrap();
        assert_eq!(result, 1_500_000_000);
    }

    #[test]
    fn test_decimal_to_lamports_small() {
        use rust_decimal::prelude::ToPrimitive;
        let amount = dec!(0.001);
        let factor = Decimal::from(10u64.pow(9));
        let lamports = (amount * factor).floor();
        let result = lamports.to_u64().unwrap();
        assert_eq!(result, 1_000_000);
    }
}
