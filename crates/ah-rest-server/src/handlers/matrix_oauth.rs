// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix-Channel M2: per-homeserver install + revoke REST handlers.
//!
//! Endpoints:
//!
//! - `POST /api/v1/chat/matrix/install` — admin POSTs the homeserver
//!   URL + the bot account's localpart + password.  AH validates the
//!   credentials by calling
//!   `POST <homeserver_url>/_matrix/client/v3/login` (m.login.password),
//!   extracts the returned `(user_id, access_token, device_id)`,
//!   envelope-encrypts the access token under the tenant's DEK, and
//!   persists a `chat_org_installs` row with
//!   `channel_type = "matrix"`, `platform_org_id = <bot_mxid>`, and
//!   `platform_base_url = <homeserver_url>`.  On a 401/403 from the
//!   homeserver the response is 400 with `"Matrix login failed: ..."`.
//!
//! - `DELETE /api/v1/chat/matrix/install/{id}` — mark the install
//!   revoked + call `/logout` to invalidate the stored access token.
//!   M2 supervisor integration: when a running
//!   [`crate::matrix_inbound::MatrixSyncSupervisor`] has a worker for
//!   this install id, signal it to shut down so the access-token
//!   invalidation doesn't trigger a flood of `M_UNKNOWN_TOKEN` retries.
//!
//! - **M3 appservice scaffolding**:
//!   - `POST /api/v1/chat/matrix/install/appservice` — admin POSTs the
//!     pre-registered appservice token + namespace prefix.  AH
//!     persists a `chat_org_installs` row with
//!     `install_metadata.mode = "appservice"` so the supervisor's
//!     `spawn_for_install` selects the appservice path (no /sync) and
//!     subsequent transactions land on the handler below.
//!   - `PUT /_matrix/app/v1/transactions/:txn_id` — the homeserver
//!     POSTs the appservice transaction.  The handler validates the
//!     bearer access_token against any active appservice install's
//!     namespace, parses the events identically to the /sync path,
//!     and forwards each one to the per-install dispatcher.  M3
//!     ships the scaffolding (registration + token validation + parser
//!     wiring); the full per-tenant virtual-user surface is M4+.

use crate::error::ServerError;
use crate::matrix_inbound::{
    MATRIX_APPSERVICE_MODE, MATRIX_APPSERVICE_NAMESPACE_FIELD, MATRIX_APPSERVICE_TOKEN_FIELD,
    MATRIX_MODE_FIELD, install_to_org,
};
use crate::state::AppState;
use ah_bot_manager::adapters::matrix::events::parse_message_event;
use ah_bot_manager::{
    CreateChannelParams, CreateOrgInstallParams, MATRIX_CHANNEL_TYPE, MatrixApiClient, MatrixError,
    OrgInstall, RealMatrixApiClient,
};
use ah_local_db::TenantContext;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::sync::Arc;

/// Request body for `POST /api/v1/chat/matrix/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    /// UUID of the tenant the install is being created under.
    pub org_id: String,
    /// Homeserver base URL (`https://matrix.org`,
    /// `https://chat.example.com`, `http://127.0.0.1:<port>` in tests).
    /// Stored on the install row as `platform_base_url` and consumed by
    /// [`RealMatrixApiClient`] at call time.
    pub homeserver_url: String,
    /// Bot account localpart (e.g. `ahbot` for `@ahbot:matrix.org`).
    pub bot_localpart: String,
    /// Bot account password.  Used only at install-validate time to
    /// obtain the access token; NEVER persisted.
    pub bot_password: String,
}

/// Response from a successful install.
#[derive(Debug, Clone, Serialize)]
pub struct InstallResponse {
    /// The newly-created `chat_org_installs` row id.
    pub install_id: i64,
    /// The bot's full mxid (`@ahbot:matrix.org`) as reported by the
    /// homeserver.
    pub bot_mxid: String,
    /// RFC 3339 timestamp at which the credentials were validated.
    pub validated_at: String,
}

