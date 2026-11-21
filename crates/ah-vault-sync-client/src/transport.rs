// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTP transport for the vault object store.
//!
//! The object endpoints (`/api/v1/vault/objects`) are *not* part of
//! `ah-rest-api-contract`, so rather than widen that crate we speak them
//! directly over `reqwest`, using the exact `Authorization: Bearer <jwt>` header
//! shape `ah-rest-client`'s [`AuthMethod::Bearer`](ah_rest_client) emits and an
//! optional `X-Tenant-Id` header (same as `ah_rest_client::AuthConfig`).
//!
//! This keeps the dependency surface minimal (the design's "minimal deps"
//! principle for client crates) while matching the platform wire exactly.

use reqwest::{Client, StatusCode};
use url::Url;

use crate::error::{Result, SyncError};
use crate::wire::{
    EnrollmentEntry, GetObjectResponse, ListEnrollmentsResponse, ListObjectsResponse,
    PutObjectRequest, PutObjectResponse,
};

const REDACTED_RESPONSE_BODY: &str = "response body redacted";

/// The result of a `PUT` attempt that distinguishes a stale-version conflict
/// (HTTP 409) from success, so the push loop can pull + re-resolve.
#[derive(Debug)]
pub enum PutOutcome {
    /// The write was accepted at the given version.
    Stored(PutObjectResponse),
    /// The server rejected the write as a stale version (409 Conflict).
    Conflict(String),
}

/// A thin authenticated HTTP client for the platform vault object store.
#[derive(Clone)]
pub struct VaultSyncTransport {
    http: Client,
    base_url: Url,
    bearer: String,
    /// OSS-edition per-user API key. When set, requests authenticate with
    /// `Authorization: ApiKey <key>` (single-user servers) instead of the
    /// platform JWT `Authorization: Bearer <jwt>`. Mutually exclusive with a
    /// non-empty `bearer` in practice; `authed` prefers the api-key when present.
    api_key: Option<String>,
    org_id: Option<String>,
}

// Manual `Debug` impl: `bearer` is a live platform JWT that grants access to
// the caller's vault objects — the very material `server_error` already
// scrubs from response bodies (see `REDACTED_RESPONSE_BODY`). A derived
// `Debug` would print it verbatim in `{:?}` output, so any caller that
// debug-formats a transport (a trace span field, an error chain rendering,
// a panic backtrace) would leak the bearer. Redact the bearer while leaving
// the non-secret transport-shape fields (base URL, tenant hint) visible.
impl std::fmt::Debug for VaultSyncTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultSyncTransport")
            .field("base_url", &self.base_url)
            .field("bearer", &"[REDACTED]")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("org_id", &self.org_id)
            .finish()
    }
}

impl VaultSyncTransport {
    /// Build a transport for `base_url` (e.g. `https://platform.example`)
    /// authenticating with the platform JWT `bearer` token.
    pub fn new(base_url: Url, bearer: impl Into<String>) -> Self {
        Self {
            // Trusts the CA the server's catalog entry names (`ca_cert_file`).
            http: ah_rest_client::trust::client_builder(base_url.as_str())
                .build()
                .unwrap_or_else(|_| Client::new()),
            base_url,
            bearer: bearer.into(),
            api_key: None,
            org_id: None,
        }
    }

    /// Build from a base-URL string.
    pub fn from_url(base_url: &str, bearer: impl Into<String>) -> Result<Self> {
        Ok(Self::new(Url::parse(base_url)?, bearer))
    }

    /// Build a transport that authenticates with an OSS-edition per-user API
    /// key (`Authorization: ApiKey <key>`), as a single-user `ah server`
    /// expects. No platform JWT / `ah login` session is required.
    pub fn from_url_api_key(base_url: &str, api_key: impl Into<String>) -> Result<Self> {
        let mut t = Self::new(Url::parse(base_url)?, String::new());
        t.api_key = Some(api_key.into());
        Ok(t)
    }

    /// Attach a tenant id (sent as `X-Tenant-Id`), matching multi-tenant scoping.
    pub fn with_tenant_id(mut self, org_id: impl Into<String>) -> Self {
        self.org_id = Some(org_id.into());
        self
    }

    /// Inject the bearer (+ optional tenant) headers onto a request builder.
    fn authed(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        // Prefer the OSS api-key scheme when present; otherwise the platform JWT.
        let rb = match &self.api_key {
            Some(key) => rb.header("authorization", format!("ApiKey {key}")),
            None => rb.bearer_auth(&self.bearer),
        };
        match &self.org_id {
            Some(t) => rb.header("x-tenant-id", t),
            None => rb,
        }
    }

    fn object_url(&self, object_id: &str) -> Result<Url> {
        ah_vault::validate_object_id(object_id)?;
        Ok(self.base_url.join(&format!("/api/v1/vault/objects/{object_id}"))?)
    }

