use std::time::Duration;

use flowpilot_core::FlowpilotError;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use tracing::{debug, warn};

const JUPITER_API_BASE: &str = "https://quote-api.jup.ag/v6";

/// Client for Jupiter Quote API v6.
pub struct JupiterClient {
    http: reqwest::Client,
    base_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteResponse {
    pub input_mint: String,
    pub in_amount: String,
    pub output_mint: String,
    pub out_amount: String,
    pub other_amount_threshold: String,
    pub swap_mode: String,
    pub slippage_bps: u32,
    pub price_impact_pct: String,
    pub route_plan: Vec<RoutePlanStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutePlanStep {
    pub swap_info: SwapInfo,
    pub percent: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapInfo {
    pub amm_key: String,
    pub label: Option<String>,
    pub input_mint: String,
    pub output_mint: String,
    pub in_amount: String,
    pub out_amount: String,
    pub fee_amount: String,
    pub fee_mint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapResponse {
    pub swap_transaction: String,
    pub last_valid_block_height: u64,
}

/// Parsed quote with Decimal amounts.
#[derive(Debug, Clone)]
pub struct ParsedQuote {
    pub input_mint: String,
    pub output_mint: String,
    pub in_amount: Decimal,
    pub out_amount: Decimal,
    pub price_impact_pct: Decimal,
    pub price: Decimal,
}

impl JupiterClient {
    /// Create a new Jupiter client with default base URL.
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("failed to build reqwest client"),
            base_url: JUPITER_API_BASE.to_string(),
        }
    }

    /// Create a new Jupiter client with a custom base URL.
    pub fn with_base_url(base_url: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("failed to build reqwest client"),
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }

    /// Get a quote for swapping tokens.
    pub async fn quote(
        &self,
        input_mint: &str,
        output_mint: &str,
        amount: u64,
        slippage_bps: Option<u32>,
    ) -> Result<QuoteResponse, FlowpilotError> {
        let url = format!("{}/quote", self.base_url);
        let slippage = slippage_bps.unwrap_or(50);

        debug!(
            input_mint = %input_mint,
            output_mint = %output_mint,
            amount,
            slippage_bps = slippage,
            "fetching jupiter quote"
        );

        let full_url = format!(
            "{}?inputMint={}&outputMint={}&amount={}&slippageBps={}",
            url, input_mint, output_mint, amount, slippage
        );

        let response = self
            .http
            .get(&full_url)
            .send()
            .await
            .map_err(|e| FlowpilotError::Http(format!("jupiter quote request failed: {e}")))?;

        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| FlowpilotError::Http(format!("failed to read response body: {e}")))?;

        if !status.is_success() {
            warn!(body = %body, "jupiter quote error");
            return Err(FlowpilotError::Http(format!("jupiter quote error: {body}")));
        }

        let quote: QuoteResponse = serde_json::from_str(&body).map_err(|e| {
            FlowpilotError::Serialization(format!("failed to parse jupiter quote: {e}"))
        })?;

        debug!(
            in_amount = %quote.in_amount,
            out_amount = %quote.out_amount,
            "jupiter quote received"
        );

        Ok(quote)
    }

    /// Parse a quote response into typed Decimal values.
    pub fn parse_quote(quote: &QuoteResponse) -> Result<ParsedQuote, FlowpilotError> {
        let in_amount = Decimal::from_str(&quote.in_amount)
            .map_err(|e| FlowpilotError::Serialization(format!("invalid in_amount: {e}")))?;
        let out_amount = Decimal::from_str(&quote.out_amount)
            .map_err(|e| FlowpilotError::Serialization(format!("invalid out_amount: {e}")))?;
        let price_impact_pct = Decimal::from_str(&quote.price_impact_pct)
            .map_err(|e| FlowpilotError::Serialization(format!("invalid price_impact_pct: {e}")))?;

        let price = if in_amount.is_zero() {
            Decimal::ZERO
        } else {
            out_amount / in_amount
        };

        Ok(ParsedQuote {
            input_mint: quote.input_mint.clone(),
            output_mint: quote.output_mint.clone(),
            in_amount,
            out_amount,
            price_impact_pct,
            price,
        })
    }

    /// Get swap transaction bytes for a given quote.
    pub async fn swap(
        &self,
        quote: &QuoteResponse,
        user_public_key: &str,
    ) -> Result<SwapResponse, FlowpilotError> {
        let url = format!("{}/swap", self.base_url);

        let body = serde_json::json!({
            "quoteResponse": quote,
            "userPublicKey": user_public_key,
            "wrapAndUnwrapSol": true,
        });

        let body_str = serde_json::to_string(&body).map_err(|e| {
            FlowpilotError::Serialization(format!("failed to serialize swap request: {e}"))
        })?;

        let response = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .body(body_str)
            .send()
            .await
            .map_err(|e| FlowpilotError::Http(format!("jupiter swap request failed: {e}")))?;

        let status = response.status();
        let response_body = response
            .text()
            .await
            .map_err(|e| FlowpilotError::Http(format!("failed to read swap response: {e}")))?;

        if !status.is_success() {
            return Err(FlowpilotError::Http(format!(
                "jupiter swap error: {response_body}"
            )));
        }

        let swap: SwapResponse = serde_json::from_str(&response_body).map_err(|e| {
            FlowpilotError::Serialization(format!("failed to parse swap response: {e}"))
        })?;

        Ok(swap)
    }
}

impl Default for JupiterClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sample_quote_response() -> QuoteResponse {
        QuoteResponse {
            input_mint: "So11111111111111111111111111111111111111112".into(),
            in_amount: "1000000000".into(),
            output_mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".into(),
            out_amount: "10050000".into(),
            other_amount_threshold: "10000000".into(),
            swap_mode: "ExactIn".into(),
            slippage_bps: 50,
            price_impact_pct: "0.01".into(),
            route_plan: vec![],
        }
    }

    #[test]
    fn test_parse_quote() {
        let quote = sample_quote_response();
        let parsed = JupiterClient::parse_quote(&quote).unwrap();
        assert_eq!(parsed.in_amount, dec!(1000000000));
        assert_eq!(parsed.out_amount, dec!(10050000));
        assert_eq!(parsed.price_impact_pct, dec!(0.01));
        // price = 10050000 / 1000000000 = 0.01005
        assert_eq!(parsed.price, dec!(0.01005));
    }

    #[test]
    fn test_parse_quote_zero_input() {
        let mut quote = sample_quote_response();
        quote.in_amount = "0".into();
        let parsed = JupiterClient::parse_quote(&quote).unwrap();
        assert_eq!(parsed.price, Decimal::ZERO);
    }

    #[test]
    fn test_parse_quote_invalid_amount() {
        let mut quote = sample_quote_response();
        quote.in_amount = "not_a_number".into();
        let result = JupiterClient::parse_quote(&quote);
        assert!(result.is_err());
    }

    #[test]
    fn test_jupiter_client_default() {
        let client = JupiterClient::default();
        assert_eq!(client.base_url, JUPITER_API_BASE);
    }

    #[test]
    fn test_jupiter_client_custom_url() {
        let client = JupiterClient::with_base_url("https://custom.api.com/");
        assert_eq!(client.base_url, "https://custom.api.com");
    }
}
