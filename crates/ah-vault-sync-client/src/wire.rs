// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire shapes for the platform vault object store, mirroring the committed
//! Pass A handlers in `platform/crates/ah-vault-sync/src/object_handlers.rs`.
//!
//! The endpoints are mounted under `/api/v1/vault/`:
//!
//! - `PUT  /api/v1/vault/objects/{id}` — store/replace an opaque object,
//!   enforcing optimistic concurrency on `version`.
//! - `GET  /api/v1/vault/objects/{id}` — fetch the object's ciphertext +
//!   version.
//! - `GET  /api/v1/vault/objects`      — list the caller's object ids +
//!   versions (no ciphertext).
//!
//! All bodies are camelCase JSON; the `ciphertext` field is opaque hex the
//! server never decrypts.

use serde::{Deserialize, Serialize};

/// Request body for `PUT /api/v1/vault/objects/{id}`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PutObjectRequest {
    /// The sealed object, hex-encoded. Opaque ciphertext — never decrypted.
    pub ciphertext: String,
    /// The version this write establishes (monotonic; starts at 1).
    pub version: i64,
    /// The version the client believes is currently stored (compare-and-set).
    /// Omitted on a first write (the server treats absence as 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_version: Option<i64>,
}

/// Success body for `PUT /api/v1/vault/objects/{id}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutObjectResponse {
    /// Echo of the object id stored.
    pub object_id: String,
    /// The version now stored.
    pub version: i64,
}

/// Body for `GET /api/v1/vault/objects/{id}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetObjectResponse {
    /// The object id.
    pub object_id: String,
    /// The current stored version.
    pub version: i64,
    /// The opaque ciphertext, returned verbatim (hex).
    pub ciphertext: String,
}

/// A single object's metadata from `GET /api/v1/vault/objects`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummary {
    /// The object id.
    pub object_id: String,
    /// The current stored version.
    pub version: i64,
}

/// Body for `GET /api/v1/vault/objects`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListObjectsResponse {
    /// The caller's objects (ids + versions only).
    pub objects: Vec<ObjectSummary>,
}

/// One device-enrollment entry on the blind relay (`/api/v1/vault/enrollments`,
/// Self-Hosted-Fleet M7). `request` and `grant` are opaque to the relay and to
/// this crate: they are the `ah-vault` `EnrollmentRequest` and
/// `EnrollmentGrant` documents, parsed by the caller.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollmentEntry {
    /// The request id (the joining device's id).
    pub request_id: String,
    /// The joiner's enrollment request, verbatim.
    pub request: serde_json::Value,
    /// The approver's grant, verbatim, once approved.
    #[serde(default)]
    pub grant: Option<serde_json::Value>,
    /// When the request was posted (Unix milliseconds).
    pub created_at_ms: i64,
}

/// Body for `GET /api/v1/vault/enrollments`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListEnrollmentsResponse {
    /// The pending (not yet approved) requests, oldest first.
    pub requests: Vec<EnrollmentEntry>,
}
