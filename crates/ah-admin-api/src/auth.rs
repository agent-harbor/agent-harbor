// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Admin API bearer-token authentication.
//!
//! Admin endpoints are intentionally protected by a small explicit bearer-token
//! configuration instead of any built-in default secret. Production callers must
//! provide at least one token through config or environment.

use crate::models::ErrorResponse;
use axum::{
    body::Body,
    extract::State,
    http::{HeaderValue, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};

/// Environment variable containing comma-separated admin bearer tokens.
pub const ADMIN_BEARER_TOKENS_ENV: &str = "ADMIN_API_BEARER_TOKENS";

/// Configured admin bearer tokens.
#[derive(Clone, Eq, PartialEq)]
pub struct AdminAuthConfig {
    bearer_tokens: Vec<String>,
}

/// Authenticated admin actor attached to requests after bearer-token validation.
///
/// The ID is a stable fingerprint of the accepted bearer token. It lets audit
/// logs identify which configured credential performed an action without
/// storing or returning the credential itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminActor {
    token_id: String,
}

impl AdminActor {
    /// Stable non-secret identifier for the accepted admin bearer token.
    pub fn token_id(&self) -> &str {
        &self.token_id
    }
}

impl AdminAuthConfig {
    /// Build an admin auth config from explicit bearer tokens.
    ///
    /// Tokens are trimmed, empty values are rejected, and duplicate tokens are
    /// removed. Callers that intentionally want a fail-closed router should use
    /// [`Self::deny_all`].
    pub fn new<I, S>(tokens: I) -> Result<Self, AdminAuthConfigError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut bearer_tokens = Vec::new();

        for token in tokens {
            let token = token.into();
            let trimmed = token.trim();
            if trimmed.is_empty() {
                return Err(AdminAuthConfigError::EmptyToken);
            }
            if !bearer_tokens.iter().any(|existing| existing == trimmed) {
                bearer_tokens.push(trimmed.to_string());
            }
        }

        if bearer_tokens.is_empty() {
            return Err(AdminAuthConfigError::MissingTokens);
        }

        Ok(Self { bearer_tokens })
    }

    /// Build an auth config from `ADMIN_API_BEARER_TOKENS`.
    ///
    /// The variable is parsed as a comma-separated token list.
    pub fn from_env() -> Result<Self, AdminAuthConfigError> {
        let raw = std::env::var(ADMIN_BEARER_TOKENS_ENV)
            .map_err(|_| AdminAuthConfigError::MissingTokens)?;
        Self::new(raw.split(','))
    }

    /// Build a config that rejects every admin request.
    ///
    /// This is useful as a safe library default because it avoids silently
    /// exposing admin endpoints when callers forget to pass explicit auth config.
    pub fn deny_all() -> Self {
        Self {
            bearer_tokens: Vec::new(),
        }
    }

    fn actor_for_authorization_header(&self, value: Option<&HeaderValue>) -> Option<AdminActor> {
        let value = value?;

        let Ok(value) = value.to_str() else {
            return None;
        };

        let provided_token = value.strip_prefix("Bearer ")?;

        if provided_token.is_empty() {
            return None;
        }

        self.bearer_tokens
            .iter()
            .find(|expected_token| {
                constant_time_compare(expected_token.as_bytes(), provided_token.as_bytes())
            })
            .map(|expected_token| AdminActor {
                token_id: admin_token_id(expected_token),
            })
    }
}

/// Error returned for invalid admin auth configuration.
#[derive(Debug, thiserror::Error)]
pub enum AdminAuthConfigError {
    #[error("missing admin bearer tokens; set {ADMIN_BEARER_TOKENS_ENV}")]
    MissingTokens,

    #[error("admin bearer token entries must not be empty")]
    EmptyToken,
}

/// Axum middleware that rejects requests without valid admin bearer auth.
pub async fn require_admin_auth(
    State(config): State<AdminAuthConfig>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    if let Some(actor) =
        config.actor_for_authorization_header(req.headers().get(header::AUTHORIZATION))
    {
        req.extensions_mut().insert(actor);
        next.run(req).await
    } else {
        unauthorized_response()
    }
}

fn unauthorized_response() -> Response {
    let body = axum::Json(ErrorResponse {
        error: "unauthorized".to_string(),
        message: "Missing or invalid admin bearer token".to_string(),
        details: None,
    });

    (StatusCode::UNAUTHORIZED, body).into_response()
}

fn admin_token_id(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let encoded = hex::encode(digest);
    format!("admin-token:{}", &encoded[..16])
}

/// Constant-time comparison of two byte slices.
///
/// Shared with [`crate::portal::auth`], which compares portal session tokens
/// with the same guarantees.
///
/// # References
/// - <https://en.wikipedia.org/wiki/Timing_attack>
pub(crate) fn constant_time_compare(a: &[u8], b: &[u8]) -> bool {
    let len_matches = a.len() == b.len();
    let len = a.len().min(b.len());

    let mut result: u8 = 0;
    for i in 0..len {
        result |= a[i] ^ b[i];
    }

    len_matches && result == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_tokens_are_required() {
        assert!(matches!(
            AdminAuthConfig::new(Vec::<String>::new()),
            Err(AdminAuthConfigError::MissingTokens)
        ));
        assert!(matches!(
            AdminAuthConfig::new([" "]),
            Err(AdminAuthConfigError::EmptyToken)
        ));
    }

    #[test]
    fn bearer_token_validation_requires_exact_match() {
        let config = AdminAuthConfig::new(["admin-token"]).unwrap();

        let actor = config
            .actor_for_authorization_header(Some(&HeaderValue::from_static("Bearer admin-token")))
            .expect("valid bearer token returns admin actor");
        assert!(actor.token_id().starts_with("admin-token:"));
        assert_eq!(actor.token_id(), admin_token_id("admin-token"));
        assert!(config.actor_for_authorization_header(None).is_none());
        assert!(
            config
                .actor_for_authorization_header(Some(&HeaderValue::from_static(
                    "Bearer wrong-token"
                )))
                .is_none()
        );
        assert!(
            config
                .actor_for_authorization_header(Some(&HeaderValue::from_static(
                    "Basic admin-token"
                )))
                .is_none()
        );
        assert!(
            config
                .actor_for_authorization_header(Some(&HeaderValue::from_static("Bearer")))
                .is_none()
        );
    }

    #[test]
    fn deny_all_rejects_even_matching_looking_headers() {
        let config = AdminAuthConfig::deny_all();

        assert!(
            config
                .actor_for_authorization_header(Some(&HeaderValue::from_static(
                    "Bearer admin-token"
                )))
                .is_none()
        );
    }

    #[test]
    fn token_fingerprint_is_stable_and_does_not_expose_secret() {
        let token_id = admin_token_id("admin-token");
        assert!(token_id.starts_with("admin-token:"));
        assert_eq!(token_id.len(), "admin-token:".len() + 16);
        assert_ne!(token_id, "admin-token");
    }

    #[test]
    fn constant_time_compare_handles_equal_and_unequal_values() {
        assert!(constant_time_compare(b"token", b"token"));
        assert!(!constant_time_compare(b"token", b"other"));
        assert!(!constant_time_compare(b"token", b"token-longer"));
    }
}
