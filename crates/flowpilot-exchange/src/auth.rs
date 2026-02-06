use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Sign a request payload using HMAC-SHA256.
///
/// The signature is computed over `message` (typically "method + id + api_key + params + nonce")
/// and returned as a hex-encoded string.
pub fn sign_request(secret_key: &str, message: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret_key.as_bytes()).expect("HMAC accepts any key length");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Build the signing payload for Crypto.com Exchange API.
///
/// Format: method + id + api_key + params_string + nonce
pub fn build_sign_payload(
    method: &str,
    id: u64,
    api_key: &str,
    params_sorted: &str,
    nonce: u64,
) -> String {
    format!("{method}{id}{api_key}{params_sorted}{nonce}")
}

/// Sort JSON object keys and concatenate key-value pairs for signing.
/// For nested objects/arrays the JSON-serialized value is used.
pub fn sort_params(params: &serde_json::Value) -> String {
    match params {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            keys.iter()
                .map(|k| {
                    let v = &map[*k];
                    match v {
                        serde_json::Value::String(s) => format!("{k}{s}"),
                        serde_json::Value::Number(n) => format!("{k}{n}"),
                        serde_json::Value::Bool(b) => format!("{k}{b}"),
                        serde_json::Value::Null => k.to_string(),
                        _ => format!("{k}{v}"),
                    }
                })
                .collect::<Vec<_>>()
                .join("")
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sign_request() {
        let sig = sign_request("secret", "hello");
        // HMAC-SHA256 of "hello" with key "secret" is deterministic
        assert_eq!(sig.len(), 64); // hex-encoded 32 bytes
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn test_sign_request_deterministic() {
        let sig1 = sign_request("key123", "some message");
        let sig2 = sign_request("key123", "some message");
        assert_eq!(sig1, sig2);
    }

    #[test]
    fn test_sign_request_different_keys() {
        let sig1 = sign_request("key1", "message");
        let sig2 = sign_request("key2", "message");
        assert_ne!(sig1, sig2);
    }

    #[test]
    fn test_build_sign_payload() {
        let payload = build_sign_payload("private/get-order-detail", 1, "api_key_123", "", 1000);
        assert_eq!(payload, "private/get-order-detail1api_key_1231000");
    }

    #[test]
    fn test_sort_params_empty_object() {
        let params = serde_json::json!({});
        assert_eq!(sort_params(&params), "");
    }

    #[test]
    fn test_sort_params_sorted() {
        let params = serde_json::json!({
            "instrument_name": "BTC_USDT",
            "side": "BUY",
            "amount": "0.1"
        });
        let result = sort_params(&params);
        assert_eq!(result, "amount0.1instrument_nameBTC_USDTsideBUY");
    }

    #[test]
    fn test_sort_params_with_numbers() {
        let params = serde_json::json!({
            "price": 50000,
            "qty": 1
        });
        let result = sort_params(&params);
        assert_eq!(result, "price50000qty1");
    }
}
