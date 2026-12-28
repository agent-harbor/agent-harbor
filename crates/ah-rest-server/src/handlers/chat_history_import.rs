// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's chat-history ingestion route (HSS6):
//! `POST /api/v1/chat-history/import[?dry_run=true]`.
//!
//! A device of the history vault sends its chats to its hub as one sealed
//! `AHH1` bundle of format version 2 per request; the hub, a device of the
//! same vault (HSS-AREQ10), opens it with the vault's identity keys and
//! imports it by the rules of `ah chat-history import`, so each chat is
//! indexed and searchable on the hub when the response returns. The design is
//! `specs/Hub-Synced-Session-Search.md` § "On-demand chat sync and
//! browser-automation chats (HSS6)", "The ingestion route" and "What the hub
//! can and cannot see"; the bundle and its import are
//! `specs/Encrypted-Chat-History-Database.md` § "Moving history between
//! devices" (`ah_local_db::chat_history::bundle`).
//!
//! ```text
//! POST /api/v1/chat-history/import[?dry_run=true]
//! Content-Type: application/vnd.agent-harbor.ahh
//! X-AH-Device-Id: <the sending device's id>
//! Body: one AHH1 bundle, format version 2, at most 80 MiB
//! ```
//!
//! # The order of checks
//!
//! The first failure is answered:
//!
//! 1. the deployment: a multi-tenant server answers `501 not-served` before
//!    it reads the body or the credential
//!    ([`crate::data_auth::authorize_chat_history_import`], the outermost
//!    authentication layer; the handler checks again);
//! 2. the credential: the owner's REST credential (the API key
//!    `ah session import --upload` presents, validated by the tenant
//!    middleware) or an enrollment token with the `chat_history_import`
//!    scope (`crate::recording_upload_auth`), which admits this route and no
//!    other; a session capability token, a UI credential and an SDK token
//!    are refused `403`, no credential `401`
//!    ([`crate::data_auth::authorize_chat_history_import`]); then the request
//!    limit, per credential, in buckets of its own
//!    ([`crate::middleware::session_import_rate_limit`],
//!    `SessionImportRoute::ChatImport`);
//! 3. here: the media type (`415 unsupported-media-type`, before any byte is
//!    read; [`check_media_type`]), the size (`413 too-large`, from
//!    `Content-Length` before any byte is read, else as the body grows past
//!    [`MAX_CHAT_IMPORT_BODY_BYTES`]), then the bundle's structure;
//! 4. the hub's vault (`503 no-vault` without one): its public keys are
//!    what the next check compares, so it comes first;
//! 5. the bundle's recipient, signer and signature, the hub's vault unlock,
//!    the data key and every entry, with the codes of the import. The vault
//!    is unlocked only after the signature verifies and is locked again as
//!    soon as the data key is unwrapped ([`ChatHistoryVault`]);
//! 6. the store ([`store_refusal`]): `503 history-key-missing` without the
//!    SQLite history's master key, `503 index-opening` while the SQLite
//!    history index is still opening, `500 store-error` for any other
//!    failure.
//!
//! Only a bundle that passed every check reaches the store: the store of the
//! request's tenant and member ([`open_session_store_for_tenant`], FSA12),
//! tenant zero's one member on SQLite and the owner principal `single-user`
//! on a single-owner PostgreSQL hub. The import is the bundle import
//! ([`import_bundle_into`]); a dry run writes nothing.
//!
//! # Answers
//!
//! `200` with the import report in the JSON form of
//! `ah chat-history import --json` without `file` ([`ImportReport::to_json`]),
//! plus `uploader`, who sent the bundle ([`ChatImportUploader`]).
//! A refusal is `{"error": {"code", "message"}}`:
//!
//! | Status | Codes                                                                        |
//! | ------ | ---------------------------------------------------------------------------- |
//! | `400`  | `not-a-bundle`, `unsupported-version`, `truncated`, `malformed`, `bad-entry` |
//! | `403`  | `wrong-recipient`, `unknown-source`, `bad-signature`, `key-unwrap-failed`    |
//! | `413`  | `too-large`                                                                  |
//! | `415`  | `unsupported-media-type`                                                     |
//! | `500`  | `write-failed` (with `sessionId`, `writtenBeforeFailure`), `store-error`     |
//! | `501`  | `not-served`                                                                 |
//! | `503`  | `vault-locked`, `no-vault`, `history-key-missing`, `index-opening`           |
//!
//! The credential's `401` and `403` and the limit's `429` are the
//! authentication, tenant and rate-limit layers' own answers, with their
//! problem-document body ([`crate::error::ServerError`]'s `ProblemDetails`).
//!
//! # The uploader
//!
//! The route records who uploaded each bundle, so a bad bundle can be traced
//! to its device (`specs/Hub-Synced-Session-Search.md` § "How a device
//! obtains the import token", "The uploader is recorded"): the executor id an
//! enrollment's `chat_history_import` token carries, or the principal of the
//! owner's API key or login session ([`ChatImportUploader`]). It is in the
//! route's log line, of an import and of a refusal alike, and in the `200`
//! body.

