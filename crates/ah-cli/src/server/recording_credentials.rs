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
//!
//! # Where a recording's credential comes from ([`RecordingCredentialSource`])
//!
//! Who asks the hub depends on where the session runs (Batch K2c,
//! `specs/Executor-Enrollment.md` §3.1.1, D2 and D7):
//!
//! - **On the host** ([`FleetRecordingCredentials`]): the daemon that holds the
//!   enrollment asks over its own SVID-authenticated connection, and asks
//!   again when the hub refuses an expired token.
//! - **In a session's guest** ([`BundleRecordingCredentials`]): the guest holds
//!   no identity and has no route to the host or the gateway. Its first token
//!   arrives in the session bundle, and the host pushes each fresh one before
//!   the current one expires (`GuestRequest::RefreshRecordingToken`); a
//!   refused token is renewed by waiting for the next pushed one, never by
//!   asking anyone.

use std::sync::Arc;
use std::time::Duration;

use ah_connectivity::control_messages::{
    ControlMessage, IssueChatHistoryImportToken, IssueRecordingUploadToken,
    IssueSessionImportToken, RecordingUploadTokenIssued,
};
use ah_executor_control_proto::guest::GuestRecordingToken;
use ah_rest_client::{AuthMethod, CredentialRenewal};
use tokio::sync::{Mutex, RwLock, watch};
use tracing::{debug, warn};

use crate::server::enrollment_pool::LiveConnection;

/// How long one token request may take before it counts as failed.
const TOKEN_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// How often a request that failed in transport (not refused) is tried.
const TOKEN_REQUEST_ATTEMPTS: u32 = 3;

/// The largest answer a token request reads.
const TOKEN_ANSWER_MAX_BYTES: usize = 64 * 1024;

/// One session's recording-upload credential: the token presented first, and
/// (as a [`CredentialRenewal`]) how a refused one is replaced.
#[async_trait::async_trait]
pub trait SessionRecordingCredentials: CredentialRenewal {
    /// The token to present first. `None` (logged) when there is none, in which
    /// case the upload proceeds without one and the hub's refusal ends it.
    async fn initial(&self) -> Option<AuthMethod>;
}

/// Where the recording-upload credentials of the sessions an executor (or a
/// session's guest) runs come from. See the module documentation.
pub trait RecordingCredentialSource: Send + Sync {
    /// The credential of one session.
    fn for_session(&self, session_id: &str) -> Arc<dyn SessionRecordingCredentials>;
}

/// Issues a session's recording-upload token for its guest (Batch K2c): the
/// guest cannot ask the hub itself. The production issuer is the
/// enrollment's [`FleetRecordingCredentials`]; tests substitute their own.
#[async_trait::async_trait]
pub trait GuestRecordingTokenIssuer: Send + Sync {
    /// A fresh token for `session_id`.
    async fn issue(&self, session_id: &str) -> Result<GuestRecordingToken, String>;
}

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
    pub fn session_credential(&self, session_id: &str) -> Arc<SessionRecordingCredential> {
        Arc::new(SessionRecordingCredential {
            live: self.live.clone(),
            session_id: session_id.to_string(),
            current: Mutex::new(None),
        })
    }
}

impl RecordingCredentialSource for FleetRecordingCredentials {
    fn for_session(&self, session_id: &str) -> Arc<dyn SessionRecordingCredentials> {
        self.session_credential(session_id)
    }
}

#[async_trait::async_trait]
impl GuestRecordingTokenIssuer for FleetRecordingCredentials {
    /// Ask the hub over this enrollment's live connection; the expiry is
    /// computed from the hub's answer.
    async fn issue(&self, session_id: &str) -> Result<GuestRecordingToken, String> {
        let issued = self.session_credential(session_id).issue_raw().await?;
        let expires_at = i64::try_from(issued.expires_in_secs)
            .ok()
            .map(|secs| chrono::Utc::now().timestamp().saturating_add(secs));
        Ok(GuestRecordingToken {
            token: issued.token,
            expires_at,
        })
    }
}

