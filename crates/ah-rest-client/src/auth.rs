// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authentication methods for the REST API client

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

/// The `Authorization` scheme of [`AuthMethod::RecordingUpload`].
pub const RECORDING_UPLOAD_SCHEME: &str = "AhRecordingToken";

/// Renews a client's credential after the server refused it.
///
/// A [`crate::RestClient`] configured with one
/// ([`crate::RestClient::with_credential_renewal`]) answers an HTTP `401` by
/// asking it for a fresh credential and retrying the request once. Two
/// implementations exist: the CLI's stored-session refresh (the OSS
/// `refresh_token` grant, or the hosted platform's `/api/v1/auth/refresh`),
/// and an enrolled executor's recording-upload token, re-issued over its
/// fleet connection.
///
/// `rejected` is the credential the server just refused, so an implementation
/// shared by concurrent requests can tell that another request already renewed
/// it and hand back that result instead of renewing twice.
///
/// The error is a user-facing sentence (it may tell the user to run
/// `ah login`). It must never contain a credential.
#[async_trait::async_trait]
pub trait CredentialRenewal: Send + Sync {
    async fn renew(&self, rejected: &AuthMethod) -> Result<AuthMethod, String>;
}

/// The words a renewal error (and a refusal to resolve a server) starts with
/// when the user login the credential belonged to has **ended**: the hub
/// revoked it, or it outlived the hub's lifetime (`specs/Hub-User-Login.md`
/// HUL-AREQ4). The whole sentence is [`user_login_ended_message`].
///
/// Retrying cannot end that state, only a new `ah login` can, so a caller
/// that sees it stops instead of retrying: the CLI exits with code 3, and the
/// daemon's connection pool parks the server as `login_required`
/// ([`is_user_login_ended`]).
pub const USER_LOGIN_ENDED_PREFIX: &str = "user login for ";

/// What follows the server's name in [`user_login_ended_message`].
const USER_LOGIN_ENDED_INFIX: &str = " ended: run ah login --server ";

/// The message for an ended user login of `server` (the name the user knows
/// it by): `user login for <server> ended: run ah login --server <server>`
/// (`specs/Hub-User-Login.md` HUL-AREQ4).
pub fn user_login_ended_message(server: &str) -> String {
    format!("{USER_LOGIN_ENDED_PREFIX}{server}{USER_LOGIN_ENDED_INFIX}{server}")
}

/// Whether `message` (a renewal error, or a line of an error chain) says the
/// user login ended ([`user_login_ended_message`]). Matches the sentence
/// anywhere in `message`, so a context prefix does not hide it.
pub fn is_user_login_ended(message: &str) -> bool {
    message
        .find(USER_LOGIN_ENDED_PREFIX)
        .is_some_and(|at| message[at..].contains(USER_LOGIN_ENDED_INFIX))
}

/// Authentication methods supported by the API
#[derive(Clone, Default, PartialEq, Eq)]
pub enum AuthMethod {
    /// API Key authentication (`Authorization: ApiKey <token>`)
    ApiKey(String),
    /// OIDC/JWT Bearer token (`Authorization: Bearer <jwt>`)
    Bearer(String),
    /// An enrolled executor's recording-upload token
    /// (`Authorization: AhRecordingToken <token>`, Self-Hosted-Fleet.md §3.5).
    ///
    /// The hub issues it over the executor's SVID-authenticated fleet
    /// connection, and only the recording append/finalize routes of the one
    /// session it names accept it. It has a scheme of its own so it can never
    /// be mistaken for, or replayed as, a user's bearer session.
    RecordingUpload(String),
    /// No authentication
    #[default]
    None,
}

// Manual `Debug` impl: the raw token bytes carried in `ApiKey` / `Bearer` are
// capability-bearing (anyone who reads them can act as the client), so the
// derived `Debug` — which would print `ApiKey("sk-live-…")` verbatim — is a
// leak vector for any caller that formats an `AuthMethod` with `{:?}` into
// logs, transcripts, or error bodies. Redact the token bytes while preserving
// the scheme name so debug output still identifies the auth mode.
impl std::fmt::Debug for AuthMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthMethod::ApiKey(_) => f.debug_tuple("ApiKey").field(&"[REDACTED]").finish(),
            AuthMethod::Bearer(_) => f.debug_tuple("Bearer").field(&"[REDACTED]").finish(),
            AuthMethod::RecordingUpload(_) => {
                f.debug_tuple("RecordingUpload").field(&"[REDACTED]").finish()
            }
            AuthMethod::None => f.write_str("None"),
        }
    }
}