use std::path::PathBuf;
use std::sync::Arc;

use ah_local_db::chat_history::{
    BundleError, BundleTrust, ImportReport, ParsedBundle, import_bundle_into,
};
use ah_local_db::{SymmetricKey, TenantContext};
use axum::{
    Extension,
    body::Body,
    extract::{Query, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::DeploymentMode;
use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::handlers::chat_history::{HistoryAudience, open_session_store_for_tenant};
use crate::recording_upload_auth::RecordingUploadAuthorization;
use crate::session_credentials::{VaultUnlockFailure, unlock_vault};
use crate::state::AppState;

/// The route's path.
pub const CHAT_HISTORY_IMPORT_PATH: &str = "/api/v1/chat-history/import";

/// The media type of the route's body, an `AHH1` bundle
/// (`specs/Hub-Synced-Session-Search.md` § "The ingestion route", "The media
/// type").
pub const CHAT_HISTORY_IMPORT_MEDIA_TYPE: &str = "application/vnd.agent-harbor.ahh";

/// The largest body the route reads: one bundle of at most 80 MiB. A device
/// seals its chats into bundles of at most 32 MiB, and one entry may reach
/// 64 MiB uncompressed (the store's limit), which compresses below this.
pub const MAX_CHAT_IMPORT_BODY_BYTES: usize = 80 * 1024 * 1024;

/// The hub's view of the history vault: the vault in its credential
/// registry's directory, as the server's other vault-backed stores open it
/// (`crate::session_credentials::VaultSessionCredentials`), unlocked with
/// `AH_VAULT_PASSPHRASE` (or `AH_VAULT_PASSPHRASE_FILE`) when the server was
/// given one and with the OS keystore otherwise.
///
/// The identity public keys are read without an unlock ([`Self::trust`]).
/// The vault is opened, unlocked and locked again for each data key it
/// unwraps ([`Self::unwrap_data_key`]), so no unlocked vault outlives the
/// call, let alone the request.
pub struct ChatHistoryVault {
    credentials_dir: PathBuf,
    passphrase: Option<zeroize::Zeroizing<String>>,
}

impl std::fmt::Debug for ChatHistoryVault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatHistoryVault")
            .field("credentials_dir", &self.credentials_dir)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// A shared [`ChatHistoryVault`].
pub type SharedChatHistoryVault = Arc<ChatHistoryVault>;

/// Why the vault could not unwrap a bundle's data key.
#[derive(Debug)]
pub enum VaultUnwrapFailure {
    /// There is no vault (`no-vault`).
    NoVault(String),
    /// The vault could not be unlocked (`vault-locked`).
    Locked(String),
    /// The unlocked vault could not unwrap the key (`key-unwrap-failed`).
    Unwrap(String),
}

impl ChatHistoryVault {
    /// The vault in `credentials_dir`, unlocked with `passphrase` when one is
    /// given (an empty one counts as none) and the OS keystore otherwise.
    pub fn new(credentials_dir: PathBuf, passphrase: Option<String>) -> Self {
        Self {
            credentials_dir,
            passphrase: passphrase.filter(|p| !p.is_empty()).map(zeroize::Zeroizing::new),
        }
    }

    /// The vault of a server whose credential registry lives in
    /// `credentials_dir`, with the passphrase of its environment
    /// (`ah_vault::passphrase_from_environment`).
    pub fn from_environment(credentials_dir: PathBuf) -> Self {
        Self::new(credentials_dir, ah_vault::passphrase_from_environment())
    }

    /// The vault's identity public keys, read from `umk.json` without an
    /// unlock: what a bundle must be sealed to and signed by.
    ///
    /// # Errors
    ///
    /// When there is no vault, or its key file cannot be read.
    pub fn trust(&self) -> Result<BundleTrust, String> {
        let vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return Err(
                "there is no history vault on this hub (`ah credentials init`)".to_string(),
            );
        }
        let wrapped = vault
            .read_wrapped()
            .map_err(|error| format!("the vault's identity keys could not be read: {error}"))?;
        Ok(BundleTrust {
            x25519_public: wrapped.x25519_public,
            ed25519_public: wrapped.ed25519_public,
        })
    }

    /// Unlock the vault, unwrap `wrapped` with its identity X25519 private
    /// key, and lock it again.
    ///
    /// # Errors
    ///
    /// [`VaultUnwrapFailure`], naming which step failed.
    pub fn unwrap_data_key(&self, wrapped: &[u8]) -> Result<SymmetricKey, VaultUnwrapFailure> {
        let mut vault = unlock_vault(
            &self.credentials_dir,
            self.passphrase.as_ref().map(|p| p.as_str()),
        )
        .map_err(|failure| match failure {
            VaultUnlockFailure::NoVault(reason) => VaultUnwrapFailure::NoVault(reason),
            VaultUnlockFailure::Locked(reason) => VaultUnwrapFailure::Locked(reason),
        })?;
        let key = vault
            .unwrap_with_identity(wrapped)
            .map_err(|error| VaultUnwrapFailure::Unwrap(error.to_string()));
        vault.lock();
        key
    }
}

/// The query of the route.
#[derive(Debug, Default, Deserialize)]
pub struct ChatHistoryImportParams {
    /// Verify and report the decisions without writing.
    #[serde(default)]
    pub dry_run: bool,
}

/// A refusal of the route: its status, its import code and its message, and
/// for `write-failed` the session and the count written before it.
#[derive(Debug)]
pub struct ImportRefusal {
    status: StatusCode,
    code: &'static str,
    message: String,
    extra: Option<Value>,
}

impl ImportRefusal {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            extra: None,
        }
    }

    /// `501 not-served`: a multi-tenant server, which does not serve chat
    /// import ("The chat-session seam on PostgreSQL").
    pub fn not_served() -> Self {
        Self::new(
            StatusCode::NOT_IMPLEMENTED,
            "not-served",
            "a multi-tenant server does not import chat history",
        )
    }

    fn too_large(detail: impl std::fmt::Display) -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too-large",
            format!(
                "the body is larger than the route's {MAX_CHAT_IMPORT_BODY_BYTES}-byte limit \
                 ({detail})"
            ),
        )
    }

    fn unsupported_media_type(detail: impl std::fmt::Display) -> Self {
        Self::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported-media-type",
            format!("the body must be sent as {CHAT_HISTORY_IMPORT_MEDIA_TYPE} ({detail})"),
        )
    }

    fn store_error(detail: impl std::fmt::Display) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store-error",
            format!("the history store could not be opened or read: {detail}"),
        )
    }

    /// The refusal's code.
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The refusal's status.
    pub fn status(&self) -> StatusCode {
        self.status
    }
}

