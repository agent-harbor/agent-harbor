// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Length-prefixed JSON control-socket protocol used by
//! `ah server enrollment-agent` and the `ah login {reload,status,…}`
//! client commands. M9 contract; M10 will extend the response shape
//! for per-enrollment connection diagnostics.
//!
//! Frame format:
//! - 4 bytes big-endian `u32` length of the JSON payload
//! - JSON payload (UTF-8) of either [`ControlRequest`] or
//!   [`ControlResponse`].
//!
//! Authentication for M9 is "the socket itself is mode 0600 and lives
//! under the daemon's own runtime dir". M11 will tighten this to a
//! group-ownership check (see Executor-Enrollment.md §2.3.1).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_ipc::{BoxedIpcStream, IpcListener};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tracing::{debug, info, warn};

use ah_enroll_config::{EnrollmentRegistry, EnrollmentSource, EnrollmentState};

use crate::server::enrollment_agent::DaemonState;

const MAX_FRAME_LEN: u32 = 1 << 20; // 1 MiB; M9 payloads are tiny.

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "lowercase")]
pub enum ControlRequest {
    Reload,
    Status,
    Pause {
        name: String,
    },
    Resume {
        name: String,
    },
    Shutdown,
    /// Ask for a recording-upload token with the `session_import` scope, for
    /// `ah session import --upload` (Fleet-Session-Archive.md §3
    /// "Authentication"). The daemon obtains it over the enrollment's fleet
    /// connection (`IssueSessionImportToken`); `name` is the enrollment, the
    /// default one when absent. Wire form:
    /// `{"verb": "import-token", "name": <optional>}`.
    #[serde(rename = "import-token")]
    ImportToken {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Ask for a recording-upload token with the `chat_history_import`
    /// scope, for `ah chat-history sync` and the creation-time send of
    /// `ah ask` (`specs/Hub-Synced-Session-Search.md` § "How a device obtains
    /// the import token"). The daemon obtains it over the enrollment's fleet
    /// connection (`IssueChatHistoryImportToken`); `name` is the enrollment,
    /// the default one when absent. Wire form:
    /// `{"verb": "chat-import-token", "name": <optional>}`.
    #[serde(rename = "chat-import-token")]
    ChatImportToken {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ControlResponse {
    Ok,
    Reloaded {
        added: Vec<String>,
        removed: Vec<String>,
        updated: Vec<String>,
    },
    Status {
        enrollments: Vec<EnrollmentStatus>,
    },
    Error {
        message: String,
    },
    /// The answer to [`ControlRequest::ImportToken`]: the token (presented as
    /// `Authorization: AhRecordingToken <token>`), its lifetime, and the
    /// enrollment's `remote_server`, the server the token is valid on. Wire
    /// form: `{"kind": "import-token", ...}`.
    #[serde(rename = "import-token")]
    ImportToken {
        enrollment: String,
        remote_server: String,
        token: ImportTokenSecret,
        expires_in_secs: u64,
    },
    /// The answer to [`ControlRequest::ChatImportToken`]: the
    /// `chat_history_import` token (presented as
    /// `Authorization: AhRecordingToken <token>` on the hub's chat-history
    /// import route only), its lifetime, and the enrollment's
    /// `remote_server`, the hub the token is valid on. Wire form:
    /// `{"kind": "chat-import-token", ...}`.
    #[serde(rename = "chat-import-token")]
    ChatImportToken {
        enrollment: String,
        remote_server: String,
        token: ImportTokenSecret,
        expires_in_secs: u64,
    },
}

/// A token on the control socket: serialized as the plain string, and never
/// printed by `Debug` (an unexpected response is reported with `{:?}`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ImportTokenSecret(pub String);

impl std::fmt::Debug for ImportTokenSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EnrollmentStatus {
    pub name: String,
    pub remote_server: String,
    pub state: EnrollmentStatusState,
    pub spawned_secs: u64,
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Provenance of the row (Executor-Enrollment.md §2.4.4), so
    /// `ah login list` can tag which enrollments the user manages and which
    /// the daemon manages on their behalf. `#[serde(default)]` keeps a client
    /// talking to a pre-Fleet-Connect daemon working: the absent field reads
    /// back as `operator`, which is all such a daemon could have had.
    #[serde(default)]
    pub source: EnrollmentSource,
    /// Fleet Connect M3: re-mints attempted in the enrollment's **current**
    /// revocation-recovery episode, and re-mints that produced a fresh
    /// capability (§2.4.1, §2.4.5).
    ///
    /// They travel together because neither answers the user's question alone.
    /// "This machine is not connected" has three very different explanations —
    /// no re-mint has been attempted, one is being backed off, or several
    /// succeeded and the server refused the result every time — and only the
    /// pair distinguishes them. `#[serde(default)]` keeps a client talking to a
    /// pre-M3 daemon working: absent reads back as zero, which is all such a
    /// daemon could have had.
    #[serde(default)]
    pub remint_attempts: u32,
    /// See [`EnrollmentStatus::remint_attempts`].
    #[serde(default)]
    pub remints_succeeded: u64,
    /// Login-First-Onboarding M6 (Fleet-Observability.md §4.2): where the
    /// connection loop is in its life. [`EnrollmentStatus::state`] keeps the
    /// M9 `active|paused` shape older clients decode; this is the finer
    /// answer to "is this enrollment connected right now". Absent from a
    /// daemon that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<EnrollmentConnection>,
    /// The fleet endpoint the connection loop dials: the row's `fleet-url`,
    /// else its `remote-server` (the connector's own choice), with any
    /// userinfo, query and fragment removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialed_address: Option<String>,
    /// RFC 3339 time the current connecting episode began: set when the loop
    /// starts (or loses its connection) and cleared once a connection is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connecting_since: Option<String>,
    /// The number of the connection attempt in progress, or last made, in the
    /// current connecting episode (1 for the first). `0` before any attempt.
    #[serde(default)]
    pub attempt: u32,
    /// RFC 3339 `notAfter` of the enrollment's identity certificate, when the
    /// identity is a certificate on this host's disk (the `spiffe` bootstrap
    /// path and the `files` provider). Absent for `vault` and `exec`, whose
    /// certificate is fetched on every connect, and before the first SVID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<String>,
    /// Whether [`EnrollmentStatus::not_after`] has passed. Present exactly
    /// when `not_after` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnrollmentStatusState {
    #[default]
    Active,
    Paused,
}

/// Where an enrollment's connection loop is (Fleet-Observability.md §4.2).
///
/// The public spelling of the pool's runtime state
/// (`crate::server::enrollment_pool::RuntimeState`). `connected` is published
/// when the QUIC connection is up, which is before the access point has
/// answered the `Hello`; a refused identity moves it on to `lost`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnrollmentConnection {
    /// Dialing, or waiting out the back-off before the next dial.
    Connecting,
    /// The QUIC connection is up.
    Connected,
    /// The connection ended and the loop is about to reconnect.
    Degraded,
    /// The last attempt failed; the loop retries after its back-off.
    Lost,
    /// The enrollment is paused; the loop does not dial.
    Paused,
}

impl std::fmt::Display for EnrollmentConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Degraded => "degraded",
            Self::Lost => "lost",
            Self::Paused => "paused",
        })
    }
}

