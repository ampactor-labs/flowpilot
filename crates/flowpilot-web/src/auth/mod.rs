//! Authentication module for the web server.
//!
//! Provides JWT-based authentication for protecting API endpoints.

mod jwt;

pub use jwt::{AuthConfig, AuthenticatedUser, Claims, JwtAuth, JwtError};
