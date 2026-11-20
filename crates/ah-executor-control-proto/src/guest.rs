// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The guest-session protocol: how a managed host's enrollment daemon talks to
//! the guest VM one of its sessions runs in
//! (`specs/Executor-Enrollment.md` §3.1.1, decisions D2 and D3, Batch K2c).
//!
//! On a managed host configured for guest sessions
//! (`enrollment.session-runtime = "guest"`), every session runs in a guest of
//! its own. The host keeps the executor's identity (its SVID, the gateway
//! connection, the command journal); the guest holds only what its one session
//! needs, delivered as a [`SessionBundle`]. The host reaches the guest, and the
//! guest never reaches the host (D2): the host opens an SSH session into the
//! guest with a key it minted for that guest alone, runs a fixed command
//! (`ah server guest-runner …`) and exchanges exactly one [`GuestRequest`] and
//! one [`GuestReply`] on that session's standard input and output. Nothing
//! travels through a shell, and no file is staged on the host.
//!
//! # Framing
//!
//! The same 4-byte little-endian length plus JSON body as the pull-RPC frames
//! ([`crate::write_message`], [`crate::read_message`], bounded by
//! [`crate::MAX_MESSAGE_BYTES`]).
//!
//! # Versioning
//!
//! The host's `ah` and the guest image's `ah` are built separately (the runner
//! is baked into the guest image), so the first exchange with every new guest
//! is [`GuestRequest::Hello`]: the guest answers its own
//! [`GUEST_PROTOCOL_VERSION`], and a host that does not speak it tears the
//! guest down rather than guess ([`check_protocol`],
//! [`GUEST_PROTOCOL_MISMATCH_CODE`]).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{
    AgentCredentialEnv, AgentCredentialFile, PullRpcError, PullRpcRequest, PullRpcResponse,
};

/// The guest-session protocol version this build speaks. A host and a guest
/// talk only when both speak the same one ([`check_protocol`]).
pub const GUEST_PROTOCOL_VERSION: u32 = 1;

/// The error a guest-mode executor answers for a request it never serves on
/// the host and cannot yet forward into a guest: a branch verb (it names no
/// session), `ExecuteOperation` and `ResumeAgent` (until Batch K2c-4). A
/// redelivery is refused the same way, so the gateway treats it as terminal.
pub const GUEST_SESSION_UNSUPPORTED_CODE: &str = "guest_session_unsupported";

/// The error a host configured to run every session in a guest answers when
/// its guest runtime is not usable: it refuses the session rather than run it
/// on the host (`enrollment.session-runtime = "guest"`, fail closed).
pub const GUEST_RUNTIME_UNAVAILABLE_CODE: &str = "guest_runtime_unavailable";

/// The error a guest runner answers for a request that names another session
/// than the one its bundle was installed for, or none.
pub const GUEST_SESSION_MISMATCH_CODE: &str = "guest_session_mismatch";

/// The error a host answers when the guest speaks another guest-protocol
/// version ([`GUEST_PROTOCOL_VERSION`]); the guest is torn down.
pub const GUEST_PROTOCOL_MISMATCH_CODE: &str = "guest_protocol_mismatch";

/// The error a guest-mode executor answers for a session-scoped request whose
/// session has no guest on this host (never launched here, already ended, or
/// past its deadline). Nothing is served on the host in its place.
pub const GUEST_SESSION_NOT_FOUND_CODE: &str = "guest_session_not_found";

/// One request from the host to a session's guest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "guest_request", rename_all = "snake_case")]
pub enum GuestRequest {
    /// The version handshake: the first exchange with a new guest. Answered
    /// by [`GuestReply::Hello`] even before a bundle is installed.
    Hello { protocol: u32 },
    /// A session-scoped pull-RPC, forwarded unchanged except that an
    /// `ExecuteAgent` carries no credential (the runner takes them from its
    /// bundle). Answered by [`GuestReply::Rpc`]. Boxed: a request is by far the
    /// largest message, the others are a few bytes.
    Rpc(Box<PullRpcRequest>),
    /// A fresh recording-upload token for the bundle's session, pushed by the
    /// host before the current one expires. The guest cannot ask the hub for
    /// one itself: it holds no identity. Answered by [`GuestReply::Ack`].
    RefreshRecordingToken(GuestRecordingToken),
    /// What the runner is doing. Answered by [`GuestReply::Status`].
    Status,
    /// Stop the runner (the host is tearing the guest down). Answered by
    /// [`GuestReply::Ack`].
    Shutdown,
    /// Apply the session's starting-point delta inside the guest (D10, Batch
    /// K2c-2): `delta` is an `ah_workspace_delta::WorkspaceDelta` (VCS-tracked
    /// files only), applied through `ah-repo` to the repository at
    /// `workspace_path`, which the guest's image holds at the delta's
    /// ancestor. Sent by the provisioner once the guest answers, before the
    /// bundle; answered by the guest's `call` itself (no runner needed) with
    /// [`GuestReply::Ack`], or [`GuestReply::Refused`] when it does not apply
    /// cleanly. Nothing is mounted from the host.
    ApplyStartingPoint {
        workspace_path: String,
        delta: serde_json::Value,
    },
}