/// Bind the Unix-domain control socket. When no group resolution has
/// happened (M9 fallback path, or when the host has no `ah-enroll-admin`
/// group — e.g. tests on a single-UID dev box), the socket is mode
/// `0600` and only the daemon's own UID can connect. M11's production
/// startup uses [`bind_control_socket_secure`] to widen the group to
/// `ah-enroll-admin` per Executor-Enrollment.md §2.3.1.
pub fn bind_control_socket(path: &Path) -> Result<IpcListener> {
    let listener = bind_listener(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(path, perms)
            .with_context(|| format!("chmod control socket {}", path.display()))?;
    }
    Ok(listener)
}

/// M11 production form: bind the control socket and chmod/chown it to
/// the §2.3.1 spec (`srw-rw---- ah-enroll:ah-enroll-admin`). On non-Unix
/// platforms this falls back to the same behaviour as
/// [`bind_control_socket`].
#[cfg(unix)]
pub fn bind_control_socket_secure(
    path: &Path,
    backend: &dyn crate::server::perm_setup::PermBackend,
    groups: &crate::server::perm_setup::GroupIds,
) -> Result<IpcListener> {
    let listener = bind_listener(path)?;
    crate::server::perm_setup::apply_perm_spec(
        backend,
        path,
        crate::server::perm_setup::PermTarget::ControlSocket,
        groups,
    )
    .with_context(|| format!("apply M11 perms to control socket {}", path.display()))?;
    Ok(listener)
}