impl AuthMethod {
    /// Apply authentication headers to a request
    pub fn apply_to_headers(
        &self,
        headers: &mut HeaderMap,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let value = match self {
            AuthMethod::ApiKey(token) => format!("ApiKey {token}"),
            AuthMethod::Bearer(token) => format!("Bearer {token}"),
            AuthMethod::RecordingUpload(token) => format!("{RECORDING_UPLOAD_SCHEME} {token}"),
            AuthMethod::None => return Ok(()),
        };
        headers.insert(
            HeaderName::from_static("authorization"),
            HeaderValue::from_str(&value)?,
        );
        Ok(())
    }

    /// Create API key authentication from token string
    pub fn api_key(token: impl Into<String>) -> Self {
        Self::ApiKey(token.into())
    }

    /// Create bearer token authentication from JWT string
    pub fn bearer(token: impl Into<String>) -> Self {
        Self::Bearer(token.into())
    }

    /// Create recording-upload token authentication
    /// ([`AuthMethod::RecordingUpload`]).
    pub fn recording_upload(token: impl Into<String>) -> Self {
        Self::RecordingUpload(token.into())
    }
}

/// Authentication configuration for the client
#[derive(Clone, Default)]
pub struct AuthConfig {
    pub method: AuthMethod,
    pub org_id: Option<String>,
    /// Active-team selection within the org (Org-Team OT2). Sent as the
    /// `X-AH-Team` request header (mirroring `X-AH-Tenant`). A non-secret
    /// scoping hint: the server re-verifies it against live team membership
    /// before it scopes anything, so it is never authority on its own.
    pub team_id: Option<String>,
    /// Cooperative OSS user attribution (Remote-Mode M2). When set, outbound
    /// requests carry `X-User-Id: <user_id>` so a single-user OSS server can
    /// attribute created tasks / feedback responses to a named user. This is a
    /// cooperative identity hint, not a credential; the server only honours it in
    /// single-user mode. See `specs/Remote-Mode.md` §3.1.
    pub user_id: Option<String>,
}

// Manual `Debug` impl: `AuthConfig` composes an [`AuthMethod`] that must
// redact its token bytes on `{:?}` — see the `AuthMethod` `Debug` impl above.
// Debug-formatting the tenant id is fine because it is a non-secret scoping
// identifier, but the auth method delegates to its redacting impl so the
// enclosing config never smuggles the token past the redaction boundary.
impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthConfig")
            .field("method", &self.method)
            .field("org_id", &self.org_id)
            .field("team_id", &self.team_id)
            .field("user_id", &self.user_id)
            .finish()
    }
}

impl AuthConfig {
    /// Create a new auth config with API key authentication
    pub fn with_api_key(token: impl Into<String>) -> Self {
        Self {
            method: AuthMethod::api_key(token),
            org_id: None,
            team_id: None,
            user_id: None,
        }
    }

    /// Create a new auth config with bearer token authentication
    pub fn with_bearer(token: impl Into<String>) -> Self {
        Self {
            method: AuthMethod::bearer(token),
            org_id: None,
            team_id: None,
            user_id: None,
        }
    }

    /// Set the tenant ID for multi-tenant requests
    pub fn with_tenant_id(mut self, org_id: impl Into<String>) -> Self {
        self.org_id = Some(org_id.into());
        self
    }

    /// Set the active team ID for team-scoped requests (Org-Team OT2). Sent as
    /// the `X-AH-Team` header (mirroring `with_tenant_id`'s tenant header).
    pub fn with_team_id(mut self, team_id: impl Into<String>) -> Self {
        self.team_id = Some(team_id.into());
        self
    }

    /// The active team id, if any — for callers that thread `?team=` onto a URL.
    pub fn team_id(&self) -> Option<&str> {
        self.team_id.as_deref()
    }