impl From<BundleError> for ImportRefusal {
    fn from(error: BundleError) -> Self {
        let status = match &error {
            BundleError::NotABundle
            | BundleError::UnsupportedVersion(_)
            | BundleError::Truncated(_)
            | BundleError::Malformed(_)
            | BundleError::BadEntry { .. } => StatusCode::BAD_REQUEST,
            BundleError::WrongRecipient
            | BundleError::UnknownSource
            | BundleError::BadSignature
            | BundleError::KeyUnwrap(_) => StatusCode::FORBIDDEN,
            BundleError::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            // Export's codes cannot arise on import; a store failure is the
            // hub's.
            BundleError::NoSessions
            | BundleError::Sign(_)
            | BundleError::Store(_)
            | BundleError::WriteFailed { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let extra = match &error {
            BundleError::WriteFailed {
                session_id,
                written,
                ..
            } => Some(json!({ "sessionId": session_id, "writtenBeforeFailure": written })),
            _ => None,
        };
        Self {
            status,
            code: error.code(),
            message: error.to_string(),
            extra,
        }
    }
}

impl IntoResponse for ImportRefusal {
    fn into_response(self) -> Response {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(Value::Object(extra)) = self.extra {
            for (key, value) in extra {
                error[key] = value;
            }
        }
        (self.status, axum::Json(json!({ "error": error }))).into_response()
    }
}

/// Who uploaded a bundle (module documentation, "The uploader"): the
/// credential the authentication and tenant layers admitted, as the `200`
/// body's `uploader` names it ([`Self::to_json`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatImportUploader {
    /// An enrollment's `chat_history_import` token: the executor id it
    /// carries, which the gateway took from the executor's SVID.
    /// `{"kind": "enrollment", "executorId"}`.
    Enrollment { executor_id: String },
    /// The owner's API key: the user a per-user key attributes requests to,
    /// else the deployment owner (`single-user`), and the client name of a
    /// named key. `{"kind": "api-key", "principal", "keyName"?}`.
    ApiKey {
        principal: String,
        key_name: Option<String>,
    },
    /// A login session (`ah login`, a `Bearer` JWT): its subject, and the
    /// client name of the named key it was exchanged for.
    /// `{"kind": "login-session", "principal", "keyName"?}`.
    LoginSession {
        principal: String,
        key_name: Option<String>,
    },
}

impl ChatImportUploader {
    /// The uploader of a request the layers admitted: the enrollment token's
    /// claims (`RecordingUploadAuthorization`, inserted by the tenant
    /// middleware), else the owner's `ApiKey` or `Bearer` credential, resolved
    /// as the tenant middleware validated it
    /// ([`crate::auth::AuthConfig::authenticate_api_key`],
    /// [`crate::auth::AuthConfig::validate_key_bound_jwt`]).
    ///
    /// # Errors
    ///
    /// [`ServerError::Auth`] for a request whose credential does not resolve,
    /// which the layers before the handler never admit: the route imports
    /// nothing it cannot attribute.
    pub fn of_request(
        state: &AppState,
        enrollment: Option<&RecordingUploadAuthorization>,
        headers: &axum::http::HeaderMap,
    ) -> Result<Self, ServerError> {
        if let Some(RecordingUploadAuthorization(claims)) = enrollment {
            return Ok(Self::Enrollment {
                executor_id: claims.executor_id.clone(),
            });
        }
        let auth = crate::auth::AuthConfig::from_server_config(&state.config);
        let presented = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        Self::of_credential(&auth, presented)
    }