/// Shared bind / mkdir-parent / stale-cleanup helper used by both the
/// M9 and M11 entry points above.
fn bind_listener(path: &Path) -> Result<IpcListener> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create runtime dir {}", parent.display()))?;
    }
    // Stale socket from a previous run (no-op for Windows named pipes).
    let _ = std::fs::remove_file(path);

    IpcListener::bind(path).with_context(|| format!("bind IPC listener at {}", path.display()))
}

/// Daemon-side accept loop. Returns when `shutdown` is notified or the
/// listener errors fatally.
pub async fn serve(
    mut listener: IpcListener,
    state: Arc<DaemonState>,
    registry_path: PathBuf,
    shutdown: Arc<Notify>,
) {
    loop {
        tokio::select! {
            _ = shutdown.notified() => {
                debug!(component = "ah-enrollment-daemon", "control-socket serve loop exiting on shutdown");
                break;
            }
            accept = listener.accept() => {
                match accept {
                    Ok(stream) => {
                        let state = state.clone();
                        let registry_path = registry_path.clone();
                        let shutdown = shutdown.clone();
                        tokio::spawn(async move {
                            if let Err(err) =
                                handle_connection(stream, state, registry_path, shutdown).await
                            {
                                warn!(
                                    component = "ah-enrollment-daemon",
                                    error = %err,
                                    "control-socket connection failed"
                                );
                            }
                        });
                    }
                    Err(err) => {
                        warn!(component = "ah-enrollment-daemon", error = %err, "accept failed");
                    }
                }
            }
        }
    }
}

async fn handle_connection(
    mut stream: BoxedIpcStream,
    state: Arc<DaemonState>,
    registry_path: PathBuf,
    shutdown: Arc<Notify>,
) -> Result<()> {
    // M11 will validate the peer's UID/GID here. M9 already enforces
    // 0600 daemon-only at bind time, so reaching this point already
    // means the peer is the same UID as the daemon (or root).
    let request = read_frame::<ControlRequest>(&mut stream).await?;

    let response = match request {
        ControlRequest::Reload => {
            let new_registry = match EnrollmentRegistry::load_or_default(&registry_path) {
                Ok(r) => r,
                Err(err) => {
                    let msg = format!("reload: {err}");
                    write_frame(&mut stream, &ControlResponse::Error { message: msg }).await?;
                    return Ok(());
                }
            };
            let (added, removed, updated) = state.reload(new_registry).await;
            ControlResponse::Reloaded {
                added,
                removed,
                updated,
            }
        }
        ControlRequest::Status => {
            let enrollments = state.snapshot_status().await;
            ControlResponse::Status { enrollments }
        }
        ControlRequest::Pause { name } => {
            if state.set_state(&name, EnrollmentState::Paused).await.is_none() {
                ControlResponse::Error {
                    message: format!("enrollment '{name}' not found"),
                }
            } else {
                ControlResponse::Ok
            }
        }
        ControlRequest::Resume { name } => {
            if state.set_state(&name, EnrollmentState::Active).await.is_none() {
                ControlResponse::Error {
                    message: format!("enrollment '{name}' not found"),
                }
            } else {
                ControlResponse::Ok
            }
        }
        ControlRequest::Shutdown => {
            info!(component = "ah-enrollment-daemon", "received shutdown verb");
            shutdown.notify_waiters();
            ControlResponse::Ok
        }
        ControlRequest::ImportToken { name } => {
            enrollment_token(&state, name.as_deref(), EnrollmentTokenKind::SessionImport).await
        }
        ControlRequest::ChatImportToken { name } => {
            enrollment_token(
                &state,
                name.as_deref(),
                EnrollmentTokenKind::ChatHistoryImport,
            )
            .await
        }
    };

    write_frame(&mut stream, &response).await?;
    Ok(())
}