    /// Set the cooperative OSS user-attribution id (Remote-Mode M2). Sent as the
    /// `X-User-Id` request header so a single-user OSS server attributes created
    /// tasks / feedback responses to this user.
    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    /// The cooperative user-attribution id, if any.
    pub fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    /// Get headers for this authentication configuration
    pub fn headers(&self) -> Result<HeaderMap, Box<dyn std::error::Error + Send + Sync>> {
        let mut headers = HeaderMap::new();

        // Apply authentication method
        self.method.apply_to_headers(&mut headers)?;

        // Add tenant header if specified
        if let Some(org_id) = &self.org_id {
            headers.insert(
                HeaderName::from_static("x-tenant-id"),
                HeaderValue::from_str(org_id)?,
            );
        }

        // Add active-team header if specified (Org-Team OT2). `X-AH-Team`
        // mirrors `X-AH-Tenant`; the server treats it as a re-verified hint.
        if let Some(team_id) = &self.team_id {
            headers.insert(
                HeaderName::from_static("x-ah-team"),
                HeaderValue::from_str(team_id)?,
            );
        }

        // Add cooperative user-attribution header if specified (Remote-Mode M2).
        // `X-User-Id` attributes created tasks / feedback responses to this user
        // on an OSS single-user server.
        if let Some(user_id) = &self.user_id {
            headers.insert(
                HeaderName::from_static("x-user-id"),
                HeaderValue::from_str(user_id)?,
            );
        }

        Ok(headers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hub-User-Login.md HUL-AREQ4: the ended-login sentence, recognised
    /// behind a context prefix and not in a mere mention of a login.
    #[test]
    fn an_ended_user_login_is_recognised_by_its_sentence() {
        let message = user_login_ended_message("hub");
        assert_eq!(
            message,
            "user login for hub ended: run ah login --server hub"
        );
        assert!(is_user_login_ended(&message));
        assert!(is_user_login_ended(&format!(
            "Authentication error: {message}"
        )));
        assert!(!is_user_login_ended(
            "the stored session for hub could not be renewed; run `ah login --server hub`"
        ));
        assert!(!is_user_login_ended("user login for hub is active"));
    }

    /// Verifies that API key authentication correctly formats the Authorization header
    /// as "ApiKey <token>".
    #[test]
    fn test_api_key_auth_headers() {
        let auth = AuthMethod::api_key("test-token");
        let mut headers = HeaderMap::new();
        auth.apply_to_headers(&mut headers).unwrap();

        assert_eq!(headers.get("authorization").unwrap(), "ApiKey test-token");
    }

    /// Verifies that bearer token authentication correctly formats the Authorization header
    /// as "Bearer <token>".
    #[test]
    fn test_bearer_auth_headers() {
        let auth = AuthMethod::bearer("jwt-token");
        let mut headers = HeaderMap::new();
        auth.apply_to_headers(&mut headers).unwrap();

        assert_eq!(headers.get("authorization").unwrap(), "Bearer jwt-token");
    }

    /// Verifies that AuthConfig correctly combines API key authentication with a tenant ID,
    /// producing both Authorization and X-Tenant-Id headers.
    #[test]
    fn test_auth_config_with_tenant() {
        let config = AuthConfig::with_api_key("token").with_tenant_id("acme");
        let headers = config.headers().unwrap();

        assert_eq!(headers.get("authorization").unwrap(), "ApiKey token");
        assert_eq!(headers.get("x-tenant-id").unwrap(), "acme");
    }

    /// OT2: the active team is sent as the `X-AH-Team` header (mirroring the
    /// tenant header), alongside auth and tenant headers; absent when unset.
    #[test]
    fn test_auth_config_with_team() {
        let config = AuthConfig::with_bearer("jwt").with_tenant_id("acme").with_team_id("team-1");
        let headers = config.headers().unwrap();

        assert_eq!(headers.get("authorization").unwrap(), "Bearer jwt");
        assert_eq!(headers.get("x-tenant-id").unwrap(), "acme");
        assert_eq!(headers.get("x-ah-team").unwrap(), "team-1");
        assert_eq!(config.team_id(), Some("team-1"));

        // Absent when no team is selected.
        let no_team = AuthConfig::with_bearer("jwt").with_tenant_id("acme");
        let headers = no_team.headers().unwrap();
        assert!(headers.get("x-ah-team").is_none());
        assert_eq!(no_team.team_id(), None);
    }

    // Regression: the `AuthMethod` enum used to derive `Debug`, which
    // formatted the captured token as `ApiKey("sk-live-…")` / `Bearer("eyJ…")`.
    // Any caller that logged an `AuthMethod` (or a struct that carried one)
    // with `{:?}` therefore leaked the capability-bearing token into log
    // sinks. The manual `Debug` impl in this module MUST redact those bytes.
    //
    // These tests fail on the pre-fix code (the derived `Debug` puts the
    // raw token in the output) and pass on the redacted impl.

    const ATTACK_API_KEY: &str = "sk-live-attack-api-key-should-not-leak";
    const ATTACK_BEARER: &str = "eyJhbGciOiJIUzI1NiJ9.attack-bearer.should-not-leak";

    fn assert_secret_absent(rendered: &str, secret: &str, label: &str) {
        assert!(
            !rendered.contains(secret),
            "{label} rendered by Debug leaked the raw secret: {rendered}"
        );
    }

    #[test]
    fn auth_method_debug_redacts_api_key() {
        let auth = AuthMethod::api_key(ATTACK_API_KEY);

        let rendered = format!("{auth:?}");
        assert_secret_absent(&rendered, ATTACK_API_KEY, "AuthMethod::ApiKey");
        assert!(
            rendered.contains("ApiKey"),
            "Debug output must still identify the ApiKey variant: {rendered}"
        );
        assert!(
            rendered.contains("[REDACTED]"),
            "Debug output must surface a redaction marker so operators know a \
             secret was suppressed: {rendered}"
        );

        // Structured-logging shape (`{:#?}`) has to stay redacted too.
        let pretty = format!("{auth:#?}");
        assert_secret_absent(&pretty, ATTACK_API_KEY, "AuthMethod::ApiKey pretty");
    }

    #[test]
    fn auth_method_debug_redacts_bearer_token() {
        let auth = AuthMethod::bearer(ATTACK_BEARER);

        let rendered = format!("{auth:?}");
        assert_secret_absent(&rendered, ATTACK_BEARER, "AuthMethod::Bearer");
        assert!(
            rendered.contains("Bearer"),
            "Debug output must still identify the Bearer variant: {rendered}"
        );
        assert!(
            rendered.contains("[REDACTED]"),
            "Debug output must surface a redaction marker: {rendered}"
        );

        let pretty = format!("{auth:#?}");
        assert_secret_absent(&pretty, ATTACK_BEARER, "AuthMethod::Bearer pretty");
    }

    #[test]
    fn recording_upload_token_uses_its_own_scheme_and_redacts() {
        let auth = AuthMethod::recording_upload(ATTACK_BEARER);
        let mut headers = HeaderMap::new();
        auth.apply_to_headers(&mut headers).unwrap();
        assert_eq!(
            headers.get("authorization").unwrap(),
            format!("AhRecordingToken {ATTACK_BEARER}").as_str()
        );
        let rendered = format!("{auth:?}");
        assert_secret_absent(&rendered, ATTACK_BEARER, "AuthMethod::RecordingUpload");
        assert!(rendered.contains("RecordingUpload"), "{rendered}");
    }

    #[test]
    fn auth_method_debug_none_variant_carries_no_secret() {
        let rendered = format!("{:?}", AuthMethod::None);
        assert!(
            rendered.contains("None"),
            "unexpected None rendering: {rendered}"
        );
    }

    #[test]
    fn auth_config_debug_delegates_to_redacted_auth_method() {
        // A config wrapper must not smuggle the token past the redaction
        // boundary: if the wrapping struct derives Debug, the inner
        // AuthMethod's redacting Debug is still invoked, but only when the
        // wrapper delegates to it (which the manual Debug impl above ensures).
        let config = AuthConfig::with_bearer(ATTACK_BEARER).with_tenant_id("acme");

        let rendered = format!("{config:?}");
        assert_secret_absent(&rendered, ATTACK_BEARER, "AuthConfig with Bearer");
        assert!(
            rendered.contains("acme"),
            "non-secret tenant hint should stay visible for diagnostics: {rendered}"
        );
        assert!(
            rendered.contains("[REDACTED]"),
            "AuthConfig Debug must retain the redaction marker: {rendered}"
        );

        // Also cover an ApiKey-shaped config.
        let api_cfg = AuthConfig::with_api_key(ATTACK_API_KEY);
        let rendered = format!("{api_cfg:?}");
        assert_secret_absent(&rendered, ATTACK_API_KEY, "AuthConfig with ApiKey");
        assert!(rendered.contains("[REDACTED]"));
    }
}