    /// The uploader an `Authorization` header `presented` names, read
    /// exactly as the tenant middleware read it
    /// (`resolve_single_user_tenant_context`: an `ApiKey` or a `Bearer`
    /// credential by [`crate::auth::scheme_credential`]), so every credential
    /// it admitted
    /// resolves here to the same identity.
    fn of_credential(auth: &crate::auth::AuthConfig, presented: &str) -> Result<Self, ServerError> {
        if presented.starts_with("ApiKey ") {
            let key = crate::auth::scheme_credential(presented, "ApiKey")
                .ok_or_else(|| ServerError::Auth("Invalid API key".to_string()))?;
            let identity = auth.authenticate_api_key(key)?;
            return Ok(Self::ApiKey {
                principal: identity.user_id.unwrap_or_else(|| {
                    crate::handlers::executor_enrollment::SINGLE_USER_PRINCIPAL_ID.to_string()
                }),
                key_name: identity.key_name,
            });
        }
        if crate::auth::is_bearer_scheme(presented) {
            let token = crate::auth::bearer_token(presented).unwrap_or_default();
            let claims = auth.validate_key_bound_jwt(token)?;
            return Ok(Self::LoginSession {
                principal: claims.claims.sub,
                key_name: claims.api_key_name,
            });
        }
        Err(ServerError::Auth(
            "the chat-history import could not attribute the request to a credential".to_string(),
        ))
    }