/// Which token an enrollment asks its hub for on a local client's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnrollmentTokenKind {
    /// `session_import` ([`ControlRequest::ImportToken`]).
    SessionImport,
    /// `chat_history_import` ([`ControlRequest::ChatImportToken`]).
    ChatHistoryImport,
}

/// Answer [`ControlRequest::ImportToken`] or
/// [`ControlRequest::ChatImportToken`]: the enrollment `name` (else the
/// default one) asks its hub for the `kind` of token over its live
/// connection, trying a transport failure three times; the hub's refusal is
/// final. `Error` when there is no such enrollment, it is not connected, or
/// the hub refused.
async fn enrollment_token(
    state: &DaemonState,
    name: Option<&str>,
    kind: EnrollmentTokenKind,
) -> ControlResponse {
    let name = match name {
        Some(name) => name.to_string(),
        None => match state.pool.current_default().await {
            Some(name) => name,
            None => {
                return ControlResponse::Error {
                    message: "no default enrollment; name one".to_string(),
                };
            }
        },
    };
    let handle = state.pool.list().await.into_iter().find(|(entry, _)| *entry == name);
    let Some((_, handle)) = handle else {
        return ControlResponse::Error {
            message: format!("enrollment '{name}' not found"),
        };
    };
    let issued = match kind {
        EnrollmentTokenKind::SessionImport => {
            crate::server::recording_credentials::request_session_import_token(&handle.live).await
        }
        EnrollmentTokenKind::ChatHistoryImport => {
            crate::server::recording_credentials::request_chat_history_import_token(&handle.live)
                .await
        }
    };
    let issued = match issued {
        Ok(issued) => issued,
        Err(message) => {
            return ControlResponse::Error {
                message: format!("enrollment '{name}': {message}"),
            };
        }
    };
    let remote_server = handle.entry.remote_server.clone();
    let token = ImportTokenSecret(issued.token);
    let expires_in_secs = issued.expires_in_secs;
    match kind {
        EnrollmentTokenKind::SessionImport => {
            info!(
                component = "ah-enrollment-daemon",
                enrollment = %name,
                "issued a session-import token to a local client"
            );
            ControlResponse::ImportToken {
                enrollment: name,
                remote_server,
                token,
                expires_in_secs,
            }
        }
        EnrollmentTokenKind::ChatHistoryImport => {
            info!(
                component = "ah-enrollment-daemon",
                enrollment = %name,
                "issued a chat-history import token to a local client"
            );
            ControlResponse::ChatImportToken {
                enrollment: name,
                remote_server,
                token,
                expires_in_secs,
            }
        }
    }
}

/// Client-side single round-trip. Connects, sends the request, reads
/// one response, closes. Returns an error if the daemon is not
/// reachable (so callers can fall back to on-disk reads).
pub async fn send_request(socket: &Path, request: &ControlRequest) -> Result<ControlResponse> {
    let mut stream = ah_ipc::connect(socket)
        .await
        .with_context(|| format!("connect to control socket {}", socket.display()))?;
    write_frame(&mut stream, request).await?;
    let resp: ControlResponse = read_frame(&mut stream).await?;
    Ok(resp)
}

async fn write_frame<T: Serialize>(stream: &mut BoxedIpcStream, msg: &T) -> Result<()> {
    let payload = serde_json::to_vec(msg).context("serialize control frame")?;
    let len = u32::try_from(payload.len()).context("control frame too large")?;
    if len > MAX_FRAME_LEN {
        bail!("control frame exceeds {} bytes", MAX_FRAME_LEN);
    }
    stream.write_all(&len.to_be_bytes()).await.context("write frame length")?;
    stream.write_all(&payload).await.context("write frame payload")?;
    stream.flush().await.context("flush frame")?;
    Ok(())
}