/// How long a guest's renewal waits for the host to push a newer token
/// before it gives up (the upload then stops, as on any refused renewal).
pub const BUNDLE_RENEWAL_WAIT: Duration = Duration::from_secs(300);

/// The recording-upload credential of the one session a guest runs (Batch
/// K2c): the bundle's token, replaced by each token the host pushes
/// ([`Self::refresh`]). A renewal never asks anyone; it waits, bounded, for a
/// token other than the refused one.
pub struct BundleRecordingCredentials {
    session_id: String,
    current: watch::Sender<Option<GuestRecordingToken>>,
    renewal_wait: Duration,
}

impl std::fmt::Debug for BundleRecordingCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BundleRecordingCredentials")
            .field("session_id", &self.session_id)
            .field("expires_at", &self.expires_at())
            .finish_non_exhaustive()
    }
}

impl BundleRecordingCredentials {
    /// The credential of `session_id`, starting from the bundle's token.
    pub fn new(session_id: &str, initial: Option<GuestRecordingToken>) -> Arc<Self> {
        Self::with_renewal_wait(session_id, initial, BUNDLE_RENEWAL_WAIT)
    }

    /// [`Self::new`] with another bound on how long a renewal waits.
    pub fn with_renewal_wait(
        session_id: &str,
        initial: Option<GuestRecordingToken>,
        renewal_wait: Duration,
    ) -> Arc<Self> {
        let (current, _) = watch::channel(initial);
        Arc::new(Self {
            session_id: session_id.to_string(),
            current,
            renewal_wait,
        })
    }

    /// Install a token the host pushed; a renewal waiting for one returns it.
    pub fn refresh(&self, token: GuestRecordingToken) {
        self.current.send_replace(Some(token));
    }

    /// When the current token expires (Unix seconds), when there is one.
    pub fn expires_at(&self) -> Option<i64> {
        self.current.borrow().as_ref().and_then(|token| token.expires_at)
    }

    fn current_method(&self) -> Option<AuthMethod> {
        self.current
            .borrow()
            .as_ref()
            .map(|token| AuthMethod::recording_upload(token.token.clone()))
    }
}

/// [`BundleRecordingCredentials`] seen as one session's credential.
struct BundleSessionCredential {
    bundle: Arc<BundleRecordingCredentials>,
}

#[async_trait::async_trait]
impl SessionRecordingCredentials for BundleSessionCredential {
    async fn initial(&self) -> Option<AuthMethod> {
        self.bundle.current_method()
    }
}

#[async_trait::async_trait]
impl CredentialRenewal for BundleSessionCredential {
    async fn renew(&self, rejected: &AuthMethod) -> Result<AuthMethod, String> {
        let mut receiver = self.bundle.current.subscribe();
        let wait = async {
            loop {
                if let Some(method) = self.bundle.current_method() {
                    if &method != rejected {
                        return Ok(method);
                    }
                }
                if receiver.changed().await.is_err() {
                    return Err("the guest's recording credential is gone".to_string());
                }
            }
        };
        match tokio::time::timeout(self.bundle.renewal_wait, wait).await {
            Ok(result) => result,
            Err(_) => Err(format!(
                "the host pushed no newer recording-upload token for session {} within {}s",
                self.bundle.session_id,
                self.bundle.renewal_wait.as_secs()
            )),
        }
    }
}

/// A credential for a session this guest does not run: it has no token and
/// renews none.
struct NoRecordingCredential;

#[async_trait::async_trait]
impl SessionRecordingCredentials for NoRecordingCredential {
    async fn initial(&self) -> Option<AuthMethod> {
        None
    }
}

#[async_trait::async_trait]
impl CredentialRenewal for NoRecordingCredential {
    async fn renew(&self, _rejected: &AuthMethod) -> Result<AuthMethod, String> {
        Err("this guest holds no recording credential for that session".to_string())
    }
}

/// A guest's credential source: the one bundle's session, and nothing else.
#[derive(Clone)]
pub struct BundleRecordingSource(pub Arc<BundleRecordingCredentials>);

