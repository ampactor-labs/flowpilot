//! Bonding curve trading via PumpPortal Local Trading API.
//!
//! Executes buy/sell on pump.fun bonding curves before graduation.
//! Returns serialized transactions that we sign and submit via RPC.
//!
//! ## PumpPortal Trade-Local API
//!
//! `POST https://pumpportal.fun/api/trade-local`
//!
//! Request body (JSON):
//! ```json
//! {
//!   "publicKey": "<wallet_pubkey>",
//!   "action": "buy" | "sell",
//!   "mint": "<token_mint>",
//!   "amount": 0.01,
//!   "denominatedInSol": "true" | "false",
//!   "slippage": 10,
//!   "priorityFee": 0.00005,
//!   "pool": "pump"
//! }
//! ```
//!
//! Response: raw bytes of a serialized `VersionedTransaction`.
//! We deserialize, sign, and submit via Solana RPC.

use std::sync::Arc;

use base64::Engine;
use serde::Serialize;
use solana_sdk::signer::Signer;
use solana_sdk::signer::keypair::Keypair;
use tracing::info;

use crate::types::BondingCurveSwapResult;

const PUMPPORTAL_API_URL: &str = "https://pumpportal.fun/api/trade-local";
const DEFAULT_PRIORITY_FEE: f64 = 0.00005;

/// Trait for bonding curve trading (real and paper implementations).
#[async_trait::async_trait]
pub trait BondingCurveTrader: Send + Sync {
    /// Buy tokens on the bonding curve.
    async fn buy_on_curve(
        &self,
        mint: &str,
        amount_sol: f64,
        slippage: u16,
    ) -> anyhow::Result<BondingCurveSwapResult>;

    /// Sell tokens on the bonding curve.
    async fn sell_on_curve(
        &self,
        mint: &str,
        token_amount: u64,
        slippage: u16,
    ) -> anyhow::Result<BondingCurveSwapResult>;
}

/// Request body for PumpPortal trade-local API.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TradeLocalRequest {
    public_key: String,
    action: String,
    mint: String,
    amount: f64,
    denominated_in_sol: String,
    slippage: u16,
    priority_fee: f64,
    pool: String,
}

/// Real PumpPortal bonding curve trader.
///
/// Sends trade requests to the PumpPortal local trading API, which returns
/// unsigned serialized transactions. We sign and submit via Solana RPC.
pub struct PumpfunTrader {
    http: reqwest::Client,
    keypair: Arc<Keypair>,
    wallet_pubkey: String,
    rpc_url: String,
}

impl PumpfunTrader {
    /// Create a new PumpPortal trader.
    ///
    /// `rpc_url` is the Solana RPC endpoint used to submit signed transactions.
    pub fn new(keypair: Arc<Keypair>, rpc_url: String) -> Self {
        let wallet_pubkey = keypair.pubkey().to_string();
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("failed to build reqwest client"),
            keypair,
            wallet_pubkey,
            rpc_url,
        }
    }

    /// Execute a trade via PumpPortal: request unsigned tx, sign, submit.
    async fn execute_trade(
        &self,
        mint: &str,
        action: &str,
        amount: f64,
        denominated_in_sol: bool,
        slippage: u16,
    ) -> anyhow::Result<String> {
        let body = TradeLocalRequest {
            public_key: self.wallet_pubkey.clone(),
            action: action.to_string(),
            mint: mint.to_string(),
            amount,
            denominated_in_sol: denominated_in_sol.to_string(),
            slippage,
            priority_fee: DEFAULT_PRIORITY_FEE,
            pool: "auto".to_string(),
        };

        // Step 1: Get unsigned transaction bytes from PumpPortal.
        let resp = self
            .http
            .post(PUMPPORTAL_API_URL)
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "pumpportal trade-local returned {status}: {text}"
            ));
        }

        let tx_bytes = resp.bytes().await?;
        if tx_bytes.is_empty() {
            return Err(anyhow::anyhow!("pumpportal returned empty transaction"));
        }

        // Step 2: Deserialize and sign the transaction.
        let mut tx: solana_sdk::transaction::VersionedTransaction = bincode::deserialize(&tx_bytes)
            .map_err(|e| anyhow::anyhow!("deserialize pumpportal tx: {e}"))?;

        let message_bytes = tx.message.serialize();
        let signature = self.keypair.sign_message(&message_bytes);
        tx.signatures[0] = signature;

        // Step 3: Submit via Solana RPC sendTransaction.
        let signed_bytes =
            bincode::serialize(&tx).map_err(|e| anyhow::anyhow!("serialize signed tx: {e}"))?;
        let signed_base64 = base64::engine::general_purpose::STANDARD.encode(&signed_bytes);

        let rpc_body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "sendTransaction",
            "params": [
                signed_base64,
                {
                    "encoding": "base64",
                    "skipPreflight": true,
                    "maxRetries": 3
                }
            ]
        });

        let rpc_resp = self.http.post(&self.rpc_url).json(&rpc_body).send().await?;

        if !rpc_resp.status().is_success() {
            let status = rpc_resp.status();
            let text = rpc_resp.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "rpc sendTransaction returned {status}: {text}"
            ));
        }

        #[derive(serde::Deserialize)]
        struct RpcResponse {
            result: Option<String>,
            error: Option<serde_json::Value>,
        }

        let rpc_result: RpcResponse = rpc_resp.json().await?;
        if let Some(err) = rpc_result.error {
            return Err(anyhow::anyhow!("rpc sendTransaction error: {err}"));
        }

        rpc_result
            .result
            .ok_or_else(|| anyhow::anyhow!("rpc sendTransaction returned no signature"))
    }
}