async fn read_frame<T: serde::de::DeserializeOwned>(stream: &mut BoxedIpcStream) -> Result<T> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await.context("read frame length")?;
    let len = u32::from_be_bytes(len_buf);
    if len > MAX_FRAME_LEN {
        bail!("incoming frame exceeds {} bytes", MAX_FRAME_LEN);
    }
    let mut payload = vec![0u8; len as usize];
    stream.read_exact(&mut payload).await.context("read frame payload")?;
    let parsed = serde_json::from_slice(&payload).context("parse control frame")?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_import_token_verb_has_its_spec_wire_form() {
        let named = serde_json::to_value(ControlRequest::ImportToken {
            name: Some("hub".to_string()),
        })
        .unwrap();
        assert_eq!(
            named,
            serde_json::json!({"verb": "import-token", "name": "hub"})
        );
        let default = serde_json::to_value(ControlRequest::ImportToken { name: None }).unwrap();
        assert_eq!(default, serde_json::json!({"verb": "import-token"}));
        let parsed: ControlRequest =
            serde_json::from_value(serde_json::json!({"verb": "import-token"})).unwrap();
        assert!(matches!(parsed, ControlRequest::ImportToken { name: None }));

        let answer = serde_json::to_value(ControlResponse::ImportToken {
            enrollment: "hub".to_string(),
            remote_server: "http://127.0.0.1:1".to_string(),
            token: ImportTokenSecret("t0ken".to_string()),
            expires_in_secs: 3600,
        })
        .unwrap();
        assert_eq!(answer["kind"], "import-token");
        assert_eq!(answer["token"], "t0ken");
        assert_eq!(answer["expires_in_secs"], 3600);
        let parsed: ControlResponse = serde_json::from_value(answer).unwrap();
        assert!(
            !format!("{parsed:?}").contains("t0ken"),
            "Debug redacts the token"
        );
    }

    /// HSS6: the chat-history import verb and its answer have the spec's
    /// wire form (`specs/Hub-Synced-Session-Search.md` § "How a device obtains
    /// the import token"), distinct from the session import's, and the token
    /// never shows in `Debug`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_chat_import_token_verb_has_its_spec_wire_form() {
        let named = serde_json::to_value(ControlRequest::ChatImportToken {
            name: Some("hub".to_string()),
        })
        .unwrap();
        assert_eq!(
            named,
            serde_json::json!({"verb": "chat-import-token", "name": "hub"})
        );
        let default = serde_json::to_value(ControlRequest::ChatImportToken { name: None }).unwrap();
        assert_eq!(default, serde_json::json!({"verb": "chat-import-token"}));
        let parsed: ControlRequest =
            serde_json::from_value(serde_json::json!({"verb": "chat-import-token"})).unwrap();
        assert!(matches!(
            parsed,
            ControlRequest::ChatImportToken { name: None }
        ));

        let answer = serde_json::to_value(ControlResponse::ChatImportToken {
            enrollment: "hub".to_string(),
            remote_server: "http://127.0.0.1:1".to_string(),
            token: ImportTokenSecret("ch4t-t0ken".to_string()),
            expires_in_secs: 3600,
        })
        .unwrap();
        assert_eq!(
            answer,
            serde_json::json!({
                "kind": "chat-import-token",
                "enrollment": "hub",
                "remote_server": "http://127.0.0.1:1",
                "token": "ch4t-t0ken",
                "expires_in_secs": 3600,
            })
        );
        let parsed: ControlResponse = serde_json::from_value(answer).unwrap();
        assert!(matches!(parsed, ControlResponse::ChatImportToken { .. }));
        assert!(
            !format!("{parsed:?}").contains("ch4t-t0ken"),
            "Debug redacts the token"
        );
    }
}
