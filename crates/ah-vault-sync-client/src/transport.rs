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
use crate::wire::{GetObjectResponse, ListObjectsResponse, PutObjectRequest, PutObjectResponse};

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
#[derive(Debug, Clone)]
pub struct VaultSyncTransport {
    http: Client,
    base_url: Url,
    bearer: String,
    tenant_id: Option<String>,
}

impl VaultSyncTransport {
    /// Build a transport for `base_url` (e.g. `https://platform.example`)
    /// authenticating with the platform JWT `bearer` token.
    pub fn new(base_url: Url, bearer: impl Into<String>) -> Self {
        Self {
            http: Client::new(),
            base_url,
            bearer: bearer.into(),
            tenant_id: None,
        }
    }

    /// Build from a base-URL string.
    pub fn from_url(base_url: &str, bearer: impl Into<String>) -> Result<Self> {
        Ok(Self::new(Url::parse(base_url)?, bearer))
    }

    /// Attach a tenant id (sent as `X-Tenant-Id`), matching multi-tenant scoping.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }

    /// Inject the bearer (+ optional tenant) headers onto a request builder.
    fn authed(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let rb = rb.bearer_auth(&self.bearer);
        match &self.tenant_id {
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
            let detail = resp.text().await.unwrap_or_default();
            return Ok(PutOutcome::Conflict(detail));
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
    pub fn tenant_id(&self) -> Option<&str> {
        self.tenant_id.as_deref()
    }
}

/// Turn a non-success response into a [`SyncError::Server`] with a best-effort
/// body for diagnostics.
async fn server_error(status: StatusCode, resp: reqwest::Response) -> SyncError {
    let body = resp.text().await.unwrap_or_default();
    SyncError::Server {
        status: status.as_u16(),
        body,
    }
}