    /// The `uploader` of the `200` body.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Enrollment { executor_id } => {
                json!({ "kind": "enrollment", "executorId": executor_id })
            }
            Self::ApiKey {
                principal,
                key_name,
            } => principal_json("api-key", principal, key_name.as_deref()),
            Self::LoginSession {
                principal,
                key_name,
            } => principal_json("login-session", principal, key_name.as_deref()),
        }
    }
}

/// `{"kind", "principal", "keyName"?}`.
fn principal_json(kind: &str, principal: &str, key_name: Option<&str>) -> Value {
    let mut value = json!({ "kind": kind, "principal": principal });
    if let Some(key_name) = key_name {
        value["keyName"] = json!(key_name);
    }
    value
}

/// The uploader in a log line: `enrollment executor <id>`,
/// `api-key <principal>[ key <name>]` or `login-session <principal>[ key
/// <name>]`.
impl std::fmt::Display for ChatImportUploader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (kind, principal, key_name) = match self {
            Self::Enrollment { executor_id } => {
                return write!(f, "enrollment executor {executor_id}");
            }
            Self::ApiKey {
                principal,
                key_name,
            } => ("api-key", principal, key_name),
            Self::LoginSession {
                principal,
                key_name,
            } => ("login-session", principal, key_name),
        };
        write!(f, "{kind} {principal}")?;
        if let Some(key_name) = key_name {
            write!(f, " key {key_name}")?;
        }
        Ok(())
    }
}

/// `POST /api/v1/chat-history/import[?dry_run=true]` (module documentation).
pub async fn import_chat_history(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    principal: Option<Extension<DataPrincipal>>,
    enrollment: Option<Extension<RecordingUploadAuthorization>>,
    Query(params): Query<ChatHistoryImportParams>,
    request: Request,
) -> Response {
    // 1. The deployment. The authentication layer answered this already;
    //    checked again so the handler never imports on a multi-tenant server
    //    whatever layer reaches it.
    if state.config.deployment_mode == DeploymentMode::MultiTenant {
        return ImportRefusal::not_served().into_response();
    }
    // Who uploads, before anything of the bundle is read: every log line
    // below names it.
    let enrollment = enrollment.map(|Extension(enrollment)| enrollment);
    let uploader =
        match ChatImportUploader::of_request(&state, enrollment.as_ref(), request.headers()) {
            Ok(uploader) => uploader,
            Err(error) => {
                tracing::warn!(
                    event = "chat_history_import_refused",
                    reason = %error,
                    "refused a chat history bundle it could not attribute"
                );
                return error.into_response();
            }
        };
    let principal = principal.map(|Extension(principal)| principal);
    match import(
        &state,
        tenant.as_ref(),
        principal.as_ref(),
        params,
        request,
        &uploader,
    )
    .await
    {
        Ok(mut report) => {
            report["uploader"] = uploader.to_json();
            (StatusCode::OK, axum::Json(report)).into_response()
        }
        Err(refusal) => {
            tracing::warn!(
                event = "chat_history_import_refused",
                uploader = %uploader,
                code = refusal.code,
                status = refusal.status.as_u16(),
                reason = %refusal.message,
                "refused a chat history bundle"
            );
            refusal.into_response()
        }
    }
}

