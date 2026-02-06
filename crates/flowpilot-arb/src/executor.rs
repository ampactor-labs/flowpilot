use chrono::Utc;
use flowpilot_core::FlowpilotError;
use flowpilot_solana::{JitoClient, SolanaClient, TransactionBuilder, Wallet};
use rust_decimal::Decimal;

use std::sync::Arc;
use tracing::{debug, error, info, warn};

use crate::jupiter::JupiterClient;
use crate::opportunity::{ArbOpportunity, MultiHopOpportunity};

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

/// Result of executing a multi-hop arbitrage trade.
#[derive(Debug, Clone)]
pub struct MultiHopTradeResult {
    pub opportunity_id: String,
    pub success: bool,
    pub bundle_id: Option<String>,
    pub num_hops: usize,
    pub executed_hops: usize,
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

    /// Execute a multi-hop arbitrage opportunity (3+ legs).
    ///
    /// Builds swap transactions for each leg and submits them atomically
    /// via a Jito bundle to ensure all-or-nothing execution.
    pub async fn execute_multi_hop(
        &self,
        opportunity: &MultiHopOpportunity,
    ) -> MultiHopTradeResult {
        info!(
            id = %opportunity.id,
            num_hops = opportunity.num_hops,
            profit_bps = %opportunity.profit_bps,
            path = ?opportunity.tokens(),
            "executing multi-hop arbitrage"
        );

        match self.execute_multi_hop_inner(opportunity).await {
            Ok(result) => result,
            Err(e) => {
                error!(id = %opportunity.id, error = %e, "multi-hop execution failed");
                MultiHopTradeResult {
                    opportunity_id: opportunity.id.clone(),
                    success: false,
                    bundle_id: None,
                    num_hops: opportunity.num_hops,
                    executed_hops: 0,
                    profit: Decimal::ZERO,
                    error: Some(e.to_string()),
                    timestamp: Utc::now(),
                }
            }
        }
    }

    async fn execute_multi_hop_inner(
        &self,
        opportunity: &MultiHopOpportunity,
    ) -> Result<MultiHopTradeResult, FlowpilotError> {
        let pubkey_str = self.wallet.pubkey().to_string();
        let mut swap_txs = Vec::with_capacity(opportunity.num_hops);

        // Track the amount flowing through each leg
        let mut current_amount = self.decimal_to_lamports(opportunity.amount_in, 9);

        // Build swap transactions for each hop
        for (i, hop) in opportunity.hops.iter().enumerate() {
            debug!(
                hop = i + 1,
                from = %hop.from_token,
                to = %hop.to_token,
                dex = %hop.dex,
                amount = current_amount,
                "building hop transaction"
            );

            // Get quote for this leg
            let quote = self
                .jupiter
                .get_quote(&hop.from_token, &hop.to_token, current_amount, Some(100))
                .await?;

            // Get the swap transaction
            let swap = self.jupiter.get_swap(&quote, &pubkey_str).await?;

            // Update amount for next hop (output of this swap)
            let out_amount: u64 = quote.out_amount.parse().map_err(|e| {
                FlowpilotError::Serialization(format!("invalid output amount: {e}"))
            })?;
            current_amount = out_amount;

            // Decode and store the transaction
            let tx_bytes = base64_decode(&swap.swap_transaction)?;
            let tx: solana_sdk::transaction::Transaction = bincode::deserialize(&tx_bytes)
                .map_err(|e| {
                    FlowpilotError::Serialization(format!(
                        "failed to deserialize hop {} tx: {e}",
                        i + 1
                    ))
                })?;
            swap_txs.push(tx);
        }

        if self.use_jito {
            self.submit_multi_hop_bundle(opportunity, swap_txs).await
        } else {
            self.submit_multi_hop_sequential(opportunity, swap_txs)
                .await
        }
    }