impl GuestRequest {
    /// Stable name for logs.
    pub fn name(&self) -> &'static str {
        match self {
            GuestRequest::Hello { .. } => "hello",
            GuestRequest::Rpc(_) => "rpc",
            GuestRequest::RefreshRecordingToken(_) => "refresh_recording_token",
            GuestRequest::Status => "status",
            GuestRequest::Shutdown => "shutdown",
            GuestRequest::ApplyStartingPoint { .. } => "apply_starting_point",
        }
    }
}

/// One reply from a session's guest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "guest_reply", rename_all = "snake_case")]
pub enum GuestReply {
    /// The guest's protocol version and the version of its `ah`.
    Hello { protocol: u32, ah_version: String },
    /// The forwarded pull-RPC's response.
    Rpc(PullRpcResponse),
    /// The runner's state.
    Status(GuestStatus),
    /// The request was applied.
    Ack,
    /// The request was refused before anything ran.
    Refused(PullRpcError),
}

/// What a guest runner reports about itself ([`GuestRequest::Status`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuestStatus {
    /// The session the installed bundle is for; `None` before one is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Whether the persistent runner is serving.
    pub serving: bool,
    /// When the recording-upload token the runner holds expires (Unix
    /// seconds), when it holds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_token_expires_at: Option<i64>,
}

/// A recording-upload token for the bundle's session, as the hub issued it to
/// the host over the host's own SVID-authenticated connection.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuestRecordingToken {
    pub token: String,
    /// Unix seconds; `None` when the issuer did not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl fmt::Debug for GuestRecordingToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestRecordingToken")
            .field(
                "token",
                &format_args!("<redacted:{} bytes>", self.token.len()),
            )
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Everything a guest needs to run its one session (D2), written by
/// `ah server guest-runner install-bundle` to the guest's tmpfs
/// (`/run/ah-guest/bundle.json`, mode 0600) and never to the host's disk.
///
/// It holds only credentials scoped to its own session, each short-lived and
/// bound to it: the credentials the host redeemed for the session's
/// `ExecuteAgent` over its own connection (the task-scoped SDK token among
/// them), the recording-upload token, and the Extras bundle. It never holds
/// the executor's SVID, its key or the executor credential key.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionBundle {
    /// The guest-protocol version the bundle was built for.
    pub protocol: u32,
    /// The one session this guest serves; the runner refuses every request
    /// that names another ([`GUEST_SESSION_MISMATCH_CODE`]).
    pub session_id: String,
    /// The session's hard deadline (Unix seconds): the guest is torn down past
    /// it even if no `EndSession` arrives (D5 as a backstop, D8).
    pub deadline_unix: i64,
    /// The hub's REST base URL the guest uploads its recording to, directly
    /// (D7: the guest keeps ordinary egress, but no route to the host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    /// The session's recording-upload token, when the hub issued one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_token: Option<GuestRecordingToken>,
    /// Credential environment the session's agent runs with (redeemed by the
    /// host; includes the task-scoped `AH_SDK_TOKEN` when the run has one).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_env: Vec<AgentCredentialEnv>,
    /// Credential files installed into the agent's home before it runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_files: Vec<AgentCredentialFile>,
    /// The Extras bundle (`AH_EXTRAS_BUNDLE_BASE64`) the host daemon would have
    /// given an agent it ran itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extras_bundle_base64: Option<String>,
}

impl fmt::Debug for SessionBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionBundle")
            .field("protocol", &self.protocol)
            .field("session_id", &self.session_id)
            .field("deadline_unix", &self.deadline_unix)
            .field("server_url", &self.server_url)
            .field("recording_token", &self.recording_token)
            .field("credential_env", &self.credential_env)
            .field("credential_files", &self.credential_files)
            .field(
                "extras_bundle_base64",
                &self
                    .extras_bundle_base64
                    .as_ref()
                    .map(|bundle| format!("<redacted:{} bytes>", bundle.len())),
            )
            .finish()
    }
}