async fn import(
    state: &AppState,
    tenant: Option<&Extension<TenantContext>>,
    principal: Option<&DataPrincipal>,
    params: ChatHistoryImportParams,
    request: Request,
    uploader: &ChatImportUploader,
) -> Result<Value, ImportRefusal> {
    // 3. The media type, then the size: both are refused before any byte is
    //    read (an announced length over the limit), and a body that grows
    //    past the limit as soon as it does.
    check_media_type(request.headers())?;
    let length = request_length_header(&request);
    let bytes = read_body(request.into_body(), length).await?;
    let parsed = ParsedBundle::parse(&bytes)?;

    // 4. The vault: the recipient, the signer and the signature are checked
    //    against its public keys, so a hub without one answers `no-vault`
    //    before them. 5. The vault is unlocked only once they hold.
    let vault = state.config.chat_history_vault.as_ref().ok_or_else(|| {
        ImportRefusal::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no-vault",
            "this hub has no history vault: it has no credential registry",
        )
    })?;
    let trust = vault.trust().map_err(|reason| {
        ImportRefusal::new(StatusCode::SERVICE_UNAVAILABLE, "no-vault", reason)
    })?;
    let mut vault_failure: Option<ImportRefusal> = None;
    let verified = parsed.verify(&trust, |wrapped| {
        vault.unwrap_data_key(wrapped).map_err(|failure| match failure {
            VaultUnwrapFailure::Unwrap(reason) => reason,
            VaultUnwrapFailure::NoVault(reason) => {
                vault_failure = Some(ImportRefusal::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "no-vault",
                    reason.clone(),
                ));
                reason
            }
            VaultUnwrapFailure::Locked(reason) => {
                vault_failure = Some(ImportRefusal::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "vault-locked",
                    reason.clone(),
                ));
                reason
            }
        })
    });
    let verified = match verified {
        Ok(verified) => verified,
        Err(BundleError::KeyUnwrap(reason)) => {
            return Err(vault_failure.unwrap_or_else(|| BundleError::KeyUnwrap(reason).into()));
        }
        Err(error) => return Err(error.into()),
    };

    // 6. Every check passed: only now is the store opened, for the request's
    //    tenant and member (FSA12).
    let store =
        open_session_store_for_tenant(state, tenant, principal, &HistoryAudience::default())
            .await
            .map_err(store_refusal)?;
    let report: ImportReport =
        import_bundle_into(store.as_ref(), &verified, params.dry_run).await?;
    let header = verified.header();
    tracing::info!(
        event = "chat_history_import",
        uploader = %uploader,
        source_device = %header.source_device,
        dry_run = report.dry_run,
        sessions = header.session_count,
        inserted = report.inserted,
        updated = report.updated,
        unchanged = report.unchanged,
        older = report.older,
        kept_captured = report.kept_captured,
        account_conflict = report.account_conflict,
        "imported a chat history bundle"
    );
    Ok(report.to_json(header))
}

/// Refuse a request whose `Content-Type` is missing or names another media
/// type than [`CHAT_HISTORY_IMPORT_MEDIA_TYPE`]: `415 unsupported-media-type`.
///
/// Only the media type's essence (`type/subtype`) is compared, without
/// regard to ASCII case, and its parameters (`; charset=binary`) are ignored:
/// type and subtype are case-insensitive and parameters follow a `;`
/// ([RFC 9110 §8.3.1](https://www.rfc-editor.org/rfc/rfc9110#section-8.3.1)).
/// A bundle is binary, so no parameter changes how it is read.
fn check_media_type(headers: &axum::http::HeaderMap) -> Result<(), ImportRefusal> {
    let Some(value) = headers.get(header::CONTENT_TYPE) else {
        return Err(ImportRefusal::unsupported_media_type(
            "no Content-Type was sent",
        ));
    };
    let Ok(value) = value.to_str() else {
        return Err(ImportRefusal::unsupported_media_type(
            "the Content-Type is not readable text",
        ));
    };
    let essence = value.split(';').next().unwrap_or_default().trim();
    if essence.eq_ignore_ascii_case(CHAT_HISTORY_IMPORT_MEDIA_TYPE) {
        Ok(())
    } else {
        Err(ImportRefusal::unsupported_media_type(format!(
            "the Content-Type is {essence:?}"
        )))
    }
}

