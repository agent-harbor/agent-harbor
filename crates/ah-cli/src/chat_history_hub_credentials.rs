// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which hub a device's chats are sent to, and with which credential
//! (`specs/Hub-Synced-Session-Search.md` § "How a device obtains the import
//! token", "Which credential the client presents"; HSS6).
//!
//! `ah chat-history sync` and the creation-time send of `ah ask` post sealed
//! bundles to the hub's chat-history ingestion route
//! (`POST /api/v1/chat-history/import`,
//! [`ah_rest_client::RestClient::import_chat_history_bundle`]). The hub and
//! the credential are resolved as `ah session import --upload` resolves them
//! (`crate::session_import_upload::credentials`):
//!
//! 1. the hub is the one the caller names (`--server`, else
//!    `[import] server`), else the server of this host's default enrollment;
//!    with neither, there is no hub ([`ChatImportTargetError::NoHub`]);
//! 2. a named hub's own credential when it has one, as every `--server`
//!    command resolves it (`crate::server_access`: the session `ah login`
//!    stored for it, else its `[servers.<name>]` API key);
//! 3. otherwise the `chat_history_import` token of the enrollment whose
//!    `remote_server` is the hub's URL, which the enrollment daemon obtains
//!    over the enrollment's fleet connection (`IssueChatHistoryImportToken`)
//!    and hands over its owner-only control socket
//!    (`{"verb": "chat-import-token"}`). With no hub named, the default
//!    enrollment's token.
//!
//! The token is asked for again when the hub refuses it as expired (`401`),
//! once per request: the client's credential renewal asks the daemon and
//! sends the request again, and a second refusal is the hub's answer.

use std::path::{Path, PathBuf};

use ah_rest_client::RestClient;
use anyhow::Context as _;

use crate::server_access::ServerAccessContext;
use crate::session_import_upload::credentials::{
    CredentialKind, EnrollmentDaemon, EnrollmentTokenScope, resolve_target,
};

/// How the client authenticates to the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatImportCredential {
    /// The hub's configured credential (a stored `ah login` session, else
    /// its `[servers.<name>]` API key).
    Configured,
    /// The `chat_history_import` token of this enrollment, renewed through
    /// the enrollment daemon.
    Enrollment(String),
}

/// The hub a device's chats go to, and the client that authenticates to it.
#[derive(Debug)]
pub struct ChatImportTarget {
    /// The hub's base URL.
    pub url: String,
    /// A client of the hub presenting [`Self::credential`].
    pub client: RestClient,
    /// Which credential [`Self::client`] presents.
    pub credential: ChatImportCredential,
}

/// Why no hub, or no credential for it, was resolved.
#[derive(Debug, thiserror::Error)]
pub enum ChatImportTargetError {
    /// No hub was named and this host has no default enrollment (or its
    /// enrollment daemon does not answer): the sync's `no-hub`.
    #[error(
        "no hub to send chats to: pass --server, set [import] server, or enroll this host \
         with a default enrollment ({0:#})"
    )]
    NoHub(anyhow::Error),
    /// The hub was resolved but no credential for it was: it has none
    /// configured and no enrollment connects to it, or the enrollment daemon
    /// issued no token.
    #[error("{0:#}")]
    Credential(anyhow::Error),
}

/// Resolve the hub `server` names (the caller's `--server`, else its
/// `[import] server`), or the default enrollment's when `None`, and a client
/// that authenticates to it (module documentation). `daemon_socket` is the
/// enrollment daemon's control socket ([`enrollment_daemon_socket`]).
///
/// # Errors
///
/// [`ChatImportTargetError::NoHub`] when no hub is named and this host has
/// no default enrollment; [`ChatImportTargetError::Credential`] when the
/// named hub cannot be resolved or has no credential.
pub async fn resolve_chat_import_target(
    server: Option<&str>,
    ctx: &ServerAccessContext,
    daemon_socket: &Path,
) -> Result<ChatImportTarget, ChatImportTargetError> {
    let daemon = EnrollmentDaemon {
        socket: daemon_socket.to_path_buf(),
        scope: EnrollmentTokenScope::ChatHistoryImport,
    };
    let Some(server) = server else {
        // The default enrollment names the hub; its absence is `no-hub`, not
        // a credential failure. Its token is the credential.
        let (enrollment, url) =
            daemon.default_enrollment().await.map_err(ChatImportTargetError::NoHub)?;
        let client = daemon
            .client(&url, &enrollment)
            .await
            .map_err(ChatImportTargetError::Credential)?;
        return Ok(ChatImportTarget {
            url,
            client,
            credential: ChatImportCredential::Enrollment(enrollment),
        });
    };
    let target = resolve_target(Some(server), ctx, &daemon)
        .await
        .map_err(ChatImportTargetError::Credential)?;
    Ok(ChatImportTarget {
        url: target.url,
        client: target.client,
        credential: match target.credential {
            CredentialKind::Configured => ChatImportCredential::Configured,
            CredentialKind::Enrollment(name) => ChatImportCredential::Enrollment(name),
        },
    })
}

/// The control socket of this host's enrollment daemon, at the path every
/// `ah login` enrollment command uses, from a resolved configuration.
///
/// # Errors
///
/// When the enrollment paths cannot be resolved.
pub fn enrollment_daemon_socket(resolved: &serde_json::Value) -> anyhow::Result<PathBuf> {
    crate::session_import_upload::credentials::enrollment_daemon(resolved)
        .map(|daemon| daemon.socket)
        .context("resolving the enrollment daemon's control socket")
}