#[async_trait::async_trait]
impl BondingCurveTrader for PumpfunTrader {
    async fn buy_on_curve(
        &self,
        mint: &str,
        amount_sol: f64,
        slippage: u16,
    ) -> anyhow::Result<BondingCurveSwapResult> {
        info!(
            mint,
            amount_sol, slippage, "buying on bonding curve via PumpPortal"
        );

        let signature = self
            .execute_trade(mint, "buy", amount_sol, true, slippage)
            .await?;

        info!(mint, signature = %signature, "bonding curve buy submitted");

        Ok(BondingCurveSwapResult {
            signature,
            mint: mint.to_string(),
            action: "buy".to_string(),
            sol_amount: amount_sol,
            token_amount: 0, // Actual amount determined on-chain
            is_paper: false,
        })
    }

    async fn sell_on_curve(
        &self,
        mint: &str,
        token_amount: u64,
        slippage: u16,
    ) -> anyhow::Result<BondingCurveSwapResult> {
        info!(
            mint,
            token_amount, slippage, "selling on bonding curve via PumpPortal"
        );

        let signature = self
            .execute_trade(mint, "sell", token_amount as f64, false, slippage)
            .await?;

        info!(mint, signature = %signature, "bonding curve sell submitted");

        Ok(BondingCurveSwapResult {
            signature,
            mint: mint.to_string(),
            action: "sell".to_string(),
            sol_amount: 0.0, // Actual SOL received determined on-chain
            token_amount,
            is_paper: false,
        })
    }
}

/// Paper mode bonding curve trader for testing without real transactions.
#[derive(Default)]
pub struct PaperPumpfunTrader;

impl PaperPumpfunTrader {
    /// Create a new paper bonding curve trader.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl BondingCurveTrader for PaperPumpfunTrader {
    async fn buy_on_curve(
        &self,
        mint: &str,
        amount_sol: f64,
        slippage: u16,
    ) -> anyhow::Result<BondingCurveSwapResult> {
        info!(
            mint,
            amount_sol, slippage, "[PAPER] simulated bonding curve buy"
        );

        Ok(BondingCurveSwapResult {
            signature: format!("PAPER-CURVE-BUY-{}", &mint[..8.min(mint.len())]),
            mint: mint.to_string(),
            action: "buy".to_string(),
            sol_amount: amount_sol,
            token_amount: (amount_sol * 1_000_000.0) as u64, // Simulated token amount
            is_paper: true,
        })
    }

    async fn sell_on_curve(
        &self,
        mint: &str,
        token_amount: u64,
        slippage: u16,
    ) -> anyhow::Result<BondingCurveSwapResult> {
        info!(
            mint,
            token_amount, slippage, "[PAPER] simulated bonding curve sell"
        );

        Ok(BondingCurveSwapResult {
            signature: format!("PAPER-CURVE-SELL-{}", &mint[..8.min(mint.len())]),
            mint: mint.to_string(),
            action: "sell".to_string(),
            sol_amount: token_amount as f64 / 1_000_000.0, // Simulated SOL received
            token_amount,
            is_paper: true,
        })
    }
}