impl RecordingCredentialSource for BundleRecordingSource {
    fn for_session(&self, session_id: &str) -> Arc<dyn SessionRecordingCredentials> {
        if session_id == self.0.session_id {
            Arc::new(BundleSessionCredential {
                bundle: self.0.clone(),
            })
        } else {
            warn!(
                component = "recording-credentials",
                session_id = %session_id,
                bundle_session = %self.0.session_id,
                "a recording for another session than the guest's bundle has no credential"
            );
            Arc::new(NoRecordingCredential)
        }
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

#[async_trait::async_trait]
impl SessionRecordingCredentials for SessionRecordingCredential {
    /// Request a token now. `None` (logged) when the hub issued none — no
    /// session secret, the session is not placed here, or the connection is
    /// down — in which case the upload proceeds without one and the hub's
    /// refusal ends it.
    async fn initial(&self) -> Option<AuthMethod> {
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
}

impl SessionRecordingCredential {
    async fn issue(&self) -> Result<AuthMethod, String> {
        self.issue_raw().await.map(|issued| AuthMethod::recording_upload(issued.token))
    }

    async fn issue_raw(&self) -> Result<RecordingUploadTokenIssued, String> {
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
                Ok(Ok(Ok(issued))) => {
                    debug!(
                        component = "recording-credentials",
                        session_id = %self.session_id,
                        "received a recording-upload token"
                    );
                    return Ok(issued);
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
) -> Result<Result<RecordingUploadTokenIssued, String>, String> {
    let message = ControlMessage::IssueRecordingUploadToken(IssueRecordingUploadToken {
        session_id: session_id.to_string(),
    });
    Ok(
        exchange_token_request(conn, &message).await?.map_err(|code| {
            format!("the hub refused a recording-upload token for session {session_id} ({code})")
        }),
    )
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
    request_unbound_token(
        live,
        &ControlMessage::IssueSessionImportToken(IssueSessionImportToken::default()),
        "session-import",
    )
    .await
}

/// Ask the hub, over the enrollment's live connection `live`, for a
/// recording-upload token with the `chat_history_import` scope
/// ([`IssueChatHistoryImportToken`], `specs/Hub-Synced-Session-Search.md` §
/// "How a device obtains the import token"), which `ah chat-history sync`
/// obtains through the enrollment daemon's `chat-import-token` control
/// request.
///
/// A transport failure (or no live connection yet) is tried
/// [`TOKEN_REQUEST_ATTEMPTS`] times; the gateway's refusal is final.
///
/// # Errors
///
/// The refusal, or the last transport failure, as a message.
pub async fn request_chat_history_import_token(
    live: &RwLock<Option<LiveConnection>>,
) -> Result<RecordingUploadTokenIssued, String> {
    request_unbound_token(
        live,
        &ControlMessage::IssueChatHistoryImportToken(IssueChatHistoryImportToken::default()),
        "chat-history import",
    )
    .await
}

/// Send `message`, a request for a token that names no session, over the
/// enrollment's live connection `live`, trying a transport failure (or no
/// live connection yet) [`TOKEN_REQUEST_ATTEMPTS`] times; the gateway's
/// refusal is final. `what` names the token in the messages.
async fn request_unbound_token(
    live: &RwLock<Option<LiveConnection>>,
    message: &ControlMessage,
    what: &str,
) -> Result<RecordingUploadTokenIssued, String> {
    let mut last_failure = String::new();
    for attempt in 1..=TOKEN_REQUEST_ATTEMPTS {
        let conn = live.read().await.as_ref().map(|live| live.conn.clone());
        match conn {
            None => last_failure = "this executor has no live connection to its hub".to_string(),
            Some(conn) => {
                match tokio::time::timeout(
                    TOKEN_REQUEST_TIMEOUT,
                    exchange_token_request(&conn, message),
                )
                .await
                {
                    Ok(Ok(Ok(issued))) => return Ok(issued),
                    Ok(Ok(Err(code))) => {
                        return Err(format!("the hub refused a {what} token ({code})"));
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
    Err(format!("could not obtain a {what} token: {last_failure}"))
}