/// `POST /api/v1/chat/matrix/install`.
pub async fn install(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Json(req): Json<InstallRequest>,
) -> Result<Json<InstallResponse>, ServerError> {
    // 1. Validate request shape.
    if req.org_id.trim().is_empty() {
        return Err(ServerError::BadRequest("org_id is required".to_string()));
    }
    // `org_id` arrives in an attacker-controlled request body and decides
    // *both* which tenant's data key encrypts the credentials below and
    // which tenant owns the resulting `chat_org_installs` row. Authorize it
    // against the tenant the middleware resolved from the caller's
    // credential. This happens before the upstream validation probe on
    // purpose: an unauthorized caller must not be able to use this endpoint
    // as a credential-checking oracle or as an outbound-connection
    // primitive either.
    let org_id = super::chat_install_access::require_org_access(&tenant, &req.org_id)?;
    if req.homeserver_url.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "homeserver_url is required".to_string(),
        ));
    }
    if req.bot_localpart.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "bot_localpart is required".to_string(),
        ));
    }
    if req.bot_password.is_empty() {
        return Err(ServerError::BadRequest(
            "bot_password is required".to_string(),
        ));
    }

    let homeserver_url = req.homeserver_url.trim_end_matches('/').to_string();

    // 2. Validate the credentials by calling `/_matrix/client/v3/login`
    //    with m.login.password.  Build a probe `OrgInstall` so the
    //    [`MatrixApiClient::login`] contract receives the per-call base
    //    URL via `extra["platform_base_url"]`.
    let mut probe_extra = HashMap::new();
    probe_extra.insert(
        "platform_base_url".to_string(),
        JsonValue::String(homeserver_url.clone()),
    );
    let probe_install = OrgInstall {
        id: "install-probe".to_string(),
        channel_type: MATRIX_CHANNEL_TYPE.to_string(),
        bot_handle: req.bot_localpart.clone(),
        org_id: req.org_id.clone(),
        extra: probe_extra,
    };

    let api_client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    let login_resp =
        match api_client.login(&probe_install, &req.bot_localpart, &req.bot_password).await {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(
                    homeserver_url = %homeserver_url,
                    error = %err,
                    "matrix_install: login failed"
                );
                return Err(matrix_validation_error(err));
            }
        };

    let bot_mxid = login_resp.user_id.clone();
    let access_token = login_resp.access_token.clone();
    let device_id = login_resp.device_id.clone();

    if bot_mxid.is_empty() || access_token.is_empty() {
        return Err(ServerError::BadRequest(
            "Matrix login failed: homeserver response missing user_id or access_token".to_string(),
        ));
    }

    // 3. Envelope-encrypt the access token under the tenant's DEK.
    let tenant_ctx = TenantContext::new(org_id);

    let access_token_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, access_token.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt access_token: {e}")))?;

    // 4. Create the tombstone channels row.
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: MATRIX_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("matrix-install-placeholder".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .map_err(|e| ServerError::Internal(format!("channel_store.create: {e}")))?;

    // 5. Persist the install row.  The plaintext access token is kept
    //    in `access_token_enc` so the existing M1 `install_to_org`
    //    helper still resolves it as the bearer token at call time;
    //    the envelope-encrypted ciphertext pair lives in
    //    `install_metadata` for production callers to swap to
    //    decrypt-on-read.
    let metadata = serde_json::json!({
        "bot_mxid": bot_mxid,
        "bot_localpart": req.bot_localpart,
        "device_id": device_id,
        "access_token_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&access_token_wrapped.nonce),
        "access_token_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&access_token_wrapped.ciphertext),
    });

    let install_row = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: MATRIX_CHANNEL_TYPE.to_string(),
            // The bot mxid is the natural per-homeserver-install key.
            platform_org_id: bot_mxid.clone(),
            platform_base_url: Some(homeserver_url.clone()),
            access_token_enc: access_token.as_bytes().to_vec(),
            // Store the canonical, authorized tenant id rather than the raw
            // body string, so the row is one `require_install` can match.
            org_id: tenant_ctx.org_id().as_str().to_string(),
            installed_by_ah_user_id: req.org_id.clone(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    // 6. If a Matrix supervisor is running and a dispatcher is wired,
    //    spawn a worker for the newly-inserted install so the inbound
    //    /sync long-poll begins immediately.  Skipped when the boot
    //    path did not wire a dispatcher (M2 tests inject the
    //    dispatcher BEFORE booting the server, so the supervisor is
    //    always present in those flows).
    if let Some(supervisor) = state.matrix_sync_worker.as_ref() {
        supervisor.spawn_for_install(install_row.clone()).await;
    }

    let validated_at = chrono::Utc::now().to_rfc3339();
    Ok(Json(InstallResponse {
        install_id: install_row.id,
        bot_mxid,
        validated_at,
    }))
}

/// `DELETE /api/v1/chat/matrix/install/{id}`.  Marks the row revoked
/// and calls `/logout` to invalidate the stored access token.  When a
/// running supervisor has a worker for this install, signals it to
/// shut down.
pub async fn revoke(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    let install =
        super::chat_install_access::require_install(&state, &tenant, "matrix", id).await?;

    // Build a probe OrgInstall so RealMatrixApiClient can read the
    // base URL + access token from `extra`.
    let mut extra = HashMap::new();
    if let Some(base) = install.platform_base_url.as_deref() {
        extra.insert(
            "platform_base_url".to_string(),
            JsonValue::String(base.to_string()),
        );
    }
    let token = String::from_utf8(install.access_token_enc.clone()).unwrap_or_default();
    if !token.is_empty() {
        extra.insert("access_token".to_string(), JsonValue::String(token.clone()));
    }
    let probe = OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: install.platform_org_id.clone(),
        org_id: install.org_id.clone(),
        extra,
    };
    // Direct HTTP /logout — the trait doesn't carry a /logout
    // method.  Best-effort: log + ignore failures.
    if let (Some(base_url), false) = (install.platform_base_url.as_deref(), token.is_empty()) {
        let base = base_url.trim_end_matches('/');
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).build();
        if let Ok(http) = http {
            let url = format!("{base}/_matrix/client/v3/logout");
            let _ = http.post(url).bearer_auth(&token).json(&serde_json::json!({})).send().await;
        }
    }
    // Silence the unused-probe warning when /logout isn't sent.
    let _ = probe;

    state
        .chat_org_installs
        .revoke_in_org(tenant.org_id().as_str(), id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.revoke_in_org: {e}")))?;

    if let Some(supervisor) = state.matrix_sync_worker.as_ref() {
        supervisor.stop_install(id).await;
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Translate a [`MatrixError`] from the validation probe into a
/// user-facing `400 Bad Request` carrying the canonical
/// `"Matrix login failed: ..."` diagnostic.
fn matrix_validation_error(err: MatrixError) -> ServerError {
    let detail = match err {
        MatrixError::Api { errcode, error } => match errcode {
            Some(c) => format!("{c}: {error}"),
            None => error,
        },
        MatrixError::Http(detail) => detail,
        MatrixError::Invalid(detail) => detail,
    };
    ServerError::BadRequest(format!("Matrix login failed: {detail}"))
}

// ---------------------------------------------------------------------------
// M3 — appservice scaffolding
// ---------------------------------------------------------------------------

/// Request body for `POST /api/v1/chat/matrix/install/appservice`.
///
/// The tenant has pre-registered an appservice with their homeserver
/// (typically by editing the homeserver's `appservices/<id>.yaml`
/// config + restarting it).  AH receives:
///
/// - `appservice_id`: the appservice's `id` field (used as
///   `platform_org_id`).
/// - `appservice_token`: the `as_token` from the registration file —
///   sent by the homeserver on every appservice transaction; AH
///   validates it before dispatching.
/// - `namespace_user_prefix`: the `users[*].regex` prefix the
///   appservice claims (e.g. `@_ah_` for matching `@_ah_*:matrix.org`).
///   AH owns this namespace — only mxids matching it can be created by
///   the bot autonomously.
#[derive(Debug, Clone, Deserialize)]
pub struct AppserviceInstallRequest {
    /// UUID of the tenant the install is being created under.
    pub org_id: String,
    /// Homeserver base URL.  Same shape as the client-mode install.
    pub homeserver_url: String,
    /// Appservice identifier.  Matches the registration file's `id`.
    pub appservice_id: String,
    /// `as_token` shared secret used to authenticate incoming
    /// transactions.  Stored envelope-encrypted under the tenant DEK.
    pub appservice_token: String,
    /// Namespace user prefix the appservice has claimed.
    pub namespace_user_prefix: String,
    /// Optional `hs_token` used by AH to authenticate OUTBOUND requests
    /// to the homeserver as the appservice.  Stored alongside
    /// `appservice_token` in `install_metadata`.
    #[serde(default)]
    pub hs_token: Option<String>,
}

/// Response from a successful appservice install.
#[derive(Debug, Clone, Serialize)]
pub struct AppserviceInstallResponse {
    /// The newly-created `chat_org_installs` row id.
    pub install_id: i64,
    /// Echoes the appservice ID.  Used by tenants as a sanity check.
    pub appservice_id: String,
    /// Echoes the namespace prefix AH acknowledges ownership of.
    pub namespace_user_prefix: String,
    /// RFC 3339 timestamp at which the appservice was registered.
    pub installed_at: String,
}

/// `POST /api/v1/chat/matrix/install/appservice`.  M3 scaffolding: the
/// handler validates the request shape + persists the install row but
/// does NOT verify the registration against the homeserver itself —
/// the homeserver-side registration is operator-managed (`appservices`
/// section of the homeserver config).  The acknowledgement is purely
/// AH-side; subsequent transactions sent by the homeserver are
/// validated against the row's stored `appservice_token` at the
/// transactions endpoint below.
pub async fn install_appservice(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Json(req): Json<AppserviceInstallRequest>,
) -> Result<Json<AppserviceInstallResponse>, ServerError> {
    if req.org_id.trim().is_empty() {
        return Err(ServerError::BadRequest("org_id is required".to_string()));
    }
    // `org_id` arrives in an attacker-controlled request body and decides
    // *both* which tenant's data key encrypts the appservice token below and
    // which tenant owns the resulting `chat_org_installs` row. Authorize it
    // against the tenant the middleware resolved from the caller's
    // credential, before anything is encrypted or persisted. The appservice
    // token is what the transactions endpoint later authenticates inbound
    // homeserver traffic against, so writing one under a foreign tenant
    // would let the caller inject events into that tenant.
    let org_id = super::chat_install_access::require_org_access(&tenant, &req.org_id)?;
    if req.homeserver_url.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "homeserver_url is required".to_string(),
        ));
    }
    if req.appservice_id.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "appservice_id is required".to_string(),
        ));
    }
    if req.appservice_token.is_empty() {
        return Err(ServerError::BadRequest(
            "appservice_token is required".to_string(),
        ));
    }
    if req.namespace_user_prefix.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "namespace_user_prefix is required".to_string(),
        ));
    }
    if !req.namespace_user_prefix.starts_with('@') {
        return Err(ServerError::BadRequest(
            "namespace_user_prefix must start with '@' (e.g. '@_ah_')".to_string(),
        ));
    }

    let homeserver_url = req.homeserver_url.trim_end_matches('/').to_string();

    // Envelope-encrypt the appservice token under the tenant's DEK.
    let tenant_ctx = TenantContext::new(org_id);

    let token_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.appservice_token.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt appservice_token: {e}")))?;

    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: MATRIX_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("matrix-appservice-placeholder".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .map_err(|e| ServerError::Internal(format!("channel_store.create: {e}")))?;

    let metadata = serde_json::json!({
        MATRIX_MODE_FIELD: MATRIX_APPSERVICE_MODE,
        "appservice_id": req.appservice_id,
        MATRIX_APPSERVICE_NAMESPACE_FIELD: req.namespace_user_prefix,
        MATRIX_APPSERVICE_TOKEN_FIELD: req.appservice_token,
        "appservice_token_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&token_wrapped.nonce),
        "appservice_token_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&token_wrapped.ciphertext),
        "hs_token": req.hs_token.clone().unwrap_or_default(),
    });

    // The appservice access token doubles as the row's
    // `access_token_enc` for symmetry with client-mode installs —
    // outbound HTTP needs SOME bearer; the `as_token` works for
    // appservice-scoped requests.
    let install_row = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: MATRIX_CHANNEL_TYPE.to_string(),
            platform_org_id: req.appservice_id.clone(),
            platform_base_url: Some(homeserver_url.clone()),
            access_token_enc: req.appservice_token.as_bytes().to_vec(),
            // Store the canonical, authorized tenant id rather than the raw
            // body string, so the row is one `require_install` can match.
            org_id: tenant_ctx.org_id().as_str().to_string(),
            installed_by_ah_user_id: req.org_id.clone(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    if let Some(supervisor) = state.matrix_sync_worker.as_ref() {
        supervisor.spawn_for_install(install_row.clone()).await;
    }

    let installed_at = chrono::Utc::now().to_rfc3339();
    Ok(Json(AppserviceInstallResponse {
        install_id: install_row.id,
        appservice_id: req.appservice_id,
        namespace_user_prefix: req.namespace_user_prefix,
        installed_at,
    }))
}

/// Body of an appservice transaction (`PUT
/// /_matrix/app/v1/transactions/:txn_id`).  The homeserver POSTs a
/// batch of events the appservice is responsible for; AH parses each
/// `m.room.message` event and dispatches via the per-install
/// dispatcher.
#[derive(Debug, Clone, Deserialize)]
pub struct AppserviceTransactionBody {
    /// Array of raw events.  Each event is the same shape as a /sync
    /// timeline event (so we can reuse `parse_message_event`).
    #[serde(default)]
    pub events: Vec<JsonValue>,
}

/// Response from a successful appservice transaction acknowledgement.
#[derive(Debug, Clone, Serialize)]
pub struct AppserviceTransactionResponse {
    /// Echoes the number of events the handler accepted (for tests +
    /// ops dashboards).  Production homeservers ignore the body.
    pub accepted: usize,
}

/// `PUT /_matrix/app/v1/transactions/:txn_id`.  Validates the bearer
/// token against active appservice installs, parses each event via
/// the same `parse_message_event` helper the /sync path uses, and
/// dispatches.  Returns 401 on a token mismatch and 200 on success.
///
/// The transaction id (`txn_id`) is currently logged but not stored —
/// the homeserver retries with the same id on a non-2xx response;
/// M3's scaffolding doesn't carry a per-tenant txn dedupe set yet
/// (M4 will).  Tests assert event delivery, not retry semantics.
pub async fn appservice_transaction(
    State(state): State<AppState>,
    Path(txn_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<AppserviceTransactionBody>,
) -> Result<Json<AppserviceTransactionResponse>, ServerError> {
    // 1. Extract the bearer token from `Authorization: Bearer <token>`
    //    OR the legacy `?access_token=<token>` query param fallback
    //    (some older homeservers send the token that way).  M3 only
    //    parses the Authorization header — tests use it exclusively.
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string)
        .ok_or_else(|| ServerError::Auth("missing Authorization: Bearer header".to_string()))?;

    // 2. Look up the appservice install whose stored token matches the
    //    incoming bearer.  M3 scans every active matrix install; M4
    //    will key the lookup off a token-hash index.
    let installs = state
        .chat_org_installs
        .list_active_by_channel_type(MATRIX_CHANNEL_TYPE)
        .await
        .map_err(|e| ServerError::Internal(format!("list installs: {e}")))?;
    let install = installs.into_iter().find(|i| {
        let md = i.metadata_json();
        let mode = md.get(MATRIX_MODE_FIELD).and_then(|v| v.as_str()).unwrap_or("client");
        if mode != MATRIX_APPSERVICE_MODE {
            return false;
        }
        md.get(MATRIX_APPSERVICE_TOKEN_FIELD)
            .and_then(|v| v.as_str())
            .map(|t| t == bearer)
            .unwrap_or(false)
    });
    let Some(install) = install else {
        tracing::warn!(
            txn_id = %txn_id,
            "matrix appservice: bearer token did not match any active appservice install"
        );
        return Err(ServerError::Auth(
            "appservice token did not match a known install".to_string(),
        ));
    };

    tracing::info!(
        txn_id = %txn_id,
        install_id = install.id,
        event_count = body.events.len(),
        "matrix appservice: transaction received"
    );

    // 3. Parse + dispatch.  Each event carries its own `room_id` at
    //    the top level (NOT nested under `rooms.join.<id>.timeline`
    //    like the /sync shape) — pull that out before parsing.
    let mut accepted = 0usize;
    let (dispatcher, resolver) = match (
        state.matrix_dispatcher.clone(),
        state.matrix_api_per_row.clone(),
    ) {
        (Some(d), Some(r)) => (d, r),
        _ => {
            // No dispatcher wired — the homeserver still gets a 200
            // so it doesn't retry; the events are simply dropped.
            // Operators see the count in the access log.
            tracing::warn!(
                txn_id = %txn_id,
                install_id = install.id,
                "matrix appservice: no dispatcher wired; events dropped"
            );
            return Ok(Json(AppserviceTransactionResponse { accepted: 0 }));
        }
    };

    let client = resolver.resolve(&install);
    for raw in &body.events {
        let room_id = raw.get("room_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if room_id.is_empty() {
            continue;
        }
        let Some(parsed) = parse_message_event(&room_id, raw) else {
            continue;
        };
        if let Err(e) = dispatcher.dispatch(install.clone(), parsed, client.clone()).await {
            tracing::warn!(
                install_id = install.id,
                error = %e,
                "matrix appservice: dispatcher returned error"
            );
            continue;
        }
        accepted += 1;
    }
    // Silence the unused-import warning for `install_to_org` — the
    // appservice handler doesn't need it yet, but the import is
    // kept so M4's per-tenant virtual-user surface lands without
    // re-stitching the import list.
    let _ = install_to_org;
    Ok(Json(AppserviceTransactionResponse { accepted }))
}
