use flowpilot_core::FlowpilotError;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use solana_sdk::{pubkey::Pubkey, transaction::Transaction};
use solana_system_interface::instruction as system_instruction;
use tracing::{debug, error, info, warn};

/// Client for Jito block engine bundle submission.
pub struct JitoClient {
    http: Client,
    block_engine_url: String,
}

#[derive(Debug, Serialize)]
struct SendBundleRequest {
    jsonrpc: String,
    id: u64,
    method: String,
    params: Vec<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct JitoResponse {
    result: Option<String>,
    error: Option<JitoError>,
}

#[derive(Debug, Deserialize)]
struct JitoError {
    message: String,
}

#[derive(Debug, Deserialize)]
struct BundleStatusResponse {
    result: Option<BundleStatusResult>,
    error: Option<JitoError>,
}

/// Response wrapper for Jito bundle status queries.
#[derive(Debug, Clone, Deserialize)]
pub struct BundleStatusResult {
    /// Status entries for queried bundles.
    pub value: Vec<BundleStatus>,
}

/// Status of a single submitted Jito bundle.
#[derive(Debug, Clone, Deserialize)]
pub struct BundleStatus {
    /// Unique bundle identifier.
    pub bundle_id: String,
    /// Current status (e.g., "Landed", "Invalid", "Failed").
    pub status: String,
    /// Slot number where bundle landed, if successful.
    pub landed_slot: Option<u64>,
}

/// Status information for a Jito bundle, returned by `get_bundle_statuses`.
#[derive(Debug, Clone)]
pub struct BundleStatusInfo {
    /// Unique bundle identifier.
    pub bundle_id: String,
    /// Current status: "Invalid", "Failed", "Landed", etc.
    pub status: String,
    /// Slot number where the bundle landed, if successful.
    pub landed_slot: Option<u64>,
}

impl JitoClient {
    /// Create a new Jito client.
    pub fn new(block_engine_url: &str) -> Self {
        info!(url = %block_engine_url, "jito client initialized");
        Self {
            http: Client::new(),
            block_engine_url: block_engine_url.trim_end_matches('/').to_string(),
        }
    }

    /// Build a bundle from a vector of signed transactions.
    /// The last transaction should include a Jito tip.
    pub fn build_bundle(transactions: &[Transaction]) -> Result<Vec<String>, FlowpilotError> {
        if transactions.is_empty() {
            return Err(FlowpilotError::JitoBundleRejected(
                "bundle must contain at least one transaction".into(),
            ));
        }

        if transactions.len() > 5 {
            return Err(FlowpilotError::JitoBundleRejected(
                "bundle cannot contain more than 5 transactions".into(),
            ));
        }

        let encoded: Vec<String> = transactions
            .iter()
            .map(|tx| {
                let serialized = bincode::serialize(tx).map_err(|e| {
                    FlowpilotError::Serialization(format!("failed to serialize transaction: {e}"))
                })?;
                Ok(bs58_encode(&serialized))
            })
            .collect::<Result<Vec<_>, FlowpilotError>>()?;

        debug!(tx_count = encoded.len(), "bundle built");
        Ok(encoded)
    }

    /// Submit a bundle to the Jito block engine.
    pub async fn send_bundle(
        &self,
        encoded_transactions: Vec<String>,
    ) -> Result<String, FlowpilotError> {
        let request = SendBundleRequest {
            jsonrpc: "2.0".into(),
            id: 1,
            method: "sendBundle".into(),
            params: vec![encoded_transactions],
        };

        let url = format!("{}/api/v1/bundles", self.block_engine_url);
        debug!(url = %url, "submitting bundle");

        let response = self
            .http
            .post(&url)
            .json(&request)
            .send()
            .await
            .map_err(|e| FlowpilotError::Http(format!("jito bundle submission failed: {e}")))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            error!(status = %status, body = %body, "jito returned error");
            return Err(FlowpilotError::JitoBundleRejected(format!(
                "HTTP {status}: {body}"
            )));
        }

        let jito_response: JitoResponse = response.json().await.map_err(|e| {
            FlowpilotError::Serialization(format!("failed to parse jito response: {e}"))
        })?;

        if let Some(err) = jito_response.error {
            return Err(FlowpilotError::JitoBundleRejected(err.message));
        }

        let bundle_id = jito_response
            .result
            .ok_or_else(|| FlowpilotError::JitoBundleRejected("no bundle id in response".into()))?;

        info!(bundle_id = %bundle_id, "bundle submitted");
        Ok(bundle_id)
    }

