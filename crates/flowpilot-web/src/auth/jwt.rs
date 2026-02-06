//! JWT authentication implementation.

use axum::{
    Json, RequestPartsExt,
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use axum_extra::{
    TypedHeader,
    headers::{Authorization, authorization::Bearer},
};
use chrono::{Duration, Utc};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// JWT configuration.
#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// Secret key for signing tokens.
    pub secret: String,
    /// Token expiry duration in seconds.
    pub expiry_secs: u64,
}

/// JWT claims payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    /// Subject (user ID or API key identifier).
    pub sub: String,
    /// Expiration time (Unix timestamp).
    pub exp: i64,
    /// Issued at time (Unix timestamp).
    pub iat: i64,
    /// Optional role for authorization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl Claims {
    /// Create new claims with the given subject.
    pub fn new(sub: impl Into<String>, expiry_secs: u64) -> Self {
        let now = Utc::now();
        Self {
            sub: sub.into(),
            iat: now.timestamp(),
            exp: (now + Duration::seconds(expiry_secs as i64)).timestamp(),
            role: None,
        }
    }

    /// Create claims with a role.
    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.role = Some(role.into());
        self
    }

    /// Check if the claims have expired.
    pub fn is_expired(&self) -> bool {
        Utc::now().timestamp() > self.exp
    }
}

/// JWT authentication errors.
#[derive(Error, Debug)]
pub enum JwtError {
    /// Token is missing from request.
    #[error("missing authorization header")]
    MissingToken,

    /// Token is invalid or malformed.
    #[error("invalid token: {0}")]
    InvalidToken(String),

    /// Token has expired.
    #[error("token has expired")]
    TokenExpired,

    /// Token encoding failed.
    #[error("failed to encode token: {0}")]
    EncodingFailed(String),
}

impl IntoResponse for JwtError {
    fn into_response(self) -> Response {
        let status = match &self {
            JwtError::MissingToken => StatusCode::UNAUTHORIZED,
            JwtError::InvalidToken(_) => StatusCode::UNAUTHORIZED,
            JwtError::TokenExpired => StatusCode::UNAUTHORIZED,
            JwtError::EncodingFailed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };

        let body = serde_json::json!({
            "success": false,
            "error": "unauthorized",
            "message": self.to_string(),
        });

        (status, Json(body)).into_response()
    }
}

/// JWT authentication helper.
#[derive(Clone)]
pub struct JwtAuth {
    config: AuthConfig,
}

impl JwtAuth {
    /// Create a new JWT auth helper.
    pub fn new(config: AuthConfig) -> Self {
        Self { config }
    }

    /// Generate a new JWT token for the given claims.
    pub fn generate_token(&self, claims: &Claims) -> Result<String, JwtError> {
        encode(
            &Header::default(),
            claims,
            &EncodingKey::from_secret(self.config.secret.as_bytes()),
        )
        .map_err(|e| JwtError::EncodingFailed(e.to_string()))
    }

    /// Validate a JWT token and return the claims.
    pub fn validate_token(&self, token: &str) -> Result<Claims, JwtError> {
        let token_data = decode::<Claims>(
            token,
            &DecodingKey::from_secret(self.config.secret.as_bytes()),
            &Validation::default(),
        )
        .map_err(|e| {
            if e.to_string().contains("ExpiredSignature") {
                JwtError::TokenExpired
            } else {
                JwtError::InvalidToken(e.to_string())
            }
        })?;

        Ok(token_data.claims)
    }

    /// Generate a token for a subject with default expiry.
    pub fn generate_for_subject(&self, sub: impl Into<String>) -> Result<String, JwtError> {
        let claims = Claims::new(sub, self.config.expiry_secs);
        self.generate_token(&claims)
    }
}

/// Extractor for authenticated requests.
///
/// Use this in handler functions to require authentication:
///
/// ```rust,ignore
/// async fn protected_handler(claims: AuthenticatedUser) -> impl IntoResponse {
///     format!("Hello, {}", claims.0.sub)
/// }
/// ```
#[derive(Debug, Clone)]
pub struct AuthenticatedUser(pub Claims);

impl<S> FromRequestParts<S> for AuthenticatedUser
where
    S: Send + Sync,
{
    type Rejection = JwtError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        // Extract the Authorization header
        let TypedHeader(Authorization(bearer)) = parts
            .extract::<TypedHeader<Authorization<Bearer>>>()
            .await
            .map_err(|_| JwtError::MissingToken)?;

        // Get auth config from extensions (set by middleware)
        let auth_config = parts
            .extensions
            .get::<AuthConfig>()
            .ok_or_else(|| JwtError::InvalidToken("auth not configured".into()))?;

        let jwt = JwtAuth::new(auth_config.clone());
        let claims = jwt.validate_token(bearer.token())?;

        Ok(AuthenticatedUser(claims))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> AuthConfig {
        AuthConfig {
            secret: "test-secret-key-for-testing".into(),
            expiry_secs: 3600,
        }
    }

    #[test]
    fn test_claims_creation() {
        let claims = Claims::new("user123", 3600);
        assert_eq!(claims.sub, "user123");
        assert!(!claims.is_expired());
        assert!(claims.role.is_none());
    }

    #[test]
    fn test_claims_with_role() {
        let claims = Claims::new("user123", 3600).with_role("admin");
        assert_eq!(claims.role, Some("admin".into()));
    }

    #[test]
    fn test_generate_and_validate_token() {
        let jwt = JwtAuth::new(test_config());
        let claims = Claims::new("test-user", 3600);

        let token = jwt.generate_token(&claims).unwrap();
        assert!(!token.is_empty());

        let validated = jwt.validate_token(&token).unwrap();
        assert_eq!(validated.sub, "test-user");
    }

    #[test]
    fn test_invalid_token() {
        let jwt = JwtAuth::new(test_config());
        let result = jwt.validate_token("invalid-token");
        assert!(matches!(result, Err(JwtError::InvalidToken(_))));
    }

    #[test]
    fn test_expired_token() {
        let config = AuthConfig {
            secret: "test-secret".into(),
            expiry_secs: 0, // Immediate expiry
        };
        let jwt = JwtAuth::new(config);

        // Create claims that are already expired
        let mut claims = Claims::new("user", 0);
        claims.exp = Utc::now().timestamp() - 100; // 100 seconds ago

        let token = jwt.generate_token(&claims).unwrap();
        let result = jwt.validate_token(&token);
        assert!(matches!(result, Err(JwtError::TokenExpired)));
    }

    #[test]
    fn test_generate_for_subject() {
        let jwt = JwtAuth::new(test_config());
        let token = jwt.generate_for_subject("api-key-1").unwrap();
        assert!(!token.is_empty());

        let claims = jwt.validate_token(&token).unwrap();
        assert_eq!(claims.sub, "api-key-1");
    }
}
