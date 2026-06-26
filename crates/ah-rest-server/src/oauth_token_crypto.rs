// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Envelope-encryption helpers for OAuth tokens stored in
//! `chat_org_installs.install_metadata`.
//!
//! The GitLab and Linear OAuth install flows previously persisted their
//! `oauth_access_token` / `oauth_refresh_token` (and, for GitLab, the
//! OAuth-app `oauth_client_secret`) as **plaintext** JSON in
//! `install_metadata`.  A read of the DB row therefore leaked live
//! platform credentials (and, for GitLab, the client secret needed to
//! forge tokens).
//!
//! This module mirrors the Slack adapter's token storage exactly: each
//! sensitive value is wrapped under the per-tenant DEK
//! (via [`ah_bot_manager::TenantDataKeyManager::encrypt_for_tenant`])
//! and stored as a pair of base64 fields —
//! `"<field>_enc_nonce"` / `"<field>_enc_ciphertext"` — replacing the
//! plaintext `"<field>"` entry.  The HMAC signing/webhook-routing
//! secrets are intentionally left readable: the inbound webhook handler
//! must read them to verify deliveries.
//!
//! Decryption happens at point-of-use ([`decrypt_metadata_tokens`]),
//! which re-populates the plaintext field names the existing
//! `install_to_org` helpers already read from `extra`, so the rest of
//! the dispatch path is unchanged.
//!
//! ## Back-compat
//!
//! Test fixtures (and the M1 smoke paths) inject plaintext token fields
//! directly.  [`decrypt_metadata_tokens`] therefore only overwrites a
//! field when the encrypted pair is present; a row that still carries a
//! plaintext field with no `*_enc_*` companion is passed through
//! untouched.  This keeps the existing dispatcher tests green while
//! production rows written by the OAuth callbacks carry ciphertext only.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::WrappedSecret;
use ah_local_db::TenantContext;
use base64::Engine;

/// Field names (without the `_enc_*` suffix) that hold sensitive OAuth
/// secrets in `install_metadata`.  Anything listed here is wrapped on
/// write and unwrapped on read.
pub const ENCRYPTED_TOKEN_FIELDS: &[&str] = &[
    "oauth_access_token",
    "oauth_refresh_token",
    "oauth_client_secret",
    "access_token",
    "refresh_token",
    "group_access_token",
];

fn nonce_key(field: &str) -> String {
    format!("{field}_enc_nonce")
}

fn ciphertext_key(field: &str) -> String {
    format!("{field}_enc_ciphertext")
}

/// Encrypt `plaintext` under `tenant`'s DEK and write the resulting
/// `<field>_enc_nonce` / `<field>_enc_ciphertext` base64 fields into
/// `map`, removing any plaintext `<field>` entry.  Empty values are
/// skipped (and the plaintext key, if any, is removed) so we never
/// store an encrypted empty string.
pub async fn encrypt_token_field(
    state: &AppState,
    tenant: &TenantContext,
    map: &mut serde_json::Map<String, serde_json::Value>,
    field: &str,
    plaintext: &str,
) -> Result<(), ServerError> {
    // Never leave a plaintext copy behind.
    map.remove(field);
    if plaintext.is_empty() {
        map.remove(&nonce_key(field));
        map.remove(&ciphertext_key(field));
        return Ok(());
    }
    let wrapped = state
        .data_key_manager
        .encrypt_for_tenant(tenant, plaintext.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt_for_tenant({field}): {e}")))?;
    let b64 = base64::engine::general_purpose::STANDARD;
    map.insert(
        nonce_key(field),
        serde_json::Value::String(b64.encode(&wrapped.nonce)),
    );
    map.insert(
        ciphertext_key(field),
        serde_json::Value::String(b64.encode(&wrapped.ciphertext)),
    );
    Ok(())
}

/// Encode a [`WrappedSecret`] as the same length-prefixed
/// `[nonce_len:1][nonce][ciphertext...]` blob the Slack handler writes
/// to `access_token_enc`.
pub fn encode_wrapped(w: &WrappedSecret) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + w.nonce.len() + w.ciphertext.len());
    out.push(w.nonce.len() as u8);
    out.extend_from_slice(&w.nonce);
    out.extend_from_slice(&w.ciphertext);
    out
}

/// Encrypt `plaintext` under `tenant`'s DEK and return the length-
/// prefixed blob suitable for the `access_token_enc` column.
pub async fn encrypt_access_token_enc(
    state: &AppState,
    tenant: &TenantContext,
    plaintext: &str,
) -> Result<Vec<u8>, ServerError> {
    let wrapped = state
        .data_key_manager
        .encrypt_for_tenant(tenant, plaintext.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt_for_tenant(access_token_enc): {e}")))?;
    Ok(encode_wrapped(&wrapped))
}

/// Return a copy of `metadata` with every encrypted token field
/// (`<field>_enc_*`) decrypted under `tenant`'s DEK and re-inserted
/// under its plaintext `<field>` name so the existing `install_to_org`
/// helpers resolve it from `extra`.
///
/// Fields without an `*_enc_*` companion are left as-is (back-compat
/// with plaintext test fixtures).  A wrapper that fails to decrypt is
/// skipped with a warning rather than failing the whole dispatch — the
/// caller surfaces a missing-token error downstream if the token was
/// actually required.
pub async fn decrypt_metadata_tokens(
    state: &AppState,
    tenant: &TenantContext,
    metadata: &serde_json::Value,
) -> serde_json::Value {
    let mut map = match metadata {
        serde_json::Value::Object(m) => m.clone(),
        other => return other.clone(),
    };
    let b64 = base64::engine::general_purpose::STANDARD;
    for field in ENCRYPTED_TOKEN_FIELDS {
        let (Some(nonce_b64), Some(ct_b64)) = (
            map.get(&nonce_key(field)).and_then(|v| v.as_str()).map(str::to_string),
            map.get(&ciphertext_key(field)).and_then(|v| v.as_str()).map(str::to_string),
        ) else {
            continue;
        };
        let (Ok(nonce), Ok(ciphertext)) = (b64.decode(&nonce_b64), b64.decode(&ct_b64)) else {
            tracing::warn!(
                field,
                "decrypt_metadata_tokens: base64 decode failed; skipping"
            );
            continue;
        };
        let wrapped = WrappedSecret { nonce, ciphertext };
        match state.data_key_manager.decrypt_for_tenant(tenant, &wrapped).await {
            Ok(plain) => match String::from_utf8(plain) {
                Ok(s) => {
                    map.insert((*field).to_string(), serde_json::Value::String(s));
                }
                Err(_) => {
                    tracing::warn!(field, "decrypt_metadata_tokens: token not valid UTF-8");
                }
            },
            Err(e) => {
                tracing::warn!(field, error = %e, "decrypt_metadata_tokens: decrypt failed");
            }
        }
    }
    serde_json::Value::Object(map)
}