    /// `PUT /api/v1/vault/objects/{id}` — store/replace an object. A 409 is
    /// surfaced as [`PutOutcome::Conflict`] (not an error) so the caller can
    /// pull + re-resolve; other non-success statuses are errors.
    pub async fn put_object(
        &self,
        object_id: &str,
        ciphertext_hex: String,
        version: i64,
        base_version: Option<i64>,
    ) -> Result<PutOutcome> {
        let url = self.object_url(object_id)?;
        let body = PutObjectRequest {
            ciphertext: ciphertext_hex,
            version,
            base_version,
        };
        let resp = self.authed(self.http.put(url)).json(&body).send().await?;
        let status = resp.status();
        if status == StatusCode::CONFLICT {
            return Ok(PutOutcome::Conflict(REDACTED_RESPONSE_BODY.to_string()));
        }
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(PutOutcome::Stored(resp.json::<PutObjectResponse>().await?))
    }

    /// `GET /api/v1/vault/objects/{id}` — fetch an object's ciphertext +
    /// version. A 404 yields `Ok(None)`.
    pub async fn get_object(&self, object_id: &str) -> Result<Option<GetObjectResponse>> {
        let url = self.object_url(object_id)?;
        let resp = self.authed(self.http.get(url)).send().await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(Some(resp.json::<GetObjectResponse>().await?))
    }

    /// `GET /api/v1/vault/objects` — list the caller's object ids + versions.
    pub async fn list_objects(&self) -> Result<ListObjectsResponse> {
        let url = self.base_url.join("/api/v1/vault/objects")?;
        let resp = self.authed(self.http.get(url)).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(resp.json::<ListObjectsResponse>().await?)
    }

    fn enrollment_url(&self, request_id: Option<&str>, grant: bool) -> Result<Url> {
        let path = match request_id {
            None => "/api/v1/vault/enrollments".to_string(),
            Some(id) => {
                // The id becomes a URL path segment: only the alphanumeric
                // device ids `ah-vault` generates are accepted.
                if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    return Err(SyncError::Malformed(format!(
                        "enrollment request id {id:?} is invalid"
                    )));
                }
                if grant {
                    format!("/api/v1/vault/enrollments/{id}/grant")
                } else {
                    format!("/api/v1/vault/enrollments/{id}")
                }
            }
        };
        Ok(self.base_url.join(&path)?)
    }

    /// `POST /api/v1/vault/enrollments` — post a joining device's enrollment
    /// request (Self-Hosted-Fleet M7, G2). The relay stores it verbatim.
    pub async fn post_enrollment_request(
        &self,
        request: &serde_json::Value,
    ) -> Result<EnrollmentEntry> {
        let url = self.enrollment_url(None, false)?;
        let resp = self
            .authed(self.http.post(url))
            .json(&serde_json::json!({ "request": request }))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(resp.json::<EnrollmentEntry>().await?)
    }

    /// `GET /api/v1/vault/enrollments` — the pending requests an enrolled
    /// device may approve.
    pub async fn list_enrollment_requests(&self) -> Result<Vec<EnrollmentEntry>> {
        let url = self.enrollment_url(None, false)?;
        let resp = self.authed(self.http.get(url)).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(resp.json::<ListEnrollmentsResponse>().await?.requests)
    }

    /// `GET /api/v1/vault/enrollments/{id}` — the request and, once approved,
    /// its grant. A 404 (never posted, expired or removed) yields `Ok(None)`.
    pub async fn get_enrollment(&self, request_id: &str) -> Result<Option<EnrollmentEntry>> {
        let url = self.enrollment_url(Some(request_id), false)?;
        let resp = self.authed(self.http.get(url)).send().await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(Some(resp.json::<EnrollmentEntry>().await?))
    }

    /// `PUT /api/v1/vault/enrollments/{id}/grant` — post the approver's grant.
    pub async fn put_enrollment_grant(
        &self,
        request_id: &str,
        grant: &serde_json::Value,
    ) -> Result<()> {
        let url = self.enrollment_url(Some(request_id), true)?;
        let resp = self
            .authed(self.http.put(url))
            .json(&serde_json::json!({ "grant": grant }))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(())
    }

    /// `DELETE /api/v1/vault/enrollments/{id}` — remove an entry (idempotent).
    pub async fn delete_enrollment(&self, request_id: &str) -> Result<()> {
        let url = self.enrollment_url(Some(request_id), false)?;
        let resp = self.authed(self.http.delete(url)).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(server_error(status, resp).await);
        }
        Ok(())
    }

    /// The configured base URL (used by the SSE subscriber).
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// The bearer token (used by the SSE subscriber).
    pub fn bearer(&self) -> &str {
        &self.bearer
    }

    /// The configured tenant id, if any (used by the SSE subscriber to send the
    /// same `X-Tenant-Id` header the object endpoints receive).
    pub fn org_id(&self) -> Option<&str> {
        self.org_id.as_deref()
    }
}