    /// Check the status of a submitted bundle.
    pub async fn bundle_status(
        &self,
        bundle_id: &str,
    ) -> Result<Option<BundleStatus>, FlowpilotError> {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getBundleStatuses",
            "params": [[bundle_id]]
        });

        let url = format!("{}/api/v1/bundles", self.block_engine_url);

        let response = self
            .http
            .post(&url)
            .json(&request)
            .send()
            .await
            .map_err(|e| FlowpilotError::Http(format!("bundle status check failed: {e}")))?;

        if !response.status().is_success() {
            let body = response.text().await.unwrap_or_default();
            warn!(body = %body, "bundle status check returned error");
            return Ok(None);
        }

        let status_response: BundleStatusResponse = response.json().await.map_err(|e| {
            FlowpilotError::Serialization(format!("failed to parse bundle status: {e}"))
        })?;

        if let Some(err) = status_response.error {
            warn!(error = %err.message, "bundle status error");
            return Ok(None);
        }

        let status = status_response
            .result
            .and_then(|r| r.value.into_iter().find(|s| s.bundle_id == bundle_id));

        Ok(status)
    }

    /// Check the status of multiple submitted bundles in a single call.
    ///
    /// Returns a `Vec<BundleStatusInfo>` with the status of each bundle.
    /// Bundles not found by the block engine are omitted from the response.
    pub async fn get_bundle_statuses(
        &self,
        bundle_ids: &[String],
    ) -> Result<Vec<BundleStatusInfo>, FlowpilotError> {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "getBundleStatuses",
            "params": [bundle_ids]
        });

        let url = format!("{}/api/v1/bundles", self.block_engine_url);

        let response = self
            .http
            .post(&url)
            .json(&request)
            .send()
            .await
            .map_err(|e| FlowpilotError::Http(format!("bundle statuses check failed: {e}")))?;

        if !response.status().is_success() {
            let body = response.text().await.unwrap_or_default();
            warn!(body = %body, "bundle statuses check returned error");
            return Ok(Vec::new());
        }

        let status_response: BundleStatusResponse = response.json().await.map_err(|e| {
            FlowpilotError::Serialization(format!("failed to parse bundle statuses: {e}"))
        })?;

        if let Some(err) = status_response.error {
            warn!(error = %err.message, "bundle statuses error");
            return Ok(Vec::new());
        }

        let statuses = status_response
            .result
            .map(|r| {
                r.value
                    .into_iter()
                    .map(|s| BundleStatusInfo {
                        bundle_id: s.bundle_id,
                        status: s.status,
                        landed_slot: s.landed_slot,
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(statuses)
    }

    /// Create a tip instruction to the Jito tip program.
    /// The tip is paid in lamports to one of the Jito tip accounts.
    pub fn create_tip_instruction(
        payer: &Pubkey,
        tip_lamports: u64,
    ) -> solana_sdk::instruction::Instruction {
        // Jito tip account (one of the 8 tip accounts)
        let tip_account: Pubkey =
            solana_sdk::pubkey!("96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5");
        system_instruction::transfer(payer, &tip_account, tip_lamports)
    }
}

fn bs58_encode(data: &[u8]) -> String {
    solana_sdk::bs58::encode(data).into_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::{
        hash::Hash,
        message::Message,
        signer::{Signer, keypair::Keypair},
    };

    #[test]
    fn test_build_bundle_empty() {
        let result = JitoClient::build_bundle(&[]);
        assert!(result.is_err());
    }

    #[test]
    fn test_build_bundle_too_many() {
        let keypair = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let txs: Vec<Transaction> = (0..6)
            .map(|_| {
                let ix = system_instruction::transfer(&keypair.pubkey(), &to, 1000);
                let msg = Message::new(&[ix], Some(&keypair.pubkey()));
                let mut tx = Transaction::new_unsigned(msg);
                tx.sign(&[&keypair], blockhash);
                tx
            })
            .collect();

        let result = JitoClient::build_bundle(&txs);
        assert!(result.is_err());
    }

    #[test]
    fn test_build_bundle_single_tx() {
        let keypair = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&keypair.pubkey(), &to, 1000);
        let msg = Message::new(&[ix], Some(&keypair.pubkey()));
        let mut tx = Transaction::new_unsigned(msg);
        tx.sign(&[&keypair], blockhash);

        let bundle = JitoClient::build_bundle(&[tx]).unwrap();
        assert_eq!(bundle.len(), 1);
        assert!(!bundle[0].is_empty());
    }

    #[test]
    fn test_create_tip_instruction() {
        let payer = Pubkey::new_unique();
        let ix = JitoClient::create_tip_instruction(&payer, 10_000);
        assert_eq!(ix.program_id, solana_system_interface::program::id());
    }

    #[test]
    fn test_jito_client_new() {
        let client = JitoClient::new("https://mainnet.block-engine.jito.wtf");
        assert_eq!(
            client.block_engine_url,
            "https://mainnet.block-engine.jito.wtf"
        );
    }

    #[test]
    fn test_jito_client_url_trailing_slash() {
        let client = JitoClient::new("https://example.com/");
        assert_eq!(client.block_engine_url, "https://example.com");
    }

    #[test]
    fn test_jito_client_url_multiple_trailing_slashes() {
        let client = JitoClient::new("https://example.com///");
        // Only one slash should be removed by trim_end_matches
        assert_eq!(client.block_engine_url, "https://example.com");
    }

    #[test]
    fn test_build_bundle_max_transactions() {
        let keypair = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        // Create exactly 5 transactions (the max)
        let txs: Vec<Transaction> = (0..5)
            .map(|_| {
                let ix = system_instruction::transfer(&keypair.pubkey(), &to, 1000);
                let msg = Message::new(&[ix], Some(&keypair.pubkey()));
                let mut tx = Transaction::new_unsigned(msg);
                tx.sign(&[&keypair], blockhash);
                tx
            })
            .collect();

        let bundle = JitoClient::build_bundle(&txs).unwrap();
        assert_eq!(bundle.len(), 5);
    }

    #[test]
    fn test_create_tip_instruction_amount() {
        let payer = Pubkey::new_unique();
        let tip_amount = 50_000; // 50,000 lamports
        let ix = JitoClient::create_tip_instruction(&payer, tip_amount);

        // Verify it's a system transfer
        assert_eq!(ix.program_id, solana_system_interface::program::id());

        // Verify accounts: source (payer), destination (tip account)
        assert_eq!(ix.accounts.len(), 2);
        assert_eq!(ix.accounts[0].pubkey, payer);
        assert!(ix.accounts[0].is_writable);
        assert!(ix.accounts[0].is_signer);
    }

    #[test]
    fn test_create_tip_instruction_zero_lamports() {
        let payer = Pubkey::new_unique();
        // Zero lamports tip is valid (though not useful)
        let ix = JitoClient::create_tip_instruction(&payer, 0);
        assert_eq!(ix.program_id, solana_system_interface::program::id());
    }

    #[test]
    fn test_build_bundle_transactions_encoded() {
        let keypair = Keypair::new();
        let to = Pubkey::new_unique();
        let blockhash = Hash::new_unique();

        let ix = system_instruction::transfer(&keypair.pubkey(), &to, 1000);
        let msg = Message::new(&[ix], Some(&keypair.pubkey()));
        let mut tx = Transaction::new_unsigned(msg);
        tx.sign(&[&keypair], blockhash);

        let bundle = JitoClient::build_bundle(&[tx.clone()]).unwrap();
        assert_eq!(bundle.len(), 1);

        // The encoded string should be base58
        let encoded = &bundle[0];
        assert!(!encoded.is_empty());

        // Base58 characters are alphanumeric (no +, /, =)
        assert!(encoded.chars().all(|c| c.is_alphanumeric()));
    }

    #[test]
    fn test_bundle_status_types() {
        // Test that BundleStatus can be constructed
        let status = BundleStatus {
            bundle_id: "test-bundle-id".to_string(),
            status: "Landed".to_string(),
            landed_slot: Some(12345),
        };

        assert_eq!(status.bundle_id, "test-bundle-id");
        assert_eq!(status.status, "Landed");
        assert_eq!(status.landed_slot, Some(12345));
    }

    #[test]
    fn test_bundle_status_pending() {
        let status = BundleStatus {
            bundle_id: "pending-bundle".to_string(),
            status: "Pending".to_string(),
            landed_slot: None,
        };

        assert_eq!(status.status, "Pending");
        assert!(status.landed_slot.is_none());
    }

    #[test]
    fn test_bundle_status_result() {
        let result = BundleStatusResult {
            value: vec![
                BundleStatus {
                    bundle_id: "bundle1".to_string(),
                    status: "Landed".to_string(),
                    landed_slot: Some(100),
                },
                BundleStatus {
                    bundle_id: "bundle2".to_string(),
                    status: "Pending".to_string(),
                    landed_slot: None,
                },
            ],
        };

        assert_eq!(result.value.len(), 2);
        assert_eq!(result.value[0].bundle_id, "bundle1");
        assert_eq!(result.value[1].bundle_id, "bundle2");
    }

    #[test]
    fn test_bundle_status_info_landed() {
        let info = BundleStatusInfo {
            bundle_id: "abc123".to_string(),
            status: "Landed".to_string(),
            landed_slot: Some(42_000_000),
        };
        assert_eq!(info.status, "Landed");
        assert_eq!(info.landed_slot, Some(42_000_000));
    }

    #[test]
    fn test_bundle_status_info_invalid() {
        let info = BundleStatusInfo {
            bundle_id: "def456".to_string(),
            status: "Invalid".to_string(),
            landed_slot: None,
        };
        assert_eq!(info.status, "Invalid");
        assert!(info.landed_slot.is_none());
    }

    #[test]
    fn test_bundle_status_info_clone() {
        let info = BundleStatusInfo {
            bundle_id: "clone-test".to_string(),
            status: "Failed".to_string(),
            landed_slot: None,
        };
        let cloned = info.clone();
        assert_eq!(cloned.bundle_id, info.bundle_id);
        assert_eq!(cloned.status, info.status);
    }
}