impl SessionBundle {
    /// Check the bundle before a runner installs it: this build's protocol, a
    /// session id that is a safe path component (the runner keys files by it),
    /// and credential files that stay below the agent's home.
    pub fn validate(&self) -> Result<(), PullRpcError> {
        check_protocol(self.protocol)?;
        if !is_safe_session_component(&self.session_id) {
            return Err(PullRpcError::bad_request(format!(
                "session bundle: session id '{}' is not a safe path component",
                self.session_id
            )));
        }
        for file in &self.credential_files {
            let path = std::path::Path::new(&file.relative_path);
            let escapes = path.is_absolute()
                || path
                    .components()
                    .any(|component| !matches!(component, std::path::Component::Normal(_)));
            if file.relative_path.is_empty() || escapes {
                return Err(PullRpcError::bad_request(format!(
                    "session bundle: credential file '{}' is not a relative path below the \
                     agent's home",
                    file.relative_path
                )));
            }
        }
        Ok(())
    }

    /// Whether `request` is for this bundle's session: it names one, and it is
    /// this one. A request that names none (a branch verb, the executor
    /// itself) is never a guest's.
    pub fn admits(&self, request: &PullRpcRequest) -> Result<(), PullRpcError> {
        match request.session_id() {
            Some(session_id) if session_id == self.session_id => Ok(()),
            Some(other) => Err(guest_session_mismatch(format!(
                "this guest serves session '{}', not '{other}'",
                self.session_id
            ))),
            None => Err(guest_session_mismatch(format!(
                "this guest serves session '{}'; {} names no session",
                self.session_id,
                request.method_name()
            ))),
        }
    }
}

/// Refuse a peer that speaks another guest-protocol version.
pub fn check_protocol(peer: u32) -> Result<(), PullRpcError> {
    if peer == GUEST_PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(PullRpcError {
            code: GUEST_PROTOCOL_MISMATCH_CODE.to_string(),
            message: format!(
                "the guest speaks guest-protocol version {peer}; this host speaks \
                 {GUEST_PROTOCOL_VERSION}"
            ),
        })
    }
}

/// A [`GUEST_SESSION_MISMATCH_CODE`] error.
pub fn guest_session_mismatch(detail: impl Into<String>) -> PullRpcError {
    PullRpcError {
        code: GUEST_SESSION_MISMATCH_CODE.to_string(),
        message: detail.into(),
    }
}

/// A [`GUEST_SESSION_UNSUPPORTED_CODE`] error.
pub fn guest_session_unsupported(detail: impl Into<String>) -> PullRpcError {
    PullRpcError {
        code: GUEST_SESSION_UNSUPPORTED_CODE.to_string(),
        message: detail.into(),
    }
}

/// A [`GUEST_RUNTIME_UNAVAILABLE_CODE`] error.
pub fn guest_runtime_unavailable(detail: impl Into<String>) -> PullRpcError {
    PullRpcError {
        code: GUEST_RUNTIME_UNAVAILABLE_CODE.to_string(),
        message: detail.into(),
    }
}

/// A [`GUEST_SESSION_NOT_FOUND_CODE`] error.
pub fn guest_session_not_found(detail: impl Into<String>) -> PullRpcError {
    PullRpcError {
        code: GUEST_SESSION_NOT_FOUND_CODE.to_string(),
        message: detail.into(),
    }
}

