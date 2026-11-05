// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor half of the recording-upload credential
//! (Self-Hosted-Fleet.md §3.5, "The executor's recording credential").
//!
//! A session placed on this executor uploads its recording to the hub's REST
//! API. The executor does not hold a REST credential of the user's and must
//! not; what it holds is its enrollment, and its fleet connection to the hub
//! is authenticated with the enrollment's SVID. Over that connection the
//! executor asks for a token scoped to one session
//! ([`ah_connectivity::control_messages::IssueRecordingUploadToken`]); the
//! gateway issues one only for a session it placed on this executor. The
//! recording uploader presents it as `Authorization: AhRecordingToken`, and
//! asks again (through [`ah_rest_client::CredentialRenewal`]) when the hub
//! refuses an expired one.
//!
//! The connection is read from the enrollment's live slot at each request, so
//! a session that outlives a reconnect (or a hub restart) asks over the
//! connection that is current then.

use std::sync::Arc;
use std::time::Duration;

use ah_connectivity::control_messages::{
    ControlMessage, IssueRecordingUploadToken, IssueSessionImportToken, RecordingUploadTokenIssued,
};
use ah_rest_client::{AuthMethod, CredentialRenewal};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, warn};

use crate::server::enrollment_pool::LiveConnection;

/// How long one token request may take before it counts as failed.
const TOKEN_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// How often a request that failed in transport (not refused) is tried.
const TOKEN_REQUEST_ATTEMPTS: u32 = 3;

/// The largest answer a token request reads.
const TOKEN_ANSWER_MAX_BYTES: usize = 64 * 1024;

/// Recording-upload credentials for the sessions of one enrollment.
#[derive(Clone)]
pub struct FleetRecordingCredentials {
    live: Arc<RwLock<Option<LiveConnection>>>,
}

impl std::fmt::Debug for FleetRecordingCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetRecordingCredentials").finish_non_exhaustive()
    }
}

impl FleetRecordingCredentials {
    /// Credentials requested over the enrollment's live connection slot.
    pub fn new(live: Arc<RwLock<Option<LiveConnection>>>) -> Self {
        Self { live }
    }

    /// The credential of one session.
    pub fn for_session(&self, session_id: &str) -> Arc<SessionRecordingCredential> {
        Arc::new(SessionRecordingCredential {
            live: self.live.clone(),
            session_id: session_id.to_string(),
            current: Mutex::new(None),
        })
    }
}

/// One session's recording-upload credential: requested on first use and
/// re-requested when the hub refuses it.
pub struct SessionRecordingCredential {
    live: Arc<RwLock<Option<LiveConnection>>>,
    session_id: String,
    /// The token last issued, so concurrent refusals of one token renew once.
    current: Mutex<Option<AuthMethod>>,
}

impl SessionRecordingCredential {
    /// Request a token now. `None` (logged) when the hub issued none — no
    /// session secret, the session is not placed here, or the connection is
    /// down — in which case the upload proceeds without one and the hub's
    /// refusal ends it.
    pub async fn initial(&self) -> Option<AuthMethod> {
        match self.issue().await {
            Ok(method) => {
                *self.current.lock().await = Some(method.clone());
                Some(method)
            }
            Err(reason) => {
                warn!(
                    component = "recording-credentials",
                    session_id = %self.session_id,
                    reason = %reason,
                    "the hub issued no recording-upload token; the recording may stay on this executor"
                );
                None
            }
        }
    }

    async fn issue(&self) -> Result<AuthMethod, String> {
        let mut last_failure = String::new();
        for attempt in 1..=TOKEN_REQUEST_ATTEMPTS {
            let conn = self.live.read().await.as_ref().map(|live| live.conn.clone());
            let Some(conn) = conn else {
                last_failure = "this executor has no live connection to its hub".to_string();
                tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
                continue;
            };
            match tokio::time::timeout(
                TOKEN_REQUEST_TIMEOUT,
                request_token(&conn, &self.session_id),
            )
            .await
            {
                Ok(Ok(Ok(token))) => {
                    debug!(
                        component = "recording-credentials",
                        session_id = %self.session_id,
                        "received a recording-upload token"
                    );
                    return Ok(AuthMethod::recording_upload(token));
                }
                // A refusal is the hub's answer; asking again cannot change it.
                Ok(Ok(Err(refused))) => return Err(refused),
                Ok(Err(transport)) => last_failure = transport,
                Err(_) => {
                    last_failure = format!("no answer within {}s", TOKEN_REQUEST_TIMEOUT.as_secs());
                }
            }
            if attempt < TOKEN_REQUEST_ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
            }
        }
        Err(format!(
            "could not obtain a recording-upload token: {last_failure}"
        ))
    }
}

