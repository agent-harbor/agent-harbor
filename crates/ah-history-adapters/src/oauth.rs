// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OAuth 2.0 access tokens for the API adapters that need one (Gmail,
//! Outlook).
//!
//! A vault credential is either an access token, used as it is, or a JSON
//! object `{"client_id", "client_secret"?, "refresh_token"[, "token_uri",
//! "scope"]}`, which is exchanged for an access token at the token endpoint
//! with the refresh-token grant (RFC 6749 § 6) at each sync, so a
//! short-lived access token never has to be sealed. The endpoint must be
//! https, or a loopback host. A refused grant (`400 invalid_grant`, RFC 6749
//! § 5.2) is an authentication failure that repeats neither the refresh token
//! nor the client secret.

use std::sync::Arc;

use serde::Deserialize;

use crate::error::AdapterError;
use crate::http::{ApiClient, Secret, Sleeper};

#[derive(Deserialize)]
struct RefreshCredential {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    refresh_token: String,
    #[serde(default)]
    token_uri: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

/// An access token for `secret` (see the module documentation), exchanged
/// at `default_token_uri` unless the credential names its own endpoint.
///
/// # Errors
///
/// [`AdapterError::Auth`] when the endpoint refuses the refresh token;
/// [`AdapterError::Config`] for credential JSON of another shape or an
/// endpoint that is not https or loopback.
pub async fn access_token(
    platform: &'static str,
    secret: Secret,
    default_token_uri: &str,
    sleeper: Arc<dyn Sleeper>,
) -> Result<Secret, AdapterError> {
    let trimmed = secret.expose().trim();
    if !trimmed.starts_with('{') {
        return Ok(Secret::new(trimmed.to_string()));
    }
    let refresh: RefreshCredential = serde_json::from_str(trimmed).map_err(|_| {
        AdapterError::Config(format!(
            "the {platform} credential is JSON but not {{client_id, client_secret, refresh_token}}"
        ))
    })?;
    let uri = refresh.token_uri.clone().unwrap_or_else(|| default_token_uri.to_string());
    let uri = ah_config_types::data_sources::history_accounts::validate_api_base(&uri)
        .map_err(|error| AdapterError::Config(format!("{platform} token_uri: {error}")))?;
    let url = url::Url::parse(&uri)
        .map_err(|error| AdapterError::Config(format!("{platform} token_uri: {error}")))?;
    let client = ApiClient::new(platform, &uri, None, sleeper)?;
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "refresh_token"),
        ("client_id", &refresh.client_id),
        ("refresh_token", &refresh.refresh_token),
    ];
    if let Some(client_secret) = refresh.client_secret.as_deref() {
        form.push(("client_secret", client_secret));
    }
    if let Some(scope) = refresh.scope.as_deref() {
        form.push(("scope", scope));
    }
    let response =
        client
            .post_form_unauthenticated(&url, &form)
            .await
            .map_err(|error| match error {
                AdapterError::Status { status, detail, .. } if status == "400" => {
                    AdapterError::Auth {
                        platform,
                        detail: format!("the refresh token was refused ({detail})"),
                    }
                }
                other => other,
            })?;
    #[derive(Deserialize)]
    struct TokenResponse {
        access_token: String,
    }
    let token: TokenResponse = response.json(platform)?;
    Ok(Secret::new(token.access_token))
}