/// Whether `session_id` can name a file or directory: non-empty, at most 128
/// bytes, ASCII letters, digits, `-`, `_` and `.`, and not `.` or `..`.
pub fn is_safe_session_component(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 128
        && session_id != "."
        && session_id != ".."
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// The guest-protocol error codes a redelivery would be refused with again:
/// the gateway records them as terminal rather than retry them.
pub const TERMINAL_GUEST_CODES: &[&str] = &[
    GUEST_SESSION_UNSUPPORTED_CODE,
    GUEST_RUNTIME_UNAVAILABLE_CODE,
    GUEST_SESSION_MISMATCH_CODE,
    GUEST_PROTOCOL_MISMATCH_CODE,
    GUEST_SESSION_NOT_FOUND_CODE,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CodecError, MAX_MESSAGE_BYTES, read_message, write_message};

    fn bundle() -> SessionBundle {
        SessionBundle {
            protocol: GUEST_PROTOCOL_VERSION,
            session_id: "session-a".to_string(),
            deadline_unix: 1_900_000_000,
            server_url: Some("https://hub.example".to_string()),
            recording_token: Some(GuestRecordingToken {
                token: "recording-secret".to_string(),
                expires_at: Some(1_800_000_000),
            }),
            credential_env: vec![AgentCredentialEnv {
                name: "AH_SDK_TOKEN".to_string(),
                value: "sdk-secret".to_string(),
            }],
            credential_files: vec![AgentCredentialFile {
                relative_path: ".config/agent/auth.json".to_string(),
                contents_utf8: "file-secret".to_string(),
            }],
            extras_bundle_base64: Some("ZXh0cmFz".to_string()),
        }
    }

    #[tokio::test]
    async fn every_guest_message_round_trips_through_the_frame_codec() {
        let requests = vec![
            GuestRequest::Hello {
                protocol: GUEST_PROTOCOL_VERSION,
            },
            GuestRequest::Rpc(Box::new(PullRpcRequest::GetSessionDiff {
                session_id: "session-a".to_string(),
            })),
            GuestRequest::RefreshRecordingToken(GuestRecordingToken {
                token: "t".to_string(),
                expires_at: None,
            }),
            GuestRequest::Status,
            GuestRequest::Shutdown,
        ];
        for request in requests {
            let mut buf = Vec::new();
            write_message(&mut buf, &request).await.expect("encode");
            let decoded: GuestRequest = read_message(&mut buf.as_slice()).await.expect("decode");
            assert_eq!(decoded, request, "{}", request.name());
        }
        let replies = vec![
            GuestReply::Hello {
                protocol: GUEST_PROTOCOL_VERSION,
                ah_version: "1.2.3".to_string(),
            },
            GuestReply::Rpc(PullRpcResponse::Ack),
            GuestReply::Status(GuestStatus {
                session_id: Some("session-a".to_string()),
                serving: true,
                recording_token_expires_at: Some(5),
            }),
            GuestReply::Ack,
            GuestReply::Refused(guest_session_mismatch("x")),
        ];
        for reply in replies {
            let mut buf = Vec::new();
            write_message(&mut buf, &reply).await.expect("encode");
            let decoded: GuestReply = read_message(&mut buf.as_slice()).await.expect("decode");
            assert_eq!(decoded, reply);
        }
        let mut buf = Vec::new();
        write_message(&mut buf, &bundle()).await.expect("encode bundle");
        let decoded: SessionBundle = read_message(&mut buf.as_slice()).await.expect("decode");
        assert_eq!(decoded, bundle());
    }

    #[test]
    fn a_peer_on_another_protocol_version_is_refused() {
        assert!(check_protocol(GUEST_PROTOCOL_VERSION).is_ok());
        let refused = check_protocol(GUEST_PROTOCOL_VERSION + 1).expect_err("mismatch");
        assert_eq!(refused.code, GUEST_PROTOCOL_MISMATCH_CODE);
        let mut stale = bundle();
        stale.protocol = 0;
        assert_eq!(
            stale.validate().expect_err("stale bundle").code,
            GUEST_PROTOCOL_MISMATCH_CODE
        );
    }

    #[tokio::test]
    async fn an_oversized_frame_is_refused_before_it_is_read() {
        let mut frame = ((MAX_MESSAGE_BYTES + 1) as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(b"{}");
        let decoded = read_message::<_, GuestRequest>(&mut frame.as_slice()).await;
        assert!(
            matches!(decoded, Err(CodecError::TooLarge(_))),
            "{decoded:?}"
        );
        let huge = GuestRequest::RefreshRecordingToken(GuestRecordingToken {
            token: "x".repeat(MAX_MESSAGE_BYTES + 1),
            expires_at: None,
        });
        let mut sink = Vec::new();
        assert!(matches!(
            write_message(&mut sink, &huge).await,
            Err(CodecError::TooLarge(_))
        ));
    }

    #[test]
    fn a_bundle_admits_only_its_own_session() {
        let bundle = bundle();
        assert!(
            bundle
                .admits(&PullRpcRequest::GetSessionDiff {
                    session_id: "session-a".to_string()
                })
                .is_ok()
        );
        let other = bundle
            .admits(&PullRpcRequest::GetSessionDiff {
                session_id: "session-b".to_string(),
            })
            .expect_err("another session");
        assert_eq!(other.code, GUEST_SESSION_MISMATCH_CODE);
        let none = bundle
            .admits(&PullRpcRequest::ListBranches {
                workspace_path: None,
            })
            .expect_err("no session");
        assert_eq!(none.code, GUEST_SESSION_MISMATCH_CODE);
    }

    #[test]
    fn a_bundle_debug_rendering_holds_no_secret() {
        let rendered = format!("{:?}", bundle());
        for secret in ["recording-secret", "sdk-secret", "file-secret", "ZXh0cmFz"] {
            assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
        }
    }

    #[test]
    fn a_bundle_with_an_unsafe_session_or_credential_path_is_refused() {
        let mut unsafe_session = bundle();
        unsafe_session.session_id = "../escape".to_string();
        assert!(unsafe_session.validate().is_err());
        for path in ["/etc/passwd", "../x", "a/../../x", ""] {
            let mut escaping = bundle();
            escaping.credential_files[0].relative_path = path.to_string();
            assert!(escaping.validate().is_err(), "{path}");
        }
        assert!(bundle().validate().is_ok());
    }
}