/// Turn a non-success response into a [`SyncError::Server`] without rendering
/// the server body, which can include echoed bearer tokens or credential fields.
async fn server_error(status: StatusCode, _resp: reqwest::Response) -> SyncError {
    SyncError::Server {
        status: status.as_u16(),
        body: REDACTED_RESPONSE_BODY.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::get,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::{net::TcpListener, task::JoinHandle};

    fn write_test_log(test_name: &str, message: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agent-harbor-ah-vault-sync-client-{test_name}-{}-{nonce}.log",
            std::process::id(),
        ));
        std::fs::write(&path, message).expect("write test log");
        path
    }

    async fn start_bad_object_server() -> (String, JoinHandle<()>) {
        async fn bad_list() -> impl IntoResponse {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "vault error: authorization=Bearer bearer-leaked access_token=sk-sync-leaked refresh_token=rt-sync-leaked",
            )
        }

        let app = Router::new().route("/api/v1/vault/objects", get(bad_list));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base_url, handle)
    }

    #[tokio::test]
    async fn server_errors_redact_response_bodies() {
        let (base_url, handle) = start_bad_object_server().await;
        let transport = VaultSyncTransport::from_url(&base_url, "bearer-leaked").unwrap();

        let err = transport.list_objects().await.expect_err("mock returns a server error");
        let rendered = err.to_string();

        handle.abort();
        let _ = handle.await;

        assert!(rendered.contains("vault-sync server error (status 500)"));
        assert!(rendered.contains(REDACTED_RESPONSE_BODY));
        assert!(!rendered.contains("bearer-leaked"));
        assert!(!rendered.contains("sk-sync-leaked"));
        assert!(!rendered.contains("rt-sync-leaked"));
    }

    async fn start_dot_segment_server() -> (String, Arc<AtomicBool>, JoinHandle<()>) {
        async fn escaped_endpoint(State(touched): State<Arc<AtomicBool>>) -> impl IntoResponse {
            touched.store(true, Ordering::SeqCst);
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "objectId": "..",
                    "version": 1,
                    "ciphertext": "00"
                })),
            )
        }

        let touched = Arc::new(AtomicBool::new(false));
        let app = Router::new()
            .route("/api/v1/vault/", get(escaped_endpoint))
            .with_state(touched.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base_url, touched, handle)
    }

    // Regression: `VaultSyncTransport` used to derive `Debug`, which
    // formatted the `bearer: String` field verbatim. Any caller that
    // debug-formatted a transport (a trace span, an error chain, a panic
    // rendering) therefore leaked the live platform JWT into log sinks —
    // the very kind of data `server_error` already scrubs from response
    // bodies. The manual `Debug` impl MUST redact the bearer while
    // preserving the non-secret transport shape (URL + tenant hint).
    #[tokio::test]
    async fn debug_redacts_bearer_token() {
        let attack_bearer =
            "eyJhbGciOiJIUzI1NiJ9.attack-vault-sync-bearer.should-not-leak-into-logs";
        let transport = VaultSyncTransport::from_url("https://vault.example.test", attack_bearer)
            .expect("build transport")
            .with_tenant_id("acme");

        for rendering in [format!("{transport:?}"), format!("{transport:#?}")] {
            assert!(
                !rendering.contains(attack_bearer),
                "VaultSyncTransport Debug leaked bearer: {rendering}"
            );
            assert!(
                rendering.contains("[REDACTED]"),
                "VaultSyncTransport Debug must carry a redaction marker: {rendering}"
            );
            // Non-secret shape stays visible so operator diagnostics still work.
            assert!(
                rendering.contains("vault.example.test"),
                "base URL must remain visible for diagnostics: {rendering}"
            );
            assert!(
                rendering.contains("acme"),
                "tenant hint must remain visible: {rendering}"
            );
        }

        // Behaviour unchanged: bearer accessor still returns the raw token.
        assert_eq!(transport.bearer(), attack_bearer);
    }

    #[tokio::test]
    async fn dot_segment_object_id_is_rejected_before_url_join() {
        let log_path = write_test_log(
            "dot_segment_object_id_is_rejected_before_url_join",
            "Testing vault-sync dot-segment object id rejection\n",
        );
        let (base_url, touched, handle) = start_dot_segment_server().await;
        let transport = VaultSyncTransport::from_url(&base_url, "bearer").unwrap();

        let err = transport
            .get_object("..")
            .await
            .expect_err("dot-segment object ids must be rejected before issuing a request");
        let rendered = err.to_string();

        handle.abort();
        let _ = handle.await;

        assert!(
            !touched.load(Ordering::SeqCst),
            "dot-segment object id must not be normalized into an adjacent endpoint request"
        );
        assert!(rendered.contains("object id"));
        std::fs::write(&log_path, "Vault-sync dot-segment rejection completed\n")
            .expect("write test log");
    }
}