/// The refusal of a store that could not be opened, by the typed error the
/// open returns ([`open_session_store_for_tenant`]):
///
/// - [`ServerError::HistoryUnavailable`], the SQLite history's master key
///   could not be loaded (`ChatHistoryError::KeyUnavailable`, also when the
///   index's background open failed for it moments ago):
///   `503 history-key-missing`;
/// - [`ServerError::ServiceUnavailable`], which that open returns only while
///   the SQLite history index is opening or backing off from a failed open
///   (`crate::session_index::NotOpen::Opening`): `503 index-opening`;
/// - anything else is a store that failed: `500 store-error`.
fn store_refusal(error: ServerError) -> ImportRefusal {
    match error {
        ServerError::HistoryUnavailable(reason) => ImportRefusal::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "history-key-missing",
            format!("the hub cannot load its history key: {reason}"),
        ),
        ServerError::ServiceUnavailable(reason) => {
            ImportRefusal::new(StatusCode::SERVICE_UNAVAILABLE, "index-opening", reason)
        }
        other => ImportRefusal::store_error(other),
    }
}

/// The request's announced `Content-Length`, when it has a readable one.
fn request_length_header(request: &Request) -> Option<u64> {
    request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// Read the body, refusing one over [`MAX_CHAT_IMPORT_BODY_BYTES`]: by its
/// announced `length` before reading any of it, else as soon as it grows
/// past the limit. A body that ends early or fails to arrive is `truncated`.
async fn read_body(body: Body, length: Option<u64>) -> Result<Vec<u8>, ImportRefusal> {
    use futures::StreamExt as _;
    let limit = MAX_CHAT_IMPORT_BODY_BYTES;
    if let Some(length) = length {
        if length > limit as u64 {
            return Err(ImportRefusal::too_large(format!(
                "Content-Length is {length}"
            )));
        }
    }
    // Bounded by the check above.
    let mut bytes = Vec::with_capacity(length.map_or(0, |length| length as usize));
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            ImportRefusal::new(
                StatusCode::BAD_REQUEST,
                "truncated",
                format!("the body could not be read to its end: {error}"),
            )
        })?;
        if bytes.len() + chunk.len() > limit {
            return Err(ImportRefusal::too_large("the body grew past it"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod bearer_credential_tests {
    use super::*;

    /// The uploader's bearer credential is read as the tenant middleware
    /// reads it ([`crate::auth::bearer_token`]): under two scheme words it
    /// does not resolve; under the scheme word in lower case it does.
    ///
    /// Mutation: strip every leading `Bearer ` here and the two-scheme row
    /// resolves (red).
    #[test]
    #[serial_test::parallel(env)]
    fn the_uploaders_bearer_credential_follows_one_scheme_word() {
        let secret = "chat-import-test-secret";
        let auth = crate::auth::AuthConfig::with_jwt_secret(secret.to_string());
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &crate::auth::KeyBoundClaims {
                claims: crate::auth::Claims {
                    sub: "owner".to_string(),
                    exp: usize::try_from(chrono::Utc::now().timestamp() + 300).unwrap_or(0),
                    iss: None,
                    aud: None,
                    org_id: None,
                    project_id: None,
                    roles: vec!["owner".to_string()],
                    active_team_id: None,
                },
                api_key_name: None,
                api_key_binding: None,
                manager_session: None,
            },
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .expect("encode a token");
        assert!(
            matches!(
                ChatImportUploader::of_credential(&auth, &format!("Bearer {token}")),
                Ok(ChatImportUploader::LoginSession { .. })
            ),
            "vacuity: the credential under one scheme word resolves"
        );
        assert!(
            ChatImportUploader::of_credential(&auth, &format!("Bearer Bearer {token}")).is_err(),
            "the credential under two scheme words resolved"
        );
        assert!(
            matches!(
                ChatImportUploader::of_credential(&auth, &format!("bearer {token}")),
                Ok(ChatImportUploader::LoginSession { .. })
            ),
            "vacuity: the credential under the scheme word in lower case resolves"
        );
    }
}