#[async_trait::async_trait]
impl CredentialRenewal for SessionRecordingCredential {
    async fn renew(&self, rejected: &AuthMethod) -> Result<AuthMethod, String> {
        let mut current = self.current.lock().await;
        // Another request already replaced the refused token.
        if let Some(method) = current.as_ref() {
            if method != rejected {
                return Ok(method.clone());
            }
        }
        let method = self.issue().await?;
        *current = Some(method.clone());
        Ok(method)
    }
}

/// Ask the gateway at the other end of `conn` for `session_id`'s token.
///
/// The outer `Err` is a transport failure (worth retrying); the inner one is
/// the gateway's refusal.
async fn request_token(
    conn: &quinn::Connection,
    session_id: &str,
) -> Result<Result<String, String>, String> {
    let message = ControlMessage::IssueRecordingUploadToken(IssueRecordingUploadToken {
        session_id: session_id.to_string(),
    });
    Ok(exchange_token_request(conn, &message)
        .await?
        .map(|issued| issued.token)
        .map_err(|code| {
            format!("the hub refused a recording-upload token for session {session_id} ({code})")
        }))
}

/// Send one token request (`message`) on a fresh bidirectional stream of
/// `conn` and read the gateway's answer: the issued token, or the refusal's
/// code. The outer `Err` is a transport failure.
async fn exchange_token_request(
    conn: &quinn::Connection,
    message: &ControlMessage,
) -> Result<Result<RecordingUploadTokenIssued, String>, String> {
    let (mut send, mut recv) =
        conn.open_bi().await.map_err(|err| format!("open a token stream: {err}"))?;
    let encoded =
        serde_json::to_vec(message).map_err(|err| format!("encode the token request: {err}"))?;
    send.write_all(&encoded)
        .await
        .map_err(|err| format!("send the token request: {err}"))?;
    send.finish().map_err(|err| format!("finish the token request: {err}"))?;
    let answer = recv
        .read_to_end(TOKEN_ANSWER_MAX_BYTES)
        .await
        .map_err(|err| format!("read the token answer: {err}"))?;
    match serde_json::from_slice::<ControlMessage>(&answer)
        .map_err(|err| format!("decode the token answer: {err}"))?
    {
        ControlMessage::RecordingUploadTokenIssued(issued) => Ok(Ok(issued)),
        ControlMessage::RecordingUploadTokenRefused(refused) => Ok(Err(refused.code)),
        other => Err(format!(
            "unexpected answer {:?}",
            std::mem::discriminant(&other)
        )),
    }
}

/// Ask the hub, over the enrollment's live connection `live`, for a
/// recording-upload token with the `session_import` scope
/// ([`IssueSessionImportToken`], Fleet-Session-Archive.md §3
/// "Authentication"), which `ah session import --upload` obtains through the
/// enrollment daemon's `import-token` control request.
///
/// A transport failure (or no live connection yet) is tried
/// [`TOKEN_REQUEST_ATTEMPTS`] times; the gateway's refusal is final.
///
/// # Errors
///
/// The refusal, or the last transport failure, as a message.
pub async fn request_session_import_token(
    live: &RwLock<Option<LiveConnection>>,
) -> Result<RecordingUploadTokenIssued, String> {
    let message = ControlMessage::IssueSessionImportToken(IssueSessionImportToken::default());
    let mut last_failure = String::new();
    for attempt in 1..=TOKEN_REQUEST_ATTEMPTS {
        let conn = live.read().await.as_ref().map(|live| live.conn.clone());
        match conn {
            None => last_failure = "this executor has no live connection to its hub".to_string(),
            Some(conn) => {
                match tokio::time::timeout(
                    TOKEN_REQUEST_TIMEOUT,
                    exchange_token_request(&conn, &message),
                )
                .await
                {
                    Ok(Ok(Ok(issued))) => return Ok(issued),
                    Ok(Ok(Err(code))) => {
                        return Err(format!("the hub refused a session-import token ({code})"));
                    }
                    Ok(Err(transport)) => last_failure = transport,
                    Err(_) => {
                        last_failure =
                            format!("no answer within {}s", TOKEN_REQUEST_TIMEOUT.as_secs());
                    }
                }
            }
        }
        if attempt < TOKEN_REQUEST_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt))).await;
        }
    }
    Err(format!(
        "could not obtain a session-import token: {last_failure}"
    ))
}