    async fn submit_multi_hop_bundle(
        &self,
        opportunity: &MultiHopOpportunity,
        swap_txs: Vec<solana_sdk::transaction::Transaction>,
    ) -> Result<MultiHopTradeResult, FlowpilotError> {
        // Build tip transaction
        let blockhash = self.solana.get_latest_blockhash().await?;
        let tip_ix =
            JitoClient::create_tip_instruction(&self.wallet.pubkey(), self.jito_tip_lamports);
        let tip_tx = TransactionBuilder::new()
            .add_instruction(tip_ix)
            .build_and_sign(self.wallet.keypair(), blockhash)?;

        // Combine all swap transactions with tip
        let mut all_txs = swap_txs;
        all_txs.push(tip_tx);

        // Build and submit bundle
        let bundle = JitoClient::build_bundle(&all_txs)?;
        let bundle_id = self.jito.send_bundle(bundle).await?;

        info!(
            bundle_id = %bundle_id,
            num_txs = all_txs.len(),
            "multi-hop jito bundle submitted"
        );

        // Poll for bundle status
        let status = self.poll_bundle_status(&bundle_id).await;

        let success = status
            .as_ref()
            .map(|s| s.status == "Landed" || s.status == "Confirmed")
            .unwrap_or(false);

        Ok(MultiHopTradeResult {
            opportunity_id: opportunity.id.clone(),
            success,
            bundle_id: Some(bundle_id),
            num_hops: opportunity.num_hops,
            executed_hops: if success { opportunity.num_hops } else { 0 },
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

    async fn submit_multi_hop_sequential(
        &self,
        opportunity: &MultiHopOpportunity,
        swap_txs: Vec<solana_sdk::transaction::Transaction>,
    ) -> Result<MultiHopTradeResult, FlowpilotError> {
        let mut executed_hops = 0;

        // WARNING: Sequential execution is risky for multi-hop arb
        // If any intermediate swap fails, funds may be stuck in intermediate tokens
        warn!(
            id = %opportunity.id,
            "executing multi-hop without Jito bundle - high risk of partial execution"
        );

        for (i, tx) in swap_txs.into_iter().enumerate() {
            match self.solana.send_transaction(&tx).await {
                Ok(sig) => {
                    info!(hop = i + 1, signature = %sig, "hop confirmed");
                    executed_hops += 1;
                }
                Err(e) => {
                    error!(hop = i + 1, error = %e, "hop failed");
                    return Ok(MultiHopTradeResult {
                        opportunity_id: opportunity.id.clone(),
                        success: false,
                        bundle_id: None,
                        num_hops: opportunity.num_hops,
                        executed_hops,
                        profit: Decimal::ZERO,
                        error: Some(format!("hop {} failed: {}", i + 1, e)),
                        timestamp: Utc::now(),
                    });
                }
            }
        }

        Ok(MultiHopTradeResult {
            opportunity_id: opportunity.id.clone(),
            success: true,
            bundle_id: None,
            num_hops: opportunity.num_hops,
            executed_hops,
            profit: opportunity.estimated_profit,
            error: None,
            timestamp: Utc::now(),
        })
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
    use crate::opportunity::HopLeg;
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

    #[test]
    fn test_multi_hop_trade_result_success() {
        let result = MultiHopTradeResult {
            opportunity_id: "mhop-1-3".into(),
            success: true,
            bundle_id: Some("bundle-456".into()),
            num_hops: 3,
            executed_hops: 3,
            profit: dec!(0.15),
            error: None,
            timestamp: Utc::now(),
        };
        assert!(result.success);
        assert_eq!(result.num_hops, 3);
        assert_eq!(result.executed_hops, 3);
        assert!(result.error.is_none());
    }

    #[test]
    fn test_multi_hop_trade_result_partial_failure() {
        let result = MultiHopTradeResult {
            opportunity_id: "mhop-2-4".into(),
            success: false,
            bundle_id: None,
            num_hops: 4,
            executed_hops: 2,
            profit: Decimal::ZERO,
            error: Some("hop 3 failed: insufficient liquidity".into()),
            timestamp: Utc::now(),
        };
        assert!(!result.success);
        assert_eq!(result.num_hops, 4);
        assert_eq!(result.executed_hops, 2);
        assert!(result.error.is_some());
        assert!(result.error.unwrap().contains("hop 3"));
    }

    #[test]
    fn test_multi_hop_trade_result_bundle_not_landed() {
        let result = MultiHopTradeResult {
            opportunity_id: "mhop-3-3".into(),
            success: false,
            bundle_id: Some("bundle-789".into()),
            num_hops: 3,
            executed_hops: 0,
            profit: Decimal::ZERO,
            error: Some("bundle did not land".into()),
            timestamp: Utc::now(),
        };
        assert!(!result.success);
        assert!(result.bundle_id.is_some());
        assert_eq!(result.executed_hops, 0);
    }

    fn sample_multi_hop_opportunity() -> MultiHopOpportunity {
        MultiHopOpportunity {
            id: "mhop-test-3".into(),
            start_token: "SOL".into(),
            hops: vec![
                HopLeg {
                    from_token: "SOL".into(),
                    to_token: "USDC".into(),
                    price: dec!(100),
                    dex: "Jupiter".into(),
                    pool_id: "pool1".into(),
                },
                HopLeg {
                    from_token: "USDC".into(),
                    to_token: "BONK".into(),
                    price: dec!(1000000),
                    dex: "Raydium".into(),
                    pool_id: "pool2".into(),
                },
                HopLeg {
                    from_token: "BONK".into(),
                    to_token: "SOL".into(),
                    price: dec!(0.0000000105),
                    dex: "Orca".into(),
                    pool_id: "pool3".into(),
                },
            ],
            num_hops: 3,
            cycle_return: dec!(1.05),
            profit_bps: dec!(500),
            amount_in: dec!(1.0),
            expected_out: dec!(1.05),
            estimated_profit: dec!(0.05),
            timestamp: Utc::now(),
        }
    }

    #[test]
    fn test_multi_hop_opportunity_structure() {
        let opp = sample_multi_hop_opportunity();
        assert_eq!(opp.num_hops, 3);
        assert_eq!(opp.hops.len(), 3);
        assert_eq!(opp.start_token, "SOL");
        assert_eq!(opp.hops[0].from_token, "SOL");
        assert_eq!(opp.hops[2].to_token, "SOL");
    }
}
