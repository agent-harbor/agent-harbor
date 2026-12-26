// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device relay: the device side of a remote-proxy launch
//! (`specs/Remote-LLM-Proxy-Launch.md` § Client side; decisions Q6, Q8 and Q15 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! `llm-api-proxy raw-tls-mitm-launch --remote-proxy URL ...` binds a loopback
//! listener that the agent reaches through `HTTPS_PROXY`, and starts the agent
//! with that variable and the process-scoped trust environment pointing at the
//! remote proxy's verified CA certificate. The relay itself:
//!
//! - **holds no CA and terminates no TLS.** It speaks plain HTTP proxy
//!   (`CONNECT`, RFC 9110 §9.3.6) to the agent on loopback and forwards the
//!   tunnel's bytes unchanged; the agent's TLS session ends at the remote
//!   proxy, which intercepts it with a leaf signed by its name-constrained CA.
//! - **adds the device credential itself.** For a provider host (one of
//!   [`ah_domain_types::remote_proxy_intercept_hosts`], the same set the
//!   remote route table and the CA's name constraints come from) it opens a
//!   TLS connection to the remote proxy that trusts **only** the verified CA,
//!   and sends `CONNECT host:port` with
//!   `Proxy-Authorization: Basic base64(capture_session_id:token)` (Q15). Any
//!   `Proxy-Authorization` the agent sent is dropped, never forwarded. The
//!   agent never holds the token: not in its environment, its argv or any file
//!   (Q6). Google's OAuth and API hosts
//!   ([`ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS`]) are forwarded
//!   only when the launcher names them (`--remote-proxy-session-host`), for
//!   a session whose placeholder login needs them (decision Q32).
//! - **tunnels every other `CONNECT` target locally** (Q8): the remote proxy
//!   refuses non-provider targets, so the agent's other HTTPS traffic must not
//!   traverse it.
//! - **serves nothing else.** A request that is not `CONNECT` is answered
//!   `405` (`remote_relay_connect_only`).
//! - **runs the session's credential shim** when the launcher asks for one
//!   (`--remote-proxy-credential-shim-*`, [`super::shim_link`]): a task of
//!   this process, which `ah agent start` runs in the agent's place, so the
//!   shim has the agent's user, sandbox and configuration root, starts
//!   before the agent and ends with it. Its channel is a connection of its
//!   own to the remote proxy ([`ShimLink`]); a guest relay has none.
//!
//! A **guest relay** ([`DeviceRelay::bind_for_guest`]; RLP-AREQ5,
//! `specs/Remote-LLM-Proxy-Launch.md` § Devcontainer and VM guests, decisions
//! Q63-Q66) is the same relay run by `ah` on the host for one devcontainer or
//! VM guest session, with no child: the guest dials it over its executor's
//! channel to the host's loopback, and every request must present the
//! session's [`GuestAccessKey`] ([`guest_proxy_env`]). Its
//! [`RelayHandle`] ends the listener and every tunnel when the session ends.
//!
//! The credential reaches the relay through a pipe: a named pipe the launcher
//! fills before it starts the relay ([`create_credential_fifo`],
//! [`read_credential_fifo`]). An argument or an environment variable would be
//! readable by every process of the same user (`/proc/<pid>/cmdline`,
//! `/proc/<pid>/environ`), the agent included. The relay drains the pipe and
//! unlinks it before the agent starts, so the agent can neither open nor read
//! it. On Windows the pipe is a named pipe with an owner-only DACL that `ah`
//! serves once (`create_credential_pipe`, `read_credential_pipe`;
//! decision Q97, [`super::credential_pipe`]); both carry the same payload
//! ([`credential_payload_line`]).

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::llm_proxy::LlmProxyUrl;
use base64::Engine as _;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

use super::ca::{self, PublicName};
#[cfg(windows)]
pub use super::credential_pipe::{create_credential_pipe, read_credential_pipe};
use super::relay_dial::{DialError, Dialer, Route};
use super::relay_log::{TunnelEvent, TunnelLog, TunnelRoute};
use super::transient::io_error_class;

/// The largest credential payload accepted on the credential pipe.
pub const MAX_CREDENTIAL_BYTES: usize = 4096;

/// The largest token accepted (the remote listener refuses longer
/// `Proxy-Authorization` values anyway).
const MAX_TOKEN_BYTES: usize = 1024;

/// The largest request or response head the relay reads.
const MAX_HEAD_BYTES: usize = 16 * 1024;

/// The largest error body relayed from the remote proxy to the agent.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// How long a peer may take to send a head, and a dial or handshake may take.
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// The file the verified CA certificate is copied to in the launch's output
/// directory. The agent's trust environment points at this copy, so a change
/// to the device's cache after the check cannot change what the agent trusts.
pub const REMOTE_CA_FILE_NAME: &str = "remote-proxy-ca.pem";

/// The file `ah` writes the launch's capture-session replay to, in the
/// launch's output directory, for `--remote-proxy-capture-session-request`
/// (LRC-AREQ5 of `specs/LLM-Request-Capture.md`).
pub const CAPTURE_SESSION_REQUEST_FILE_NAME: &str = "capture-session-request.json";

/// The shortest time between two capture-session requests of one relay
/// (LRC-AREQ5): a proxy that keeps closing sessions, or refuses to open
/// one, gets at most one request per interval, whatever the agent does.
/// After a failed request the wait doubles, up to
/// [`CAPTURE_SESSION_REOPEN_LONGEST`] (decision Q118).
pub const CAPTURE_SESSION_REOPEN_INTERVAL: Duration = Duration::from_secs(10);

/// The longest wait between two capture-session requests of one relay whose
/// requests keep failing (decision Q118 of `specs/Remote-LLM-Proxy.md`).
pub const CAPTURE_SESSION_REOPEN_LONGEST: Duration = Duration::from_secs(300);

/// How long a relay waits between its capture-session requests (LRC-AREQ5,
/// decision Q118): `first` after a request, and after each failed one twice
/// the wait before, up to `longest`, until a tunnel opens under the session
/// it presents. Production relays use [`ReopenBackoff::default`]; a test
/// shortens it through [`CaptureSessionReplay::with_backoff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReopenBackoff {
    /// The wait after a request, and after the first failed one.
    pub first: Duration,
    /// The longest wait.
    pub longest: Duration,
}

impl Default for ReopenBackoff {
    fn default() -> Self {
        Self {
            first: CAPTURE_SESSION_REOPEN_INTERVAL,
            longest: CAPTURE_SESSION_REOPEN_LONGEST,
        }
    }
}

impl ReopenBackoff {
    /// The wait after a failure that followed a wait of `previous`.
    fn after_failure(self, previous: Duration) -> Duration {
        previous.saturating_mul(2).min(self.longest).max(self.first)
    }
}

/// Whether the proxy's refusal (`status`, JSON `code`) of a tunnel says the
/// capture session the relay presented is closed or unknown, so that a new
/// session can serve the tunnel (LRC-AREQ5).
pub fn refusal_names_an_unusable_capture_session(status: u16, code: &str) -> bool {
    use super::capture::CaptureSessionError;
    status == 403
        && (code == CaptureSessionError::Expired.code()
            || code == CaptureSessionError::Rejected.code())
}

/// The largest capture-session replay file accepted: the request (at most
/// [`super::capture::MAX_CAPTURE_SESSION_REQUEST_BYTES`]) and a placeholder
/// descriptor (about a kilobyte).
const MAX_CAPTURE_SESSION_REPLAY_BYTES: usize =
    super::capture::MAX_CAPTURE_SESSION_REQUEST_BYTES + 8 * 1024;

/// What a relay needs to replace its capture session when the proxy closes
/// it (LRC-AREQ5 of `specs/LLM-Request-Capture.md`): the exact request body
/// the session was opened with, and the placeholder descriptor the proxy
/// answered then (`None`: the account is not a held login). A replacement
/// whose descriptor differs is not used, since the agent's placeholder login
/// was written from the first one. Holds no secret.
///
/// Its file ([`CAPTURE_SESSION_REQUEST_FILE_NAME`]) is one JSON object,
/// `{"request": {...}, "placeholder": {...}}` (`placeholder` omitted when
/// there is none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSessionReplay {
    request: Vec<u8>,
    placeholder: Option<serde_json::Value>,
    /// Not in the file: the relay's own bounds.
    backoff: ReopenBackoff,
}

/// The file form of [`CaptureSessionReplay`].
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureSessionReplayFile {
    request: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placeholder: Option<serde_json::Value>,
}

impl CaptureSessionReplay {
    /// The replay of a session opened with `request` and answered with
    /// `placeholder`. The request is checked with the proxy's own parser, so
    /// a request the proxy would refuse fails here; the error never quotes it.
    pub fn new(
        request: &serde_json::Value,
        placeholder: Option<serde_json::Value>,
    ) -> Result<Self, RelayError> {
        let request = serde_json::to_vec(request)
            .map_err(|_| RelayError::Invalid("the capture-session request is not JSON".into()))?;
        super::capture::CaptureSessions::parse_request(&request).map_err(|error| {
            RelayError::Invalid(format!("the capture-session request: {error}"))
        })?;
        if placeholder.as_ref().is_some_and(|value| !value.is_object()) {
            return Err(RelayError::Invalid(
                "the placeholder descriptor is not a JSON object".into(),
            ));
        }
        Ok(Self {
            request,
            placeholder,
            backoff: ReopenBackoff::default(),
        })
    }

    /// The same replay, sent with `backoff` instead of the default bounds
    /// (for a test that cannot wait minutes; nothing in a launch sets it).
    /// A `longest` shorter than `first` is raised to it, so the wait never
    /// shrinks after a failure (and `Duration::clamp` never sees inverted
    /// bounds).
    pub fn with_backoff(mut self, backoff: ReopenBackoff) -> Self {
        self.backoff = ReopenBackoff {
            first: backoff.first,
            longest: backoff.longest.max(backoff.first),
        };
        self
    }

    /// Parse a replay file's contents.
    pub fn parse(file: &[u8]) -> Result<Self, RelayError> {
        // The serde error is dropped: it could quote the file.
        let parsed: CaptureSessionReplayFile = serde_json::from_slice(file).map_err(|_| {
            RelayError::Invalid(
                "the capture-session replay is not {\"request\", \"placeholder\"} JSON".into(),
            )
        })?;
        Self::new(&parsed.request, parsed.placeholder)
    }

    /// The file's contents, which [`CaptureSessionReplay::parse`] reads back.
    pub fn to_file_bytes(&self) -> Result<Vec<u8>, RelayError> {
        let request = serde_json::from_slice(&self.request)
            .map_err(|_| RelayError::Invalid("the capture-session request is not JSON".into()))?;
        serde_json::to_vec(&CaptureSessionReplayFile {
            request,
            placeholder: self.placeholder.clone(),
        })
        .map_err(|_| RelayError::Invalid("the capture-session replay is not JSON".into()))
    }
}

/// Read the capture-session replay `ah` wrote for the relay
/// ([`CAPTURE_SESSION_REQUEST_FILE_NAME`]). It is read once, before the
/// agent starts, so the agent cannot change what the relay sends later.
pub fn read_capture_session_replay(path: &Path) -> Result<CaptureSessionReplay, RelayError> {
    use std::io::Read as _;
    let limit = MAX_CAPTURE_SESSION_REPLAY_BYTES;
    let invalid = |detail: String| RelayError::Invalid(format!("{}: {detail}", path.display()));
    let file = std::fs::File::open(path).map_err(|error| invalid(error.to_string()))?;
    let mut body = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|error| invalid(error.to_string()))?;
    if body.len() > limit {
        return Err(invalid(format!("larger than {limit} bytes")));
    }
    CaptureSessionReplay::parse(&body).map_err(|error| invalid(error.to_string()))
}

/// Hosts the agent reaches without any proxy (`NO_PROXY`).
const NO_PROXY_HOSTS: &str = "localhost,127.0.0.1,::1";

/// Every way the relay fails. No variant carries the token.
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    /// The credential pipe could not be read or held an invalid payload.
    #[error("device relay credential: {0}")]
    Credential(String),
    /// The remote proxy's CA certificate is not the verified one.
    #[error("remote proxy CA certificate {path}: {detail}")]
    Ca {
        /// The certificate file.
        path: PathBuf,
        /// What was wrong.
        detail: String,
    },
    /// The launch configuration is invalid.
    #[error("device relay: {0}")]
    Invalid(String),
    /// An I/O failure.
    #[error("device relay I/O: {0}")]
    Io(#[from] std::io::Error),
}

/// The device credential the relay presents: the capture session it opened
/// and the device token, and, for a launch with a credential shim, the
/// session's shim key ([`super::shim_link`]). `Debug` never shows any value.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayCredential {
    capture_session_id: String,
    token: String,
    /// The shim key's text, when the launch runs a shim.
    shim_key: Option<String>,
    /// What replaces the session when the proxy closes it (LRC-AREQ5);
    /// `None`: the relay does not re-register. Holds no secret.
    replay: Option<CaptureSessionReplay>,
}

impl std::fmt::Debug for RelayCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayCredential(<redacted>)")
    }
}

/// The wire form of the credential pipe's payload.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialPayload {
    capture_session_id: String,
    token: String,
    #[serde(default)]
    credential_shim_key: Option<String>,
}

/// The longest shim key accepted (`ShimKey::generate` makes 64 hex
/// characters).
const MAX_SHIM_KEY_BYTES: usize = 128;

impl RelayCredential {
    /// A credential for `capture_session_id` and `token`.
    ///
    /// The capture session id becomes the `Basic` user name, so it must not
    /// contain `:` (RFC 7617 §2); it is 1-128 characters of
    /// `[A-Za-z0-9-_.]` (the proxy issues UUIDs). The token is 1-1024
    /// printable ASCII characters without whitespace.
    pub fn new(capture_session_id: String, token: String) -> Result<Self, RelayError> {
        let id_ok = !capture_session_id.is_empty()
            && capture_session_id.len() <= 128
            && capture_session_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if !id_ok {
            return Err(RelayError::Credential(
                "the capture session id must be 1-128 characters of letters, digits, '-', '_' \
                 and '.'"
                    .to_string(),
            ));
        }
        let token_ok = !token.is_empty()
            && token.len() <= MAX_TOKEN_BYTES
            && token.bytes().all(|byte| byte.is_ascii_graphic());
        if !token_ok {
            return Err(RelayError::Credential(
                "the device token must be 1-1024 printable characters without whitespace"
                    .to_string(),
            ));
        }
        Ok(Self {
            capture_session_id,
            token,
            shim_key: None,
            replay: None,
        })
    }

    /// This credential with the session's shim key (1-128 printable
    /// characters without whitespace).
    pub fn with_shim_key(mut self, key: String) -> Result<Self, RelayError> {
        let key_ok = !key.is_empty()
            && key.len() <= MAX_SHIM_KEY_BYTES
            && key.bytes().all(|byte| byte.is_ascii_graphic());
        if !key_ok {
            return Err(RelayError::Credential(
                "the credential shim key must be 1-128 printable characters without whitespace"
                    .to_string(),
            ));
        }
        self.shim_key = Some(key);
        Ok(self)
    }

    /// This credential with the replay of its capture session
    /// ([`CaptureSessionReplay`]), so the relay can open a new session when
    /// the proxy closes this one (LRC-AREQ5 of
    /// `specs/LLM-Request-Capture.md`).
    pub fn with_capture_session_replay(mut self, replay: CaptureSessionReplay) -> Self {
        self.replay = Some(replay);
        self
    }

    /// The session's shim key, when the launcher handed one.
    pub fn shim_key(&self) -> Option<ah_credentials::switch_shim::ShimKey> {
        self.shim_key.clone().map(ah_credentials::switch_shim::ShimKey::from_text)
    }

    /// Parse the credential pipe's payload:
    /// `{"capture_session_id": "...", "token": "..."}`.
    pub fn parse(payload: &[u8]) -> Result<Self, RelayError> {
        if payload.len() > MAX_CREDENTIAL_BYTES {
            return Err(RelayError::Credential(format!(
                "the payload exceeds {MAX_CREDENTIAL_BYTES} bytes"
            )));
        }
        // The serde error is dropped: it could quote the payload.
        let parsed: CredentialPayload = serde_json::from_slice(payload).map_err(|_| {
            RelayError::Credential(
                "the payload is not {\"capture_session_id\", \"token\"} JSON".to_string(),
            )
        })?;
        let credential = Self::new(parsed.capture_session_id, parsed.token)?;
        match parsed.credential_shim_key {
            Some(key) => credential.with_shim_key(key),
            None => Ok(credential),
        }
    }

    /// The capture session id (not secret on its own: the proxy binds it to
    /// the device and the token).
    pub fn capture_session_id(&self) -> &str {
        &self.capture_session_id
    }

    /// The `Proxy-Authorization` value: `Basic base64(id:token)` (Q15).
    fn proxy_authorization(&self) -> String {
        let pair = format!("{}:{}", self.capture_session_id, self.token);
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(pair)
        )
    }
}

/// The credential pipe's payload for `capture_session_id`, `token` and an
/// optional shim key: one JSON line,
/// `{"capture_session_id", "token"[, "credential_shim_key"]}` and `\n`, which
/// [`RelayCredential::parse`] reads back. Every value is validated first, so
/// an invalid credential fails before any pipe is created.
///
/// Shared by every platform's hand-off (the Unix FIFO,
/// [`create_credential_fifo`]; the Windows named pipe,
/// [`super::credential_pipe`]), so both carry the same bytes. The line is
/// zeroed when dropped.
pub fn credential_payload_line(
    capture_session_id: &str,
    token: &str,
    shim_key: Option<&ah_credentials::switch_shim::ShimKey>,
) -> Result<zeroize::Zeroizing<String>, RelayError> {
    // The key's text, as the payload carries it.
    let shim_key = shim_key
        .map(|key| match serde_json::to_value(key) {
            Ok(serde_json::Value::String(text)) => Ok(zeroize::Zeroizing::new(text)),
            _ => Err(RelayError::Credential(
                "the credential shim key is not text".to_string(),
            )),
        })
        .transpose()?;
    let credential = RelayCredential::new(capture_session_id.to_string(), token.to_string())?;
    if let Some(key) = &shim_key {
        credential.with_shim_key(key.to_string())?;
    }
    // Rendered piece by piece rather than through a `serde_json::Value`,
    // whose copies of the token could not be scrubbed; each quoted piece is
    // zeroed in turn.
    let quoted = |value: &str| -> Result<zeroize::Zeroizing<String>, RelayError> {
        serde_json::to_string(value)
            .map(zeroize::Zeroizing::new)
            .map_err(|_| RelayError::Credential("the credential is not JSON text".to_string()))
    };
    let mut line = zeroize::Zeroizing::new(String::with_capacity(MAX_CREDENTIAL_BYTES + 1));
    line.push_str("{\"capture_session_id\":");
    line.push_str(&quoted(capture_session_id)?);
    line.push_str(",\"token\":");
    line.push_str(&quoted(token)?);
    if let Some(key) = &shim_key {
        line.push_str(",\"credential_shim_key\":");
        line.push_str(&quoted(key)?);
    }
    line.push('}');
    if line.len() > MAX_CREDENTIAL_BYTES {
        return Err(RelayError::Credential(format!(
            "the payload exceeds {MAX_CREDENTIAL_BYTES} bytes"
        )));
    }
    line.push('\n');
    Ok(line)
}

/// What the bytes read from a credential pipe so far amount to.
#[derive(Debug)]
pub enum CredentialLine {
    /// No newline yet, and within [`MAX_CREDENTIAL_BYTES`]: read more.
    Incomplete,
    /// The first line, parsed.
    Complete(Result<RelayCredential, RelayError>),
    /// More than [`MAX_CREDENTIAL_BYTES`] without a newline.
    TooLarge,
}

/// Classify `payload`, the bytes read from a credential pipe so far: the
/// framing every platform's reader shares. Only the first line counts.
pub fn credential_line(payload: &[u8]) -> CredentialLine {
    use crate::secret_fifo::{Frame, first_line};
    match first_line(payload, MAX_CREDENTIAL_BYTES) {
        Frame::Complete(line) => CredentialLine::Complete(RelayCredential::parse(line)),
        Frame::TooLarge => CredentialLine::TooLarge,
        Frame::Incomplete => CredentialLine::Incomplete,
    }
}

/// The prefix of the private directory a credential FIFO is created in.
pub const CREDENTIAL_FIFO_DIR_PREFIX: &str = ".relay-credential-";

/// The FIFO's file name inside that directory.
pub const CREDENTIAL_FIFO_NAME: &str = "credential";

/// How long the relay waits for the credential to arrive on its pipe (the
/// Unix FIFO, the Windows named pipe).
#[cfg(any(unix, windows))]
pub(crate) const CREDENTIAL_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The launcher's half of the credential hand-off: a named pipe (FIFO),
/// already holding the payload, that the relay drains and unlinks before it
/// starts the agent ([`crate::secret_fifo::create`], which says why a
/// pre-filled FIFO and how long its writer keeps it filled).
///
/// `parent` is the launch's output directory, which every launch substrate
/// makes visible to the relay at the same path (the Linux namespace sandbox
/// bind-mounts it; the macOS sandbox profile allows it). Returns the FIFO's
/// path, for the relay's `--remote-proxy-credential-fifo`.
#[cfg(unix)]
pub fn create_credential_fifo(
    parent: &Path,
    capture_session_id: &str,
    token: &str,
) -> std::io::Result<PathBuf> {
    create_credential_fifo_with_shim_key(parent, capture_session_id, token, None)
}

/// [`create_credential_fifo`], also handing the relay the session's
/// credential shim key ([`super::shim_link`]): the shim's end and the
/// proxy's end of the shim channel both get it from the relay, and it is
/// never in an argument or an environment variable either.
#[cfg(unix)]
pub fn create_credential_fifo_with_shim_key(
    parent: &Path,
    capture_session_id: &str,
    token: &str,
    shim_key: Option<&ah_credentials::switch_shim::ShimKey>,
) -> std::io::Result<PathBuf> {
    // Validated and rendered before anything is created.
    let payload =
        credential_payload_line(capture_session_id, token, shim_key).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string())
        })?;
    // `payload` is zeroed when it is dropped.
    crate::secret_fifo::create(
        parent,
        CREDENTIAL_FIFO_DIR_PREFIX,
        CREDENTIAL_FIFO_NAME,
        payload.as_bytes(),
    )
}

/// Read the credential from the FIFO the launcher created
/// ([`create_credential_fifo`]), then unlink it and its directory
/// ([`crate::secret_fifo::read`], which lists the checks made before it is
/// read). The payload is one JSON line of at most [`MAX_CREDENTIAL_BYTES`];
/// a pipe that stays empty for 30 seconds, or ends before a full line, fails
/// the launch.
#[cfg(unix)]
pub async fn read_credential_fifo(path: &Path) -> Result<RelayCredential, RelayError> {
    let read = crate::secret_fifo::read(path, "credential", CREDENTIAL_READ_TIMEOUT, |payload| {
        match credential_line(payload) {
            CredentialLine::Complete(credential) => crate::secret_fifo::Frame::Complete(credential),
            CredentialLine::TooLarge => crate::secret_fifo::Frame::TooLarge,
            CredentialLine::Incomplete => crate::secret_fifo::Frame::Incomplete,
        }
    })
    .await;
    match read {
        Ok(credential) => credential,
        Err(detail) => Err(RelayError::Credential(format!(
            "{}: {detail}",
            path.display()
        ))),
    }
}

/// Read a CA certificate file, check it is the verified one (`sha256`) and
/// still name-constrained for `proxy_host`, and return its PEM.
pub fn load_verified_ca(path: &Path, sha256: &str, proxy_host: &str) -> Result<String, RelayError> {
    let ca_error = |detail: String| RelayError::Ca {
        path: path.to_path_buf(),
        detail,
    };
    let pem = std::fs::read_to_string(path).map_err(|error| ca_error(error.to_string()))?;
    let inspected = ca::inspect(&pem).map_err(|error| ca_error(error.to_string()))?;
    let expected = sha256.trim().to_ascii_lowercase();
    if inspected.sha256 != expected {
        return Err(ca_error(format!(
            "its fingerprint is {}, not the verified {expected}",
            inspected.sha256
        )));
    }
    let public_name: PublicName =
        proxy_host.parse().map_err(|error: ca::CaError| ca_error(error.to_string()))?;
    // `ah` verified this certificate against the server's report (whose
    // declared public names it checked) and pinned it by fingerprint; the
    // relay re-checks the same structure with the certificate's own extra
    // names as the declared ones (`specs/Remote-LLM-Proxy-Trust.md` § Certificate
    // distribution, decision Q30).
    let declared = inspected
        .name_constraints
        .as_ref()
        .map(|extension| ca::declared_public_names(&extension.constraints))
        .unwrap_or_default();
    ca::require_proxy_ca(&inspected, &public_name, &declared)
        .map_err(|error| ca_error(error.to_string()))?;
    Ok(pem)
}

/// Where the relay forwards provider tunnels, and how it authenticates.
pub struct RelayTarget {
    /// The remote proxy's origin.
    pub url: LlmProxyUrl,
    /// The verified CA certificate, PEM: the only root trusted for the
    /// connection to the remote listener.
    pub ca_pem: String,
    /// The device credential.
    pub credential: RelayCredential,
    /// Where to open the TCP connection to the remote proxy, when that is not
    /// the URL's own `host:port`. The TLS handshake still verifies the URL's
    /// host against the verified CA, so this changes the route, never what
    /// is trusted (like `curl --connect-to`). The launcher sets it for a
    /// relay in a Linux namespace sandbox: the gateway address
    /// (`sandbox_core::SLIRP_HOST_ADDR`) for a proxy on the host's loopback,
    /// and otherwise the address the host resolved the proxy's name to,
    /// which the sandbox's own resolver may not see (decision Q93).
    pub dial: Option<SocketAddr>,
}

/// What the relay shares between connections.
struct RelayInner {
    connector: TlsConnector,
    server_name: ServerName<'static>,
    /// How each tunnel reaches the proxy: the lookup, the remembered
    /// address and the transient retries (decision Q112).
    dialer: Dialer,
    /// The capture session the relay presents, replaced when the proxy
    /// closes it, and the sessions it presented before (LRC-AREQ5).
    session: std::sync::RwLock<SessionState>,
    /// The device token, for the relay's own capture-session requests.
    /// Secret: never logged.
    token: String,
    /// What replaces a closed session; `None`: the relay does not
    /// re-register.
    replay: Option<CaptureSessionReplay>,
    /// Held while the relay asks for a new session, so tunnels refused
    /// together wait for one request; it holds when the next one may be
    /// sent, and the proxy's refusal of the last one ([`ReopenGate`]).
    reopen_gate: tokio::sync::Mutex<ReopenGate>,
    /// The wait after the next failed capture-session request, in
    /// milliseconds ([`ReopenBackoff`]); back to the first wait when a
    /// tunnel opens. Outside the gate, so an opened tunnel never waits for
    /// a request in flight.
    reopen_failure_wait_ms: std::sync::atomic::AtomicU64,
    /// The remote proxy's `host:port`, for the `Host` of the relay's own
    /// requests.
    proxy_authority: String,
    intercept_hosts: BTreeSet<String>,
    /// For a guest relay ([`DeviceRelay::bind_for_guest`]), the session's
    /// guest access key every request must present; `None` for the relay an
    /// agent on this device is started under.
    guest_access: Option<GuestAccessKey>,
    /// Every request the relay answers, refusals above all (decision Q104,
    /// [`super::relay_log`]).
    tunnel_log: Arc<TunnelLog>,
}

/// The capture session a relay presents, and the `Proxy-Authorization`
/// that names it with the device token. `Debug` never shows the header.
#[derive(Clone)]
struct PresentedSession {
    capture_session_id: String,
    /// `Basic base64(capture_session_id:token)`. Secret: never logged.
    authorization: String,
}

impl PresentedSession {
    fn of(credential: &RelayCredential) -> Self {
        Self {
            capture_session_id: credential.capture_session_id.clone(),
            authorization: credential.proxy_authorization(),
        }
    }
}

/// The most capture sessions a relay remembers having presented, for its
/// traffic report ([`CaptureRecordsReader::session_after`]). A relay opens
/// at most one every [`CAPTURE_SESSION_REOPEN_INTERVAL`], so this covers
/// hours of a proxy closing every session it is given.
const MAX_REMEMBERED_SESSIONS: usize = 1024;

/// The session a relay presents, and the ones it presented before, oldest
/// first (LRC-AREQ5).
struct SessionState {
    current: PresentedSession,
    /// Every session presented, oldest first, ending with `current`'s;
    /// at most [`MAX_REMEMBERED_SESSIONS`].
    succession: std::collections::VecDeque<String>,
}

impl SessionState {
    fn new(current: PresentedSession) -> Self {
        let succession = std::iter::once(current.capture_session_id.clone()).collect();
        Self {
            current,
            succession,
        }
    }

    fn replace(&mut self, next: PresentedSession) {
        if self.succession.len() >= MAX_REMEMBERED_SESSIONS {
            self.succession.pop_front();
        }
        self.succession.push_back(next.capture_session_id.clone());
        self.current = next;
    }

    /// The session that replaced `id`, when one did.
    fn after(&self, id: &str) -> Option<String> {
        let index = self.succession.iter().position(|known| known == id)?;
        self.succession.get(index + 1).cloned()
    }
}

/// Why a capture-session request of the relay opened no usable session.
/// Never carries the token.
struct ReopenFailure {
    /// The proxy's answer, `0` when there was none.
    status: u16,
    detail: String,
    /// The proxy's refusal of the request, when it answered one with a
    /// code: what the refused tunnel's agent gets (decision Q118).
    refusal: Option<ProxyRefusal>,
}

/// A refusal the proxy answered the relay's capture-session request with
/// (`{"error": <code>, "message": ...}`), passed on to the agent whose
/// tunnel the request was for (decision Q118). Never carries the token: the
/// proxy does not echo it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProxyRefusal {
    status: u16,
    code: String,
    /// The proxy's JSON body, at most [`MAX_ERROR_BODY_BYTES`].
    body: Vec<u8>,
    /// The proxy's `Retry-After`, when it sent one.
    retry_after: Option<String>,
}

impl ProxyRefusal {
    /// The refusal of `status` with `body`, when the body names a code and
    /// the status is a refusal.
    fn of(status: u16, head: &[u8], body: &[u8]) -> Option<Self> {
        if !(400..=599).contains(&status) {
            return None;
        }
        let code = serde_json::from_slice::<serde_json::Value>(body)
            .ok()?
            .get("error")?
            .as_str()
            .filter(|code| !code.is_empty())?
            .to_string();
        Some(Self {
            status,
            code,
            body: body[..body.len().min(MAX_ERROR_BODY_BYTES)].to_vec(),
            retry_after: header_value(head, "retry-after")
                .map(str::trim)
                .filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                .map(str::to_string),
        })
    }

    /// The answer to the agent's `CONNECT`: the proxy's status and body.
    fn response(&self) -> Vec<u8> {
        let reason = match self.status {
            401 => "Unauthorized",
            403 => "Forbidden",
            409 => "Conflict",
            429 => "Too Many Requests",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            _ => "Refused",
        };
        let retry_after = self
            .retry_after
            .as_deref()
            .map(|value| format!("Retry-After: {value}\r\n"))
            .unwrap_or_default();
        let mut response = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n{retry_after}Connection: close\r\n\r\n",
            self.status,
            self.body.len()
        )
        .into_bytes();
        response.extend_from_slice(&self.body);
        response
    }
}

/// The state of a relay's capture-session requests (LRC-AREQ5, Q118).
#[derive(Debug, Default)]
struct ReopenGate {
    /// No request is sent before this; `None` before the first.
    next_allowed: Option<tokio::time::Instant>,
    /// The proxy's refusal of the last request, which a tunnel refused
    /// before the next one may be sent gets too.
    refusal: Option<ProxyRefusal>,
}

/// What [`RelayInner::reopen_after`] gives a refused tunnel.
enum Reopened {
    /// The session to repeat the tunnel under.
    Session(PresentedSession),
    /// The proxy refused the relay's capture-session request: the agent gets
    /// that refusal instead of the tunnel's (decision Q118).
    Refused(ProxyRefusal),
    /// No new session; the tunnel's own refusal stands.
    Stands,
}

impl RelayInner {
    /// The capture session the relay presents now.
    fn presented(&self) -> PresentedSession {
        self.session_state().current.clone()
    }

    fn session_state(&self) -> std::sync::RwLockReadGuard<'_, SessionState> {
        self.session.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// LRC-AREQ5 of `specs/LLM-Request-Capture.md`: the proxy refused
    /// `refused`, the session a request presented, with `code` (closed or
    /// unknown). Returns the session to repeat the request under, the
    /// proxy's refusal of the relay's capture-session request (decision
    /// Q118), or [`Reopened::Stands`] when the tunnel's refusal stands.
    ///
    /// One request at a time: a request refused while another opens a
    /// session waits for it (at most [`STEP_TIMEOUT`]), and gets the session
    /// it opened without asking again. A new request is sent only when
    /// `refused` is still the presented session, the launch handed the relay
    /// its [`CaptureSessionReplay`], and its [`ReopenBackoff`] wait since the
    /// last one has passed: the first wait after a request, doubled after
    /// each failed one up to the longest, back to the first once a tunnel
    /// opens. A tunnel refused during the wait gets the proxy's refusal of
    /// the last request, when it refused it. A request is given
    /// [`STEP_TIMEOUT`] in all.
    async fn reopen_after(&self, refused: &PresentedSession, code: &str) -> Reopened {
        use std::sync::atomic::Ordering;
        let Some(replay) = self.replay.as_ref() else {
            return Reopened::Stands;
        };
        let Ok(mut gate) = tokio::time::timeout(STEP_TIMEOUT, self.reopen_gate.lock()).await else {
            tracing::debug!(
                trigger = code,
                "device relay: still waiting for a capture session"
            );
            return Reopened::Stands;
        };
        let current = self.presented();
        if current.capture_session_id != refused.capture_session_id {
            return Reopened::Session(current);
        }
        if gate.next_allowed.is_some_and(|at| tokio::time::Instant::now() < at) {
            tracing::debug!(
                trigger = code,
                "device relay: the last capture-session request was too recent; the refusal stands"
            );
            return gate.refusal.clone().map_or(Reopened::Stands, Reopened::Refused);
        }
        let backoff = replay.backoff;
        // The gate counts the next wait from `sent_at`; the record carries
        // the same instant on the wall clock (`sent`), since the line's
        // `time` is written only once the proxy has answered.
        let sent_at = tokio::time::Instant::now();
        let sent = chrono::Utc::now();
        let mut record = super::relay_log::CaptureSessionReopen {
            target: self.proxy_authority.clone(),
            sent,
            status: 0,
            trigger_code: code.to_string(),
            previous_capture_session_id: refused.capture_session_id.clone(),
            capture_session_id: None,
            account: None,
            selection_reason: None,
            detail: None,
        };
        let requested =
            tokio::time::timeout(STEP_TIMEOUT, self.request_capture_session(&replay.request))
                .await
                .unwrap_or_else(|_| {
                    Err(ReopenFailure {
                        status: 0,
                        detail: format!("no answer within {} seconds", STEP_TIMEOUT.as_secs()),
                        refusal: None,
                    })
                });
        let issued = requested.and_then(|issued| {
            // The agent's placeholder login was written from the first
            // session's descriptor: a session bound to another held login
            // would not match it.
            let placeholder =
                issued.placeholder.as_ref().and_then(|p| serde_json::to_value(p).ok());
            if placeholder != replay.placeholder {
                return Err(ReopenFailure {
                    status: 201,
                    detail: format!(
                        "the new session {} is bound to a login other than the one the agent \
                         runs with (account {}); it is not used",
                        issued.capture_session_id,
                        issued.account.as_deref().unwrap_or("none"),
                    ),
                    refusal: None,
                });
            }
            // The id becomes the `Basic` user name: checked as the pipe's is.
            RelayCredential::new(issued.capture_session_id.clone(), self.token.clone())
                .map(|credential| (issued, PresentedSession::of(&credential)))
                .map_err(|error| ReopenFailure {
                    status: 201,
                    detail: error.to_string(),
                    refusal: None,
                })
        });
        let reopened = match issued {
            Ok((issued, replacement)) => {
                gate.next_allowed = Some(sent_at + backoff.first);
                gate.refusal = None;
                record.status = 201;
                record.capture_session_id = Some(issued.capture_session_id);
                record.account = issued.account;
                record.selection_reason = issued.selection_reason;
                self.session
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .replace(replacement.clone());
                Reopened::Session(replacement)
            }
            Err(failure) => {
                // Decision Q118: each failure doubles the wait before the
                // next request, up to the longest.
                let wait =
                    Duration::from_millis(self.reopen_failure_wait_ms.load(Ordering::Relaxed))
                        .clamp(backoff.first, backoff.longest);
                gate.next_allowed = Some(sent_at + wait);
                self.reopen_failure_wait_ms.store(
                    u64::try_from(backoff.after_failure(wait).as_millis()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                gate.refusal = failure.refusal.clone();
                record.status = failure.status;
                record.detail = Some(format!(
                    "{}; the next request is sent no sooner than {} ms from this one",
                    failure.detail,
                    wait.as_millis()
                ));
                failure.refusal.map_or(Reopened::Stands, Reopened::Refused)
            }
        };
        self.tunnel_log.record_reopen(&record);
        reopened
    }

    /// A tunnel opened under the presented session: the wait after the next
    /// failed capture-session request is the first one again (decision
    /// Q118).
    fn session_served(&self) {
        use std::sync::atomic::Ordering;
        if let Some(replay) = &self.replay {
            let first = u64::try_from(replay.backoff.first.as_millis()).unwrap_or(u64::MAX);
            self.reopen_failure_wait_ms.store(first, Ordering::Relaxed);
        }
    }

    /// `POST /.well-known/agent-harbor/capture-sessions` with `body` and the
    /// device token, on the relay's own TLS to the proxy (trusting only the
    /// verified CA). Never repeated here: the caller's interval bounds it.
    async fn request_capture_session(
        &self,
        body: &[u8],
    ) -> Result<super::capture::CaptureSessionIssued, ReopenFailure> {
        use super::capture::{MAX_CAPTURE_SESSION_REQUEST_BYTES, WELL_KNOWN_CAPTURE_SESSIONS};
        let failed = |status: u16, detail: String| ReopenFailure {
            status,
            detail,
            refusal: None,
        };
        let mut remote = dial_remote(self).await.map_err(|error| match error {
            RemoteDialError::Unreachable(error) => failed(0, error.detail().to_string()),
            RemoteDialError::Tls(error) => failed(0, format!("TLS to the proxy failed: {error}")),
        })?;
        let mut head = format!(
            "POST {WELL_KNOWN_CAPTURE_SESSIONS} HTTP/1.1\r\nHost: {authority}\r\n\
             Proxy-Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
             Content-Length: {length}\r\nConnection: close\r\n\r\n",
            authority = self.proxy_authority,
            token = self.token,
            length = body.len(),
        )
        .into_bytes();
        let sent = async {
            remote.write_all(&head).await?;
            remote.write_all(body).await?;
            remote.flush().await
        }
        .await;
        // It held the token; scrubbed before it is freed.
        head.iter_mut().for_each(|byte| *byte = 0);
        sent.map_err(|error| failed(0, format!("sending the request: {error}")))?;
        let (answer, mut answer_body) = tokio::time::timeout(STEP_TIMEOUT, read_head(&mut remote))
            .await
            .map_err(|_| failed(0, "the proxy sent no answer in time".to_string()))?
            .map_err(|error| failed(0, format!("the proxy sent no answer: {error}")))?;
        let status = std::str::from_utf8(&answer)
            .ok()
            .and_then(|text| text.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        // `Connection: close`: the body ends with the connection, or after
        // its `Content-Length`, whichever comes first.
        let length = header_value(&answer, "content-length")
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(MAX_CAPTURE_SESSION_REQUEST_BYTES)
            .min(MAX_CAPTURE_SESSION_REQUEST_BYTES);
        let _ = tokio::time::timeout(
            STEP_TIMEOUT,
            (&mut remote)
                .take(length.saturating_sub(answer_body.len()) as u64)
                .read_to_end(&mut answer_body),
        )
        .await;
        if status != 201 {
            let code = serde_json::from_slice::<serde_json::Value>(&answer_body)
                .ok()
                .and_then(|value| value["error"].as_str().map(str::to_string))
                .unwrap_or_default();
            return Err(ReopenFailure {
                refusal: ProxyRefusal::of(status, &answer, &answer_body),
                ..failed(
                    status,
                    format!("the proxy refused the capture-session request: {status} {code}"),
                )
            });
        }
        serde_json::from_slice(&answer_body)
            .map_err(|error| failed(status, format!("the proxy's answer is malformed: {error}")))
    }
}

/// The `Proxy-Authorization` user name a guest presents to its guest relay,
/// with the session's [`GuestAccessKey`] as the password
/// (`specs/Remote-LLM-Proxy-Launch.md` § Devcontainer and VM guests, decision
/// Q64).
pub const GUEST_PROXY_USER: &str = "ah-guest";

/// The per-session key a devcontainer or VM guest presents to the guest
/// relay serving its session (decision Q64): 256 random bits, hex-encoded.
///
/// It authorises connections to **one** relay listener only. The remote
/// proxy and the server never see it, so it is useless anywhere but at that
/// listener, which exists only while the guest session runs. It is not the
/// device token: a guest holding it can use its session's scope while the
/// session lives, and nothing more. `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct GuestAccessKey(String);

impl std::fmt::Debug for GuestAccessKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GuestAccessKey(<redacted>)")
    }
}

impl GuestAccessKey {
    /// A fresh key from the operating system's secure random source.
    pub fn generate() -> Result<Self, RelayError> {
        let mut bytes = [0_u8; 32];
        aws_lc_rs::default_provider()
            .secure_random
            .fill(&mut bytes)
            .map_err(|_| RelayError::Invalid("no secure random source".to_string()))?;
        Ok(Self(hex::encode(bytes)))
    }

    /// The key, for the guest's proxy URL only.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether `header`, a `Proxy-Authorization` value, presents this key as
    /// `Basic base64(ah-guest:<key>)`. The comparison takes the same time
    /// wherever the presented key first differs.
    fn admits(&self, header: &str) -> bool {
        let Some(encoded) = header
            .trim()
            .split_once(' ')
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
            .map(|(_, encoded)| encoded.trim())
        else {
            return false;
        };
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
            return false;
        };
        let expected = format!("{GUEST_PROXY_USER}:{}", self.0);
        decoded.len() == expected.len()
            && decoded
                .iter()
                .zip(expected.as_bytes())
                .fold(0_u8, |diff, (left, right)| diff | (left ^ right))
                == 0
    }
}

/// The loopback relay listener (see the module documentation).
pub struct DeviceRelay {
    listener: TcpListener,
    inner: Arc<RelayInner>,
}

/// A relay serving in the background ([`DeviceRelay::spawn`]). Dropping it,
/// or [`RelayHandle::shutdown`], closes the listener and ends every tunnel it
/// carries, so nothing reaches the session's scope through it afterwards.
pub struct RelayHandle {
    addr: SocketAddr,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl RelayHandle {
    /// The address the relay listens on.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Close the listener and every tunnel, and wait until they are gone.
    pub async fn shutdown(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl DeviceRelay {
    /// Bind the relay on `listen` (a loopback address; port 0 picks one),
    /// forwarding provider tunnels to `target`. `session_hosts` names the
    /// session-scoped hosts this session's placeholder login needs
    /// ([`ah_domain_types::remote_proxy_relay_hosts`]): without them,
    /// Google's OAuth and API hosts are tunnelled locally like any other
    /// host, so the processes of a session the proxy serves no Google login
    /// for keep reaching them with the device's own credentials.
    pub async fn bind<S: AsRef<str>>(
        listen: SocketAddr,
        target: RelayTarget,
        session_hosts: &[S],
    ) -> Result<Self, RelayError> {
        Self::bind_with_hosts(
            listen,
            target,
            ah_domain_types::remote_proxy_relay_hosts(session_hosts)
                .into_iter()
                .map(str::to_string)
                .collect(),
        )
        .await
    }

    /// A **guest relay** (decision Q63): [`DeviceRelay::bind`] for one
    /// devcontainer or VM guest session. It admits only requests that present
    /// `guest_access` ([`GuestAccessKey`], decision Q64) and answers every
    /// other one `407` (`remote_relay_guest_access_required`). The listener
    /// is on this host's loopback like any relay: a host-network container
    /// shares that loopback, and QEMU's user-mode networking reaches it at the
    /// guest's gateway address.
    pub async fn bind_for_guest<S: AsRef<str>>(
        listen: SocketAddr,
        target: RelayTarget,
        session_hosts: &[S],
        guest_access: GuestAccessKey,
    ) -> Result<Self, RelayError> {
        Self::bind_inner(
            listen,
            target,
            ah_domain_types::remote_proxy_relay_hosts(session_hosts)
                .into_iter()
                .map(str::to_string)
                .collect(),
            Some(guest_access),
        )
        .await
    }

    /// [`DeviceRelay::bind`] with an explicit provider host set.
    pub async fn bind_with_hosts(
        listen: SocketAddr,
        target: RelayTarget,
        intercept_hosts: BTreeSet<String>,
    ) -> Result<Self, RelayError> {
        Self::bind_inner(listen, target, intercept_hosts, None).await
    }

    async fn bind_inner(
        listen: SocketAddr,
        target: RelayTarget,
        intercept_hosts: BTreeSet<String>,
        guest_access: Option<GuestAccessKey>,
    ) -> Result<Self, RelayError> {
        if !listen.ip().is_loopback() {
            return Err(RelayError::Invalid(format!(
                "the relay listens on loopback only, not {listen}"
            )));
        }
        let mut roots = RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut target.ca_pem.as_bytes()) {
            let cert = cert.map_err(|error| RelayError::Invalid(format!("CA PEM: {error}")))?;
            roots
                .add(cert)
                .map_err(|error| RelayError::Invalid(format!("CA certificate: {error}")))?;
        }
        if roots.is_empty() {
            return Err(RelayError::Invalid(
                "the CA PEM holds no certificate".to_string(),
            ));
        }
        let mut config =
            ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|error| RelayError::Invalid(format!("TLS versions: {error}")))?
                .with_root_certificates(roots)
                .with_no_client_auth();
        // The remote listener speaks HTTP/1.1 only.
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let server_name = ServerName::try_from(target.url.bare_host().to_string())
            .map_err(|error| RelayError::Invalid(format!("remote proxy host: {error}")))?;
        let listener = TcpListener::bind(listen).await?;
        Ok(Self {
            listener,
            inner: Arc::new(RelayInner {
                connector: TlsConnector::from(Arc::new(config)),
                server_name,
                dialer: Dialer::new(
                    match target.dial {
                        Some(dial) => Route::Fixed(dial),
                        None => Route::Name {
                            host: target.url.bare_host().to_string(),
                            port: target.url.port(),
                        },
                    },
                    STEP_TIMEOUT,
                ),
                session: std::sync::RwLock::new(SessionState::new(PresentedSession::of(
                    &target.credential,
                ))),
                token: target.credential.token.clone(),
                replay: target.credential.replay.clone(),
                reopen_gate: tokio::sync::Mutex::new(ReopenGate::default()),
                reopen_failure_wait_ms: std::sync::atomic::AtomicU64::new(
                    target.credential.replay.as_ref().map_or(0, |replay| {
                        u64::try_from(replay.backoff.first.as_millis()).unwrap_or(u64::MAX)
                    }),
                ),
                proxy_authority: format!("{}:{}", target.url.host(), target.url.port()),
                intercept_hosts: intercept_hosts
                    .into_iter()
                    .map(|host| host.to_ascii_lowercase())
                    .collect(),
                guest_access,
                tunnel_log: Arc::new(TunnelLog::default()),
            }),
        })
    }

    /// The relay's tunnel log (decision Q104): what it answered, refusals
    /// above all. [`TunnelLog::open_file`] adds a file to it.
    pub fn tunnel_log(&self) -> Arc<TunnelLog> {
        Arc::clone(&self.inner.tunnel_log)
    }

    /// The bound address.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// The link a credential shim of this relay's session talks to the
    /// remote proxy on ([`ShimLink`]). `None` for a guest relay: a
    /// devcontainer or VM guest's login lives inside the guest, where no
    /// shim of this host runs, so its switches are substituted, and its
    /// relay exposes nothing more than the provider tunnels it always did.
    pub fn credential_shim_link(&self) -> Option<ShimLink> {
        if self.inner.guest_access.is_some() {
            return None;
        }
        Some(ShimLink {
            inner: Arc::clone(&self.inner),
        })
    }

    /// The reader of this session's capture-session records on the remote
    /// proxy (`specs/LLM-Traffic-Sources.md` § "Proxy capture records").
    /// `None` for a guest relay: its session's recorder is the guest's.
    pub fn capture_records_reader(&self) -> Option<CaptureRecordsReader> {
        if self.inner.guest_access.is_some() {
            return None;
        }
        Some(CaptureRecordsReader {
            inner: Arc::clone(&self.inner),
            connection: tokio::sync::Mutex::new(None),
        })
    }

    /// Serve connections until the task is dropped. Connections are tasks of
    /// this one, so dropping it ends every tunnel too, not only the listener.
    pub async fn run(self) {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = self.listener.accept() => accepted,
                // Reap finished connections so the set does not grow.
                Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            };
            let (stream, peer) = match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "device relay accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let inner = Arc::clone(&self.inner);
            connections.spawn(async move {
                if let Err(error) = handle_connection(&inner, stream).await {
                    tracing::debug!(%peer, %error, "device relay connection ended");
                }
            });
        }
    }

    /// Serve in the background until the returned handle is dropped or shut
    /// down.
    pub fn spawn(self) -> std::io::Result<RelayHandle> {
        let addr = self.local_addr()?;
        Ok(RelayHandle {
            addr,
            task: Some(tokio::spawn(self.run())),
        })
    }
}

/// The value of header `name` in a request head (the first one), if any.
fn header_value<'a>(head: &'a [u8], name: &str) -> Option<&'a str> {
    std::str::from_utf8(head).ok()?.split("\r\n").skip(1).find_map(|line| {
        let (header, value) = line.split_once(':')?;
        header.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// One parsed proxy request head.
struct RequestHead {
    method: String,
    target: String,
}

/// Read one HTTP/1.1 head (through the blank line) from `stream`; any bytes
/// read past it are returned too.
async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 2048];
    loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let rest = buffer.split_off(end + 4);
            return Ok((buffer, rest));
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "head too large",
            ));
        }
        let read = tokio::time::timeout(STEP_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "head timed out"))??;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed before the head ended",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn parse_request_head(head: &[u8]) -> Option<RequestHead> {
    let text = std::str::from_utf8(head).ok()?;
    let line = text.split("\r\n").next()?;
    let mut parts = line.split(' ');
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let version = parts.next()?;
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    Some(RequestHead { method, target })
}

/// The host of a `CONNECT` authority (`host:port`, `[v6]:port`), lowercased
/// and without a trailing dot, and its port.
fn split_authority(target: &str) -> Option<(String, u16)> {
    let (host, port) = if let Some(rest) = target.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        (host, after.strip_prefix(':')?)
    } else {
        target.rsplit_once(':')?
    };
    let port: u16 = port.parse().ok().filter(|port| *port != 0)?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':'))
    {
        return None;
    }
    Some((host, port))
}

/// Answer `status` with the relay's JSON error body `{"error": code, "message"}`
/// and `extra_headers` (header lines, each ending in CRLF).
async fn respond_with_headers<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: &str,
    extra_headers: &str,
    code: &str,
    message: &str,
) -> std::io::Result<()> {
    let body = serde_json::json!({ "error": code, "message": message }).to_string();
    let response = format!(
        "HTTP/1.1 {status}\r\n{extra_headers}content-type: application/json\r\ncontent-length: \
         {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

/// Answer the agent a refusal and record it in the tunnel log (decision
/// Q104): every request the relay refuses is logged once, here, with its
/// method, target, route and code.
async fn refuse<S: AsyncWrite + Unpin>(
    inner: &RelayInner,
    stream: &mut S,
    event: TunnelEvent,
    status: &str,
    extra_headers: &str,
    message: &str,
) -> std::io::Result<()> {
    inner.tunnel_log.record(&event);
    let code = event.code.as_deref().unwrap_or("remote_relay_refused");
    respond_with_headers(stream, status, extra_headers, code, message).await
}

/// The numeric status of a status line such as `"502 Bad Gateway"`.
fn status_code(status: &str) -> u16 {
    status.split_whitespace().next().and_then(|code| code.parse().ok()).unwrap_or(0)
}

async fn handle_connection(inner: &RelayInner, mut agent: TcpStream) -> std::io::Result<()> {
    let (head, early) = read_head(&mut agent).await?;
    let Some(request) = parse_request_head(&head) else {
        let status = "400 Bad Request";
        let event = TunnelEvent::new("", "", TunnelRoute::None, status_code(status))
            .code("remote_relay_bad_request")
            .detail("not an HTTP/1.1 request head");
        return refuse(
            inner,
            &mut agent,
            event,
            status,
            "",
            "not an HTTP/1.1 request",
        )
        .await;
    };
    let event = |route: TunnelRoute, status: &str| {
        TunnelEvent::new(&request.method, &request.target, route, status_code(status))
    };
    // Decision Q64: a guest relay serves only the guest holding its session's
    // key, checked before anything else is answered. The guest's header is
    // never forwarded: the relay builds its own `CONNECT` to the proxy.
    if let Some(key) = &inner.guest_access {
        if !header_value(&head, "proxy-authorization").is_some_and(|value| key.admits(value)) {
            let status = "407 Proxy Authentication Required";
            return refuse(
                inner,
                &mut agent,
                event(TunnelRoute::None, status).code("remote_relay_guest_access_required"),
                status,
                "proxy-authenticate: Basic realm=\"agent-harbor-guest-relay\"\r\n",
                "this relay serves one guest session; the session's proxy URL carries its key",
            )
            .await;
        }
    }
    if !request.method.eq_ignore_ascii_case("CONNECT") {
        let status = "405 Method Not Allowed";
        return refuse(
            inner,
            &mut agent,
            event(TunnelRoute::None, status).code("remote_relay_connect_only"),
            status,
            "",
            "the device relay serves CONNECT only; point the agent at it with HTTPS_PROXY",
        )
        .await;
    }
    let Some((host, port)) = split_authority(&request.target) else {
        let status = "400 Bad Request";
        return refuse(
            inner,
            &mut agent,
            event(TunnelRoute::None, status).code("remote_relay_bad_request"),
            status,
            "",
            "CONNECT needs a host:port target",
        )
        .await;
    };
    if inner.intercept_hosts.contains(&host) {
        tracing::debug!(target_host = %host, "device relay: forwarding to the remote proxy");
        forward_to_remote(inner, agent, &request.target, &host, early).await
    } else {
        tracing::debug!(target_host = %host, "device relay: tunnelling locally");
        tunnel_locally(inner, agent, &request.target, &host, port, early).await
    }
}

/// Test seam: with this variable set to `1` the relay refuses every target
/// it would tunnel from the device directly (`502`
/// `remote_relay_tunnel_refused`) instead of dialing it. The real-binary
/// checks set it so an agent's background traffic to hosts the remote proxy
/// does not intercept (agy's feature catalog, telemetry and updater) never
/// leaves the test host. It is not a setting: it only removes a capability,
/// and the relay still records every such target in its tunnel log.
pub const REFUSE_LOCAL_TUNNELS_TEST_ENV: &str = "_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS";

/// Q8: a non-provider target is tunnelled from this device directly.
async fn tunnel_locally(
    inner: &RelayInner,
    mut agent: TcpStream,
    target: &str,
    host: &str,
    port: u16,
    early: Vec<u8>,
) -> std::io::Result<()> {
    let event =
        |status: u16| TunnelEvent::new("CONNECT", target, TunnelRoute::Device, status).host(host);
    let refused = "502 Bad Gateway";
    if std::env::var_os(REFUSE_LOCAL_TUNNELS_TEST_ENV).is_some_and(|value| value == "1") {
        return refuse(
            inner,
            &mut agent,
            event(502).code("remote_relay_tunnel_refused"),
            refused,
            "",
            "this relay tunnels nothing from the device directly (test seam)",
        )
        .await;
    }
    let dial = tokio::time::timeout(STEP_TIMEOUT, TcpStream::connect((host, port))).await;
    let mut upstream = match dial {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            return refuse(
                inner,
                &mut agent,
                event(502)
                    .code("remote_relay_tunnel_failed")
                    .cause(io_error_class(&error))
                    .detail(error.to_string()),
                refused,
                "",
                &format!(
                    "the device relay could not reach {host}:{port} from this device ({error}); \
                     hosts other than the providers' are reached directly, not through the \
                     remote LLM proxy"
                ),
            )
            .await;
        }
        Err(_) => {
            return refuse(
                inner,
                &mut agent,
                event(502)
                    .code("remote_relay_tunnel_failed")
                    .cause("connection timed out")
                    .detail(format!(
                        "no connection within {} seconds",
                        STEP_TIMEOUT.as_secs()
                    )),
                refused,
                "",
                &format!(
                    "the device relay could not reach {host}:{port} from this device (timed \
                     out); hosts other than the providers' are reached directly, not through \
                     the remote LLM proxy"
                ),
            )
            .await;
        }
    };
    inner.tunnel_log.record(&event(200));
    agent.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    agent.flush().await?;
    if !early.is_empty() {
        upstream.write_all(&early).await?;
    }
    tokio::io::copy_bidirectional(&mut agent, &mut upstream).await?;
    Ok(())
}

/// Why a connection to the remote proxy could not be opened.
enum RemoteDialError {
    /// No TCP connection after the dial's transient retries, or the
    /// handshake did not complete in time (decision Q112): the refusal's code
    /// and detail.
    Unreachable(DialError),
    /// The handshake failed (the certificate is not the verified CA's).
    Tls(std::io::Error),
}

/// A TLS connection to the remote proxy, trusting only the verified CA.
///
/// The TCP connection comes from the relay's [`Dialer`], which repeats
/// transient failures and falls back to the proxy's last working address
/// when its name does not resolve (decision Q112). That address is
/// remembered only once the handshake has completed here, against the
/// verified CA and the URL's host, so an address that is not the proxy is
/// never remembered. The handshake itself is never repeated.
async fn dial_remote(
    inner: &RelayInner,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, RemoteDialError> {
    let dialed = inner.dialer.dial().await.map_err(RemoteDialError::Unreachable)?;
    match tokio::time::timeout(
        STEP_TIMEOUT,
        inner.connector.connect(inner.server_name.clone(), dialed.stream),
    )
    .await
    {
        Ok(Ok(tls)) => {
            inner.dialer.remember(dialed.addr);
            Ok(tls)
        }
        Ok(Err(error)) => Err(RemoteDialError::Tls(error)),
        Err(_) => Err(RemoteDialError::Unreachable(
            DialError::handshake_timed_out(
                &inner.dialer.route_display(),
                dialed.addr,
                STEP_TIMEOUT,
            ),
        )),
    }
}

/// Why a credential shim link was not opened ([`ShimLink::open`]). No
/// variant carries the token or the shim key.
#[derive(Debug, thiserror::Error)]
pub enum ShimLinkError {
    /// The remote proxy could not be reached.
    #[error("the remote LLM proxy could not be reached")]
    Unreachable,
    /// The TLS handshake with the remote proxy failed.
    #[error("TLS to the remote LLM proxy failed: {0}")]
    Tls(String),
    /// The remote proxy refused the link.
    #[error("the remote LLM proxy refused the credential shim link: {status} {code}")]
    Refused {
        /// The answer's status.
        status: u16,
        /// The answer's error code, when it carried one.
        code: String,
    },
    /// The connection failed.
    #[error("credential shim link I/O: {0}")]
    Io(#[from] std::io::Error),
}

impl ShimLinkError {
    /// Whether retrying cannot help: the proxy refused the link for a
    /// reason it will give again ([`super::shim_link::refusal_is_final`]),
    /// or its certificate is not the verified CA's.
    pub fn is_final(&self) -> bool {
        match self {
            Self::Refused { status, .. } => super::shim_link::refusal_is_final(*status),
            Self::Tls(_) => true,
            Self::Unreachable | Self::Io(_) => false,
        }
    }
}

/// The most bytes of a capture-records answer the reader accepts: a page of
/// [`super::capture::MAX_REQUEST_RECORDS_PER_PAGE`] metadata lines is far
/// smaller.
const MAX_RECORDS_ANSWER_BYTES: u64 = 4 * 1024 * 1024;

/// Why a capture session's records were not read
/// ([`CaptureRecordsReader::read_after`]). No variant carries the token.
#[derive(Debug, thiserror::Error)]
pub enum RecordsReadError {
    /// The remote proxy could not be reached.
    #[error("the remote LLM proxy could not be reached")]
    Unreachable,
    /// The TLS handshake with the remote proxy failed.
    #[error("TLS to the remote LLM proxy failed: {0}")]
    Tls(String),
    /// The remote proxy refused the read.
    #[error("the remote LLM proxy refused the capture records read: {status} {code}")]
    Refused {
        /// The answer's status.
        status: u16,
        /// The answer's error code, when it carried one.
        code: String,
    },
    /// The answer was not a records page.
    #[error("the remote LLM proxy's capture records answer is malformed: {0}")]
    Malformed(String),
    /// The connection failed.
    #[error("capture records read I/O: {0}")]
    Io(#[from] std::io::Error),
}

impl RecordsReadError {
    /// The stable reason code a source status reports it by
    /// (`specs/LLM-Traffic-Sources.md` § "Proxy capture records").
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Unreachable | Self::Io(_) => "proxy_log_unreachable",
            Self::Tls(_) => "proxy_log_tls_failed",
            Self::Refused { .. } => "proxy_log_refused",
            Self::Malformed(_) => "proxy_log_malformed",
        }
    }
}

/// Reads the session's capture-session request records from the remote proxy
/// (`GET /.well-known/agent-harbor/capture-sessions/{id}/requests`), on the
/// relay's own trust and credential ([`DeviceRelay::capture_records_reader`]).
///
/// The reader keeps one connection to the proxy between reads: each read
/// asks for keep-alive, and a proxy that grants it carries the next read on
/// the same TLS connection. The relay reads every 15 s, so a session used to
/// cost the proxy and the device a TCP and TLS handshake per read
/// (AD-AREQ9, finding R7 in `specs/Auto-Daemonization.md`). A proxy that
/// answers `connection: close` (one that predates keep-alive) gets a new
/// connection per read, as before; one that closed the kept connection
/// while it was idle gets a new one on the next read.
pub struct CaptureRecordsReader {
    inner: Arc<RelayInner>,
    /// The connection the last read left open, if the proxy kept it.
    connection: tokio::sync::Mutex<Option<tokio_rustls::client::TlsStream<TcpStream>>>,
}

/// One read's outcome on one connection ([`CaptureRecordsReader::exchange`]).
struct RecordsExchange {
    result: Result<super::capture::CaptureRequestsPage, RecordsReadError>,
    /// The connection, when the proxy kept it open for the next read.
    reusable: Option<tokio_rustls::client::TlsStream<TcpStream>>,
    /// Whether any byte of an answer arrived: a read on a kept connection
    /// that failed before one did may only have found it closed while idle,
    /// so it is tried once more on a new connection.
    answered: bool,
}

/// The value of header `name` in an answer `head`, case-insensitively.
fn answer_header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n").skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

impl CaptureRecordsReader {
    /// The capture session the relay presents now: the launch's, or the
    /// one that replaced it when the proxy closed it (LRC-AREQ5).
    pub fn capture_session_id(&self) -> String {
        self.inner.presented().capture_session_id
    }

    /// The session that replaced `capture_session_id` when the proxy closed
    /// it (LRC-AREQ5), if one did.
    pub fn session_after(&self, capture_session_id: &str) -> Option<String> {
        self.inner.session_state().after(capture_session_id)
    }

    /// The records of `capture_session_id` (one of this relay's sessions,
    /// open or closed: the proxy serves a session's log to the token it was
    /// issued under) after line `after`, one page.
    pub async fn read_after(
        &self,
        capture_session_id: &str,
        after: u64,
    ) -> Result<super::capture::CaptureRequestsPage, RecordsReadError> {
        let mut held = self.connection.lock().await;
        if let Some(stream) = held.take() {
            let exchange = self.exchange(stream, capture_session_id, after).await;
            let stale =
                !exchange.answered && matches!(exchange.result, Err(RecordsReadError::Io(_)));
            if !stale {
                *held = exchange.reusable;
                return exchange.result;
            }
            tracing::debug!("capture records: the kept connection was closed; dialing again");
        }
        let stream = dial_remote(&self.inner).await.map_err(|error| match error {
            RemoteDialError::Unreachable(error) => {
                tracing::debug!(%error, "capture records: the remote proxy could not be reached");
                RecordsReadError::Unreachable
            }
            RemoteDialError::Tls(error) => RecordsReadError::Tls(error.to_string()),
        })?;
        let exchange = self.exchange(stream, capture_session_id, after).await;
        *held = exchange.reusable;
        exchange.result
    }

    /// Send one records read on `remote` and read its answer. The answer is
    /// framed by its `content-length`; without one it ends with the
    /// connection. The connection is handed back for the next read only
    /// after a whole `200` answer the proxy marked `connection: keep-alive`.
    async fn exchange(
        &self,
        mut remote: tokio_rustls::client::TlsStream<TcpStream>,
        capture_session_id: &str,
        after: u64,
    ) -> RecordsExchange {
        use super::capture::WELL_KNOWN_CAPTURE_SESSIONS;
        let mut answered = false;
        let result: Result<_, RecordsReadError> = async {
            let mut head = format!(
                "GET {WELL_KNOWN_CAPTURE_SESSIONS}/{id}/requests?after={after} HTTP/1.1\r\nHost: \
                 {authority}\r\nProxy-Authorization: {authorization}\r\nConnection: \
                 keep-alive\r\n\r\n",
                id = capture_session_id,
                authority = self.inner.proxy_authority,
                authorization = self.inner.presented().authorization,
            )
            .into_bytes();
            let sent = async {
                remote.write_all(&head).await?;
                remote.flush().await
            }
            .await;
            // It held the token; scrubbed before it is freed.
            head.iter_mut().for_each(|byte| *byte = 0);
            sent?;
            let (answer, mut body) = tokio::time::timeout(STEP_TIMEOUT, read_head(&mut remote))
                .await
                .map_err(|_| {
                    RecordsReadError::Io(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "no answer head",
                    ))
                })??;
            answered = true;
            let text = String::from_utf8_lossy(&answer);
            let status = text
                .split_whitespace()
                .nth(1)
                .and_then(|code| code.parse::<u16>().ok())
                .unwrap_or(0);
            let length = answer_header(&text, "content-length")
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|length| *length <= MAX_RECORDS_ANSWER_BYTES);
            let keep_alive = answer_header(&text, "connection").is_some_and(|value| {
                value.split(',').any(|option| option.trim().eq_ignore_ascii_case("keep-alive"))
            });
            match length {
                Some(length) => {
                    let missing = length.saturating_sub(body.len() as u64);
                    tokio::time::timeout(
                        STEP_TIMEOUT,
                        (&mut remote).take(missing).read_to_end(&mut body),
                    )
                    .await
                    .map_err(|_| {
                        RecordsReadError::Io(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "body",
                        ))
                    })??;
                    if (body.len() as u64) < length {
                        return Err(RecordsReadError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "the answer ended before its content-length",
                        )));
                    }
                }
                // No length: the body ends with the connection.
                None => {
                    tokio::time::timeout(
                        STEP_TIMEOUT,
                        (&mut remote)
                            .take(MAX_RECORDS_ANSWER_BYTES.saturating_sub(body.len() as u64))
                            .read_to_end(&mut body),
                    )
                    .await
                    .map_err(|_| {
                        RecordsReadError::Io(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "body",
                        ))
                    })??;
                }
            }
            // Bytes past the stated length would belong to no request this
            // reader made: the connection is not reused after them.
            let framed = length.is_some_and(|length| body.len() as u64 == length);
            if status != 200 {
                let code = serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|value| value["error"].as_str().map(str::to_string))
                    .unwrap_or_default();
                return Err(RecordsReadError::Refused { status, code });
            }
            let page = serde_json::from_slice(&body)
                .map_err(|error| RecordsReadError::Malformed(error.to_string()))?;
            Ok((page, keep_alive && framed))
        }
        .await;
        match result {
            Ok((page, reusable)) => RecordsExchange {
                result: Ok(page),
                reusable: reusable.then_some(remote),
                answered,
            },
            Err(error) => RecordsExchange {
                result: Err(error),
                reusable: None,
                answered,
            },
        }
    }
}

/// An open shim link: the TLS connection after the proxy's `101`, and any
/// bytes of the shim protocol read past the `101`'s head.
pub type OpenShimLink = (tokio_rustls::client::TlsStream<TcpStream>, Vec<u8>);

/// The credential shim's link to the remote proxy
/// ([`super::shim_link`]; [`DeviceRelay::credential_shim_link`]): one
/// connection of the relay's own, on the relay's trust and credential,
/// carrying the session's shim channel.
pub struct ShimLink {
    inner: Arc<RelayInner>,
}

/// The shortest and longest wait before a shim link is opened again.
const SHIM_LINK_BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));

impl ShimLink {
    /// The capture session the link is for: the one the relay presents now
    /// (LRC-AREQ5).
    pub fn capture_session_id(&self) -> String {
        self.inner.presented().capture_session_id
    }

    /// Open the link: `POST` the attach `request` to
    /// [`super::shim_link::CREDENTIAL_SHIM_PATH`] with the relay's
    /// `Proxy-Authorization` and an `Upgrade` to the shim protocol; the
    /// connection, once the proxy answers `101`.
    pub async fn open(
        &self,
        request: &super::shim_link::ShimAttachRequest,
    ) -> Result<OpenShimLink, ShimLinkError> {
        self.open_as(request, &self.inner.presented()).await
    }

    /// [`ShimLink::open`] presenting `presented`.
    async fn open_as(
        &self,
        request: &super::shim_link::ShimAttachRequest,
        presented: &PresentedSession,
    ) -> Result<OpenShimLink, ShimLinkError> {
        use super::shim_link::{CREDENTIAL_SHIM_PATH, CREDENTIAL_SHIM_PROTOCOL};
        let mut remote = dial_remote(&self.inner).await.map_err(|error| match error {
            RemoteDialError::Unreachable(error) => {
                tracing::info!(%error, "credential shim: the remote proxy could not be reached");
                ShimLinkError::Unreachable
            }
            RemoteDialError::Tls(error) => ShimLinkError::Tls(error.to_string()),
        })?;
        let mut body = serde_json::to_vec(request).map_err(std::io::Error::other)?;
        let head = format!(
            "POST {CREDENTIAL_SHIM_PATH} HTTP/1.1\r\nHost: {authority}\r\nProxy-Authorization: \
             {authorization}\r\nConnection: Upgrade\r\nUpgrade: {CREDENTIAL_SHIM_PROTOCOL}\r\n\
             Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n",
            authority = self.inner.proxy_authority,
            authorization = presented.authorization,
            length = body.len(),
        );
        let mut head = head.into_bytes();
        let sent = async {
            remote.write_all(&head).await?;
            remote.write_all(&body).await?;
            remote.flush().await
        }
        .await;
        // Both held a secret (the token, the key); scrubbed before they are
        // freed.
        head.iter_mut().for_each(|byte| *byte = 0);
        body.iter_mut().for_each(|byte| *byte = 0);
        sent?;
        let (answer, rest) = read_head(&mut remote).await?;
        let status = std::str::from_utf8(&answer)
            .ok()
            .and_then(|text| text.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        if status == 101 {
            return Ok((remote, rest));
        }
        // The refusal's JSON error code, from what fits in a small body.
        let mut refusal = rest;
        let _ = tokio::time::timeout(
            STEP_TIMEOUT,
            (&mut remote)
                .take(MAX_ERROR_BODY_BYTES.saturating_sub(refusal.len()) as u64)
                .read_to_end(&mut refusal),
        )
        .await;
        let code = serde_json::from_slice::<serde_json::Value>(&refusal)
            .ok()
            .and_then(|value| value["error"].as_str().map(str::to_string))
            .unwrap_or_default();
        Err(ShimLinkError::Refused { status, code })
    }

    /// Run the session's credential shim for `launch` with `key` until the
    /// task is dropped: open the link, answer the proxy's orders with a
    /// [`ah_credentials::switch_shim::NativeLoginWriter`] rooted at
    /// `launch.root`, and open it again when it ends, until the proxy
    /// refuses it for good ([`ShimLinkError::is_final`]). A root the writer
    /// refuses (the user's real home or an ancestor of it) runs no shim, and
    /// the session's switches are substituted.
    ///
    /// Each connection gets a fresh writer: the proxy numbers the orders of
    /// each attached channel from 1, and no order of a closed connection can
    /// arrive on a new one.
    pub async fn serve(
        self,
        launch: super::shim_link::CredentialShimLaunch,
        key: ah_credentials::switch_shim::ShimKey,
    ) {
        use ah_credentials::switch_shim::{NativeLoginWriter, serve_shim_channel};
        use tokio::io::AsyncReadExt as _;
        // Each connection's writer names the session the link attached under.
        let writer = |capture_session_id: &str| {
            NativeLoginWriter::new(&launch.root, capture_session_id, key.clone())
        };
        if let Err(error) = writer(&self.capture_session_id()) {
            tracing::warn!(
                agent = launch.agent.cli_arg(),
                %error,
                "credential shim: its configuration root is refused; the session's account \
                 switches are substituted"
            );
            return;
        }
        let request = launch.attach_request(key.clone());
        let (first, longest) = SHIM_LINK_BACKOFF;
        let mut backoff = first;
        loop {
            let presented = self.inner.presented();
            match self.open_as(&request, &presented).await {
                Ok((stream, rest)) => {
                    backoff = first;
                    tracing::info!(
                        agent = launch.agent.cli_arg(),
                        version = %launch.version,
                        "credential shim attached to the remote proxy"
                    );
                    let Ok(mut native) = writer(&presented.capture_session_id) else {
                        return;
                    };
                    let (reader, output) = tokio::io::split(stream);
                    let reader = std::io::Cursor::new(rest).chain(reader);
                    match serve_shim_channel(reader, output, &mut native).await {
                        Ok(()) => tracing::info!("credential shim link closed by the proxy"),
                        Err(error) => tracing::info!(%error, "credential shim link ended"),
                    }
                }
                // LRC-AREQ5: the proxy closed the session the link named;
                // the link follows the session the relay opens instead, and
                // is retried until it has one.
                Err(ShimLinkError::Refused { status, code })
                    if self.inner.replay.is_some()
                        && refusal_names_an_unusable_capture_session(status, &code) =>
                {
                    if let Reopened::Session(_) = self.inner.reopen_after(&presented, &code).await {
                        tracing::info!(
                            "credential shim: its capture session was replaced; reattaching"
                        );
                        backoff = first;
                        continue;
                    }
                    tracing::info!(
                        code = %code,
                        "credential shim: its capture session is closed and no new one is open \
                         yet; retrying"
                    );
                }
                Err(error) if error.is_final() => {
                    tracing::warn!(
                        %error,
                        "credential shim: the link is refused; the session's account switches \
                         are substituted"
                    );
                    return;
                }
                Err(error) => {
                    tracing::info!(%error, "credential shim: the link failed; retrying");
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(longest);
        }
    }
}

/// A provider target goes to the remote proxy, over TLS trusting only the
/// verified CA, with the relay's own `Proxy-Authorization`.
///
/// A refusal naming the presented capture session as closed or unknown is
/// repeated once under a new session (LRC-AREQ5 of
/// `specs/LLM-Request-Capture.md`, [`RelayInner::reopen_after`]); every
/// other refusal, and a repeated one, goes to the agent verbatim.
async fn forward_to_remote(
    inner: &RelayInner,
    mut agent: TcpStream,
    target: &str,
    host: &str,
    early: Vec<u8>,
) -> std::io::Result<()> {
    let event = |status: u16| {
        TunnelEvent::new("CONNECT", target, TunnelRoute::RemoteProxy, status).host(host)
    };
    let bad_gateway = "502 Bad Gateway";
    let mut presented = inner.presented();
    let mut may_reopen = true;
    let (mut remote, rest) = loop {
        let mut remote = match dial_remote(inner).await {
            Ok(tls) => tls,
            Err(RemoteDialError::Tls(error)) => {
                return refuse(
                    inner,
                    &mut agent,
                    event(502)
                        .code("remote_relay_proxy_tls_failed")
                        .cause("the proxy's certificate is not the verified CA's")
                        .detail(error.to_string()),
                    bad_gateway,
                    "",
                    "the remote LLM proxy's certificate is not trusted",
                )
                .await;
            }
            Err(RemoteDialError::Unreachable(error)) => {
                return refuse(
                    inner,
                    &mut agent,
                    event(502)
                        .code(error.code())
                        .cause(error.cause())
                        .detail(error.detail().to_string()),
                    bad_gateway,
                    "",
                    &error.agent_message(),
                )
                .await;
            }
        };
        let connect = format!(
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: {}\r\n\r\n",
            presented.authorization
        );
        remote.write_all(connect.as_bytes()).await?;
        remote.flush().await?;
        let (head, rest) = match read_head(&mut remote).await {
            Ok(read) => read,
            Err(error) => {
                return refuse(
                    inner,
                    &mut agent,
                    event(502)
                        .code("remote_relay_proxy_unreachable")
                        .cause("the proxy closed the connection before answering")
                        .detail(format!("the proxy answered no CONNECT head: {error}")),
                    bad_gateway,
                    "",
                    "the remote LLM proxy closed the connection",
                )
                .await;
            }
        };
        let status = std::str::from_utf8(&head)
            .ok()
            .and_then(|text| text.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        if status == 200 {
            break (remote, rest);
        }
        // Relay the refusal (status and the proxy's JSON error) verbatim, so
        // the agent's diagnostic names the proxy's reason. Nothing in it is
        // secret: the proxy never echoes the token. The body is read first
        // so the log names the proxy's code.
        let mut body = rest;
        let _ = tokio::time::timeout(
            STEP_TIMEOUT,
            (&mut remote)
                .take((MAX_ERROR_BODY_BYTES.saturating_sub(body.len())) as u64)
                .read_to_end(&mut body),
        )
        .await;
        let code = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| value.get("error").and_then(|code| code.as_str()).map(str::to_string))
            .unwrap_or_else(|| "remote_proxy_refused".to_string());
        if may_reopen && refusal_names_an_unusable_capture_session(status, &code) {
            may_reopen = false;
            match inner.reopen_after(&presented, &code).await {
                Reopened::Session(replacement) => {
                    presented = replacement;
                    continue;
                }
                // Decision Q118: the agent is told why no session opens
                // (`remote_proxy_no_account`, a policy refusal, a rejected
                // token), not that the closed one is closed.
                Reopened::Refused(refusal) => {
                    inner.tunnel_log.record(&event(refusal.status).code(&refusal.code).detail(
                        format!(
                            "the proxy refused the relay's request for a capture session to \
                             replace the closed one ({code}); its refusal is passed on"
                        ),
                    ));
                    agent.write_all(&refusal.response()).await?;
                    agent.flush().await?;
                    return Ok(());
                }
                Reopened::Stands => {}
            }
        }
        inner.tunnel_log.record(
            &event(status)
                .code(&code)
                .detail("the remote LLM proxy refused the tunnel; its log names the reason"),
        );
        agent.write_all(&head).await?;
        agent.write_all(&body).await?;
        agent.flush().await?;
        return Ok(());
    };
    // Decision Q118: the presented session serves, so the back-off of the
    // relay's capture-session requests starts over.
    inner.session_served();
    inner.tunnel_log.record(&event(200));
    agent.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    if !rest.is_empty() {
        agent.write_all(&rest).await?;
    }
    agent.flush().await?;
    if !early.is_empty() {
        remote.write_all(&early).await?;
    }
    tokio::io::copy_bidirectional(&mut agent, &mut remote).await?;
    Ok(())
}

/// The proxy variables the agent is started with: `HTTPS_PROXY` (both
/// spellings) at the relay, and `NO_PROXY` replaced by loopback only, so an
/// operator's `NO_PROXY` cannot exempt a provider host from the relay.
pub fn agent_proxy_env(relay: SocketAddr) -> Vec<(&'static str, String)> {
    let url = format!("http://{relay}");
    vec![
        ("HTTPS_PROXY", url.clone()),
        ("https_proxy", url),
        ("NO_PROXY", NO_PROXY_HOSTS.to_string()),
        ("no_proxy", NO_PROXY_HOSTS.to_string()),
    ]
}

/// The proxy variables a devcontainer or VM guest's agent is started with
/// (decision Q63): `HTTPS_PROXY` (both spellings) at the guest relay as the
/// guest reaches it (`guest_host:port`), carrying the session's
/// [`GuestAccessKey`] as the proxy URL's credentials (decision Q64), and
/// `NO_PROXY` replaced by the guest's loopback only.
pub fn guest_proxy_env(
    guest_host: &str,
    port: u16,
    key: &GuestAccessKey,
) -> Vec<(&'static str, String)> {
    let host = if guest_host.contains(':') && !guest_host.starts_with('[') {
        format!("[{guest_host}]")
    } else {
        guest_host.to_string()
    };
    let url = format!("http://{GUEST_PROXY_USER}:{}@{host}:{port}", key.expose());
    vec![
        ("HTTPS_PROXY", url.clone()),
        ("https_proxy", url),
        ("NO_PROXY", NO_PROXY_HOSTS.to_string()),
        ("no_proxy", NO_PROXY_HOSTS.to_string()),
    ]
}

/// Expands the launcher's `--child-env-template` assignments once the relay
/// address is known.
pub type ChildEnvExpander =
    Box<dyn FnOnce(SocketAddr) -> std::io::Result<Vec<(String, String)>> + Send>;

/// One relay launch: the remote proxy, the verified CA, the credential and
/// the agent command (`raw-tls-mitm-launch --remote-proxy ...`).
pub struct RelayLaunch {
    /// The remote proxy's origin.
    pub remote: LlmProxyUrl,
    /// The verified CA certificate the launcher checked.
    pub ca_path: PathBuf,
    /// Its fingerprint, re-checked here before anything trusts the file.
    pub ca_sha256: String,
    /// The device credential, read from the credential pipe.
    pub credential: RelayCredential,
    /// Where to dial the remote proxy instead of its URL's `host:port`
    /// ([`RelayTarget::dial`]).
    pub dial: Option<SocketAddr>,
    /// The launch's output directory (`launcher.json`, the CA copy, the
    /// augmented bundle, child logs).
    pub out_dir: PathBuf,
    /// The loopback address the relay binds.
    pub listen: std::net::IpAddr,
    /// Which trust variables the agent gets.
    pub trust: crate::trust_env::TrustEnvFlags,
    /// Extra child environment assignments.
    pub child_env: ChildEnvExpander,
    /// Inherit the child's stdio instead of writing it to the output dir.
    pub inherit_child_stdio: bool,
    /// Strip `AH_CMDTRACE_SKIP_REWRITE` from the child, as the local launch
    /// does for native agents.
    pub strip_cmdtrace_skip_guard: bool,
    /// The session-scoped hosts the session's placeholder login needs
    /// (`--remote-proxy-session-host`; [`DeviceRelay::bind`]).
    pub session_hosts: Vec<String>,
    /// The session's credential shim, when the launcher runs one
    /// (`--remote-proxy-credential-shim-*`; its key is on the credential
    /// pipe).
    pub credential_shim: Option<super::shim_link::CredentialShimLaunch>,
    /// The recorder's notification socket (`--notification-socket`): the
    /// relay binds it and reports the session's traffic sources on it
    /// ([`super::traffic_report`]). `None` reports nothing.
    pub notification_socket: Option<PathBuf>,
    /// The recorder's notification sink (`--notification-sink`), for a relay
    /// the sandbox keeps from binding where the recorder connects.
    pub notification_sink: Option<PathBuf>,
    /// The agent command and its arguments.
    pub command: Vec<String>,
}

/// Run one relay launch: verify the CA file, bind the relay, start the agent
/// pointed at it, and return the agent's exit code once it exits.
///
/// Nothing the agent can read holds the credential: it is not in the child's
/// environment or argv, and nothing written to `out_dir` contains it.
pub async fn run_launch(launch: RelayLaunch) -> Result<i32, RelayError> {
    let RelayLaunch {
        remote,
        ca_path,
        ca_sha256,
        credential,
        dial,
        out_dir,
        listen,
        trust,
        child_env,
        inherit_child_stdio,
        strip_cmdtrace_skip_guard,
        session_hosts,
        credential_shim,
        notification_socket,
        notification_sink,
        command,
    } = launch;
    let Some(program) = command.first() else {
        return Err(RelayError::Invalid("child command is required".to_string()));
    };
    let shim_key = credential.shim_key();
    if credential_shim.is_some() && shim_key.is_none() {
        return Err(RelayError::Credential(
            "a credential shim was requested, but the credential pipe carried no shim key"
                .to_string(),
        ));
    }
    let ca_pem = load_verified_ca(&ca_path, &ca_sha256, remote.bare_host())?;
    // Owner-only from the capture root down (decision Q115).
    crate::capture_dir::create_private_dir_all(&out_dir)?;
    // Held until this function returns, after the agent has exited, so the
    // `/tmp` cleaner cannot delete the CA copy below while the session runs
    // ([`crate::capture_dir::hold_launch_dir`]).
    let _launch_dir_hold = crate::capture_dir::hold_launch_dir_or_warn(&out_dir);
    // Room for many tunnels at once; the agent keeps the limit it would have
    // had (decision Q115, [`super::fd_limit`]).
    #[cfg(unix)]
    let original_nofile = match super::fd_limit::raise_soft_limit() {
        Ok(previous) => {
            if let Some(previous) = previous {
                tracing::debug!(
                    from = previous.soft,
                    hard = previous.hard,
                    "device relay: raised its descriptor limit"
                );
            }
            previous
        }
        Err(error) => {
            tracing::warn!(%error, "device relay: cannot raise its descriptor limit");
            None
        }
    };
    let trusted_ca = out_dir.join(REMOTE_CA_FILE_NAME);
    std::fs::write(&trusted_ca, &ca_pem)?;

    let relay = DeviceRelay::bind(
        SocketAddr::new(listen, 0),
        RelayTarget {
            url: remote.clone(),
            ca_pem,
            credential,
            dial,
        },
        &session_hosts,
    )
    .await?;
    // Decision Q104: every request the relay answers is logged in the
    // launch's directory, refusals above all.
    let tunnel_log = relay.tunnel_log();
    let tunnel_log_path = out_dir.join(super::relay_log::TUNNEL_LOG_FILE_NAME);
    if let Err(error) = tunnel_log.open_file(&tunnel_log_path) {
        tracing::warn!(path = %tunnel_log_path.display(), %error, "device relay: cannot open the tunnel log");
    }
    let relay_addr = relay.local_addr()?;
    let shim_link = relay.credential_shim_link();
    let records_reader = relay.capture_records_reader();
    let relay_task = tokio::spawn(relay.run());
    // The session's traffic sources, reported to the recorder
    // (specs/LLM-Traffic-Sources.md). The socket is bound, and the sink
    // taken, before the agent starts, so nothing the agent runs can take
    // them first. A socket that cannot be bound reports nothing and leaves
    // the agent's traffic unaffected.
    let traffic_report = match notification_socket.as_deref() {
        Some(socket) => {
            match super::traffic_report::ReportSocket::start(socket, notification_sink.as_deref())
                .await
            {
                Ok(report_socket) => {
                    let capture_session_id = records_reader
                        .as_ref()
                        .map(|reader| reader.capture_session_id().to_string())
                        .unwrap_or_default();
                    let reporter = super::traffic_report::TrafficReporter::new(
                        report_socket.sender(),
                        records_reader,
                        Arc::clone(&tunnel_log),
                        capture_session_id,
                        remote.origin().to_string(),
                    );
                    let (stop, stopped) = tokio::sync::oneshot::channel();
                    let task = tokio::spawn(reporter.run_until(stopped));
                    Some((report_socket, stop, task))
                }
                Err(error) => {
                    tracing::warn!(
                        socket = %socket.display(),
                        %error,
                        "device relay: cannot bind the notification socket; the session's \
                         traffic records will not reach the recorder"
                    );
                    None
                }
            }
        }
        None => None,
    };

    let metadata = serde_json::json!({
        "mode": "remote-relay",
        "relay_listener": relay_addr.to_string(),
        "remote_proxy": remote.origin(),
        "remote_proxy_dial": dial.map(|dial| dial.to_string()),
        "ca_cert": trusted_ca,
        "ca_sha256": ca_sha256.trim().to_ascii_lowercase(),
        "inherit_child_stdio": inherit_child_stdio,
        // Every request the relay answered (decision Q104).
        "tunnel_log": tunnel_log_path,
        // What the session's credential shim runs beside (never its key).
        "credential_shim": credential_shim.as_ref().map(|shim| serde_json::json!({
            "agent": shim.agent.cli_arg(),
            "version": shim.version,
            "layout": super::shim_link::layout_arg(shim.layout),
            "root": shim.root,
        })),
    });
    std::fs::write(
        out_dir.join("launcher.json"),
        serde_json::to_vec_pretty(&metadata).map_err(std::io::Error::other)?,
    )?;

    let mut child = tokio::process::Command::new(program);
    child.args(&command[1..]).stdin(std::process::Stdio::inherit());
    #[cfg(unix)]
    if let Some(previous) = original_nofile {
        super::fd_limit::restore_in_child(&mut child, previous);
    }
    if inherit_child_stdio {
        child
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit());
    } else {
        child
            .stdout(std::fs::File::create(out_dir.join("child.stdout.log"))?)
            .stderr(std::fs::File::create(out_dir.join("child.stderr.log"))?);
    }
    // As in the local launch: an Agent Harbor launcher marked this process as
    // the agent's launcher, so the agent is marked as started by it.
    if std::env::var_os(ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV).is_some() {
        child.env(
            ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV,
            std::process::id().to_string(),
        );
    }
    if strip_cmdtrace_skip_guard {
        child.env_remove("AH_CMDTRACE_SKIP_REWRITE");
    }
    // As in the local launch: the telemetry vendors' credentials stop at this
    // wrapper, whose exporter read them.
    crate::otel::withhold_telemetry_credentials_from_the_agent(child.as_std_mut());
    for (key, value) in child_env(relay_addr)? {
        child.env(key, value);
    }
    // The relay's variables come after the templates, so no template can
    // point the agent around the relay.
    for (key, value) in agent_proxy_env(relay_addr) {
        child.env(key, value);
    }
    crate::trust_env::TrustEnv::build(&trusted_ca, &out_dir, trust)?.apply_to(&mut child);

    if !inherit_child_stdio {
        #[allow(clippy::disallowed_methods)]
        {
            println!(
                "[llm-api-proxy] device relay {relay_addr} -> {}",
                remote.origin()
            );
        }
    }
    // The shim starts just before the agent, so no step that can fail
    // between them leaves it running without one, and ends with it.
    let shim_task = match (&credential_shim, shim_key, shim_link) {
        (Some(launch), Some(key), Some(link)) => {
            Some(tokio::spawn(link.serve(launch.clone(), key)))
        }
        _ => None,
    };
    // The agent draws on the terminal this process shares with it: while it
    // runs, nothing of this process's goes to stderr (its log is a file; the
    // refused-tunnel summary below waits for the agent's exit as before).
    // The supervisor this process runs under is not the agent's: it reads
    // the record's name, the agent does not inherit it (see
    // `ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV`).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    child.env_remove(ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV);
    let stderr_reservation = inherit_child_stdio.then(ah_logging::reserve_stderr);
    // The relay's caller waits for it in the agent's place, as for the local
    // launch, so a stop addressed to the relay must reach the agent, and the
    // agent must not outlive it. On Linux and macOS the agent runs as this
    // process's stand-in (`ah_proc_contain::forward_signals`): `SIGHUP`, `SIGINT` and
    // `SIGTERM` are passed on, the agent dies with this process, the exit
    // code is the agent's, and the reservation ends into the log file only
    // when this process exits because of a stop
    // (`terminal_reservation::run_agent_as_stand_in`). It blocks on a thread
    // of its own that lives until the agent exits: the parent-death signal
    // belongs to the thread that forked the agent. The clean-up below then
    // runs after a stop too.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let exit_code: std::io::Result<i32> = {
        let mut agent = child.into_std();
        match tokio::task::spawn_blocking(move || {
            crate::terminal_reservation::run_agent_as_stand_in(&mut agent, stderr_reservation)
        })
        .await
        {
            Ok(exit_code) => exit_code,
            Err(join_error) => Err(std::io::Error::other(join_error)),
        }
    };
    // Elsewhere a stop is not passed on and ends this process at once, after
    // the notices kept from the terminal are written to the log file.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let exit_code: std::io::Result<i32> = {
        #[cfg(unix)]
        let kept_notices_on_stop = crate::terminal_reservation::KeptNoticesOnStop::while_reserved(
            stderr_reservation.is_some(),
        );
        let status = child.status().await;
        #[cfg(unix)]
        drop(kept_notices_on_stop);
        drop(stderr_reservation);
        status.map(|status| status.code().unwrap_or(128))
    };
    // The agent is gone: its shim goes with it, which closes its link, and
    // the proxy detaches the session's channel.
    if let Some(shim_task) = shim_task {
        shim_task.abort();
        let _ = shim_task.await;
    }
    relay_task.abort();
    let _ = relay_task.await;
    // The final report: every tunnel the relay answered is logged now, and
    // the proxy has logged the agent's last request.
    if let Some((report_socket, stop, task)) = traffic_report {
        let _ = stop.send(());
        let _ = task.await;
        report_socket.finish().await;
    }
    // The agent has exited, so the terminal is the operator's again: say
    // what the relay refused (decision Q104).
    if let Some(line) = tunnel_log.summary_line() {
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("{line}");
        }
    }
    Ok(exit_code?)
}

#[cfg(test)]
mod tests {
    //! Pure parsing and the payload/credential rules, and the relay's dial of
    //! the proxy against real loopback TLS listeners. The relay's network
    //! behaviour end to end is covered by `tests/device_relay.rs` against the
    //! real `serve-remote`.
    //!
    //! # Mocks
    //!
    //! - **Scripted lookup** in the dial test: the relay's lookup is replaced by
    //!   one that answers from a script, so a name can resolve to an impostor,
    //!   then to the proxy, then fail. Justification: the system resolver
    //!   cannot be made to do that on demand.

    use super::*;

    const ID: &str = "0190f1d2-3a4b-7c5d-8e6f-0123456789ab";

    /// The sweeps of closed sessions' directories know a remote launch's
    /// directory by the files the relay and `ah` write into it, so a renamed
    /// file must be renamed there too.
    #[test]
    fn the_capture_sweeps_know_a_relays_directory() {
        for name in [
            REMOTE_CA_FILE_NAME,
            CAPTURE_SESSION_REQUEST_FILE_NAME,
            super::super::relay_log::TUNNEL_LOG_FILE_NAME,
        ] {
            assert!(
                crate::capture_dir::LAUNCH_ARTIFACTS.contains(&name),
                "{name}"
            );
        }
    }

    /// A loopback TLS listener presenting a `localhost` leaf of `ca`, which
    /// completes each handshake and then holds the connection open.
    async fn tls_listener(ca: &crate::mitm::GeneratedCa) -> SocketAddr {
        use tokio_rustls::rustls::ServerConfig;
        use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let leaf = crate::mitm::issue_server_certificate(
            &ca.cert_pem,
            &ca.key_pem,
            &["localhost".to_string()],
        )
        .expect("leaf");
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(leaf.cert_der)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("TLS config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acceptor.accept(stream).await {
                        let mut byte = [0_u8; 1];
                        let _ = tls.read(&mut byte).await;
                    }
                });
            }
        });
        addr
    }

    /// Decision Q112: the relay remembers an address only once a handshake
    /// with it has completed against the verified CA. An impostor that
    /// answers for the proxy's name with another CA's certificate is refused
    /// and never remembered; the verified proxy is; and when the lookup fails
    /// later, the dial reaches the verified proxy at its remembered address
    /// and the handshake still verifies it.
    #[tokio::test]
    async fn dial_remembers_only_an_address_that_completed_a_verified_handshake() {
        let verified = crate::mitm::generate_ca("relay-dial-test-verified-ca").expect("CA");
        let impostor_ca = crate::mitm::generate_ca("relay-dial-test-impostor-ca").expect("CA");
        let proxy = tls_listener(&verified).await;
        let impostor = tls_listener(&impostor_ca).await;

        let credential = RelayCredential::parse(
            format!(r#"{{"capture_session_id":"{ID}","token":"ahpx_fake_token"}}"#).as_bytes(),
        )
        .expect("credential");
        let mut relay = DeviceRelay::bind_with_hosts(
            "127.0.0.1:0".parse().expect("listen"),
            RelayTarget {
                url: LlmProxyUrl::parse(&format!("https://localhost:{}", proxy.port()))
                    .expect("url"),
                ca_pem: verified.cert_pem.clone(),
                credential,
                dial: None,
            },
            BTreeSet::new(),
        )
        .await
        .expect("bind");
        // The name resolves to the impostor, then to the proxy, then fails.
        let script = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            Some(impostor),
            Some(proxy),
            None,
        ])));
        let lookup: super::super::relay_dial::Lookup = Arc::new(move |_host, _port| {
            let answer = script.lock().expect("script").pop_front().flatten();
            Box::pin(async move {
                answer
                    .map(|addr| vec![addr])
                    .ok_or_else(|| std::io::Error::from_raw_os_error(16))
            })
        });
        Arc::get_mut(&mut relay.inner).expect("sole owner").dialer = Dialer::with(
            Route::Name {
                host: "localhost".to_string(),
                port: proxy.port(),
            },
            lookup,
            vec![],
            Duration::from_secs(5),
        );
        let inner = relay.inner.clone();

        assert!(
            matches!(dial_remote(&inner).await, Err(RemoteDialError::Tls(_))),
            "the impostor's certificate is refused"
        );
        assert_eq!(
            inner.dialer.remembered(),
            None,
            "the impostor is not remembered"
        );

        assert!(
            dial_remote(&inner).await.is_ok(),
            "the verified proxy is reached"
        );
        assert_eq!(inner.dialer.remembered(), Some(proxy), "and remembered");

        assert!(
            dial_remote(&inner).await.is_ok(),
            "a failed lookup reaches the verified proxy at its remembered address"
        );
        assert_eq!(inner.dialer.remembered(), Some(proxy));
    }

    /// A target the stand-in proxy refuses `403`, as the real proxy refuses
    /// a host outside its routes.
    #[cfg(unix)]
    const REFUSED_BY_PROXY: &str = "refused.example.com";

    /// A loopback stand-in for the remote proxy's TLS listener: a
    /// `localhost` leaf of `ca`, which answers a `CONNECT` to
    /// [`REFUSED_BY_PROXY`] `403` with a JSON error, and any other `CONNECT`
    /// `200`, then echoes the tunnel's bytes.
    #[cfg(unix)]
    async fn connect_proxy_listener(ca: &crate::mitm::GeneratedCa) -> SocketAddr {
        use tokio_rustls::rustls::ServerConfig;
        use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let leaf = crate::mitm::issue_server_certificate(
            &ca.cert_pem,
            &ca.key_pem,
            &["localhost".to_string()],
        )
        .expect("leaf");
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("TLS versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(leaf.cert_der)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("TLS config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Ok((head, _)) = read_head(&mut tls).await else {
                        return;
                    };
                    if String::from_utf8_lossy(&head).contains(REFUSED_BY_PROXY) {
                        let body = r#"{"error":"remote_proxy_connect_unrouted"}"#;
                        let _ = tls
                            .write_all(
                                format!(
                                    "HTTP/1.1 403 Forbidden\r\ncontent-length: {}\r\n\r\n{body}",
                                    body.len()
                                )
                                .as_bytes(),
                            )
                            .await;
                        let _ = tls.shutdown().await;
                        return;
                    }
                    if tls.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.is_ok() {
                        let (mut reader, mut writer) = tokio::io::split(tls);
                        let _ = tokio::io::copy(&mut reader, &mut writer).await;
                    }
                });
            }
        });
        addr
    }

    /// What the agent got for one `CONNECT`.
    #[cfg(unix)]
    #[derive(Debug)]
    struct TunnelAnswer {
        /// The status line.
        status_line: String,
        /// The refusal's JSON body, when the tunnel was refused.
        body: Option<serde_json::Value>,
    }

    /// Open a tunnel to `target` through the relay at `relay` as an agent
    /// does, and when it opens, check that bytes cross it.
    #[cfg(unix)]
    async fn agent_tunnel(relay: SocketAddr, target: &str) -> TunnelAnswer {
        let mut stream = TcpStream::connect(relay).await.expect("relay");
        stream
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .expect("write");
        let (head, rest) = read_head(&mut stream).await.expect("an answer");
        let head = String::from_utf8_lossy(&head).to_string();
        let status_line = head.lines().next().unwrap_or_default().to_string();
        if status_line.contains(" 200 ") {
            assert!(rest.is_empty(), "no bytes before the agent's own");
            stream.write_all(b"ping").await.expect("write");
            let mut echo = [0_u8; 4];
            stream.read_exact(&mut echo).await.expect("echo");
            assert_eq!(&echo, b"ping", "the tunnel carries bytes");
            return TunnelAnswer {
                status_line,
                body: None,
            };
        }
        let mut body = rest;
        let _ = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut body)).await;
        TunnelAnswer {
            status_line,
            body: serde_json::from_slice(&body).ok(),
        }
    }

    /// What the scripted lookup answers ([`FaultyNetwork`]).
    #[cfg(unix)]
    const LOOKUP_PROXY: u8 = 0;
    #[cfg(unix)]
    const LOOKUP_ENFILE: u8 = 1;
    #[cfg(unix)]
    const LOOKUP_EMFILE: u8 = 2;
    #[cfg(unix)]
    const LOOKUP_HANGS: u8 = 3;
    #[cfg(unix)]
    const LOOKUP_IMPOSTOR: u8 = 4;
    #[cfg(unix)]
    const LOOKUP_ONLY_DEAD: u8 = 5;

    /// The network a relay under test sees: what its lookup answers, and
    /// whether every connect fails with `EHOSTUNREACH` (a route that is
    /// down), switched by the test while the relay runs.
    #[cfg(unix)]
    struct FaultyNetwork {
        lookup: std::sync::atomic::AtomicU8,
        unreachable: std::sync::atomic::AtomicBool,
        proxy: SocketAddr,
        impostor: SocketAddr,
        dead: SocketAddr,
    }

    #[cfg(unix)]
    impl FaultyNetwork {
        fn set_lookup(&self, mode: u8) {
            self.lookup.store(mode, std::sync::atomic::Ordering::SeqCst);
        }

        fn set_unreachable(&self, unreachable: bool) {
            self.unreachable.store(unreachable, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A real relay (its listener, its connection handling, its TLS to the
    /// proxy, its tunnel log) whose lookup and connect see `network`, with a
    /// short retry schedule and lookup timeout.
    #[cfg(unix)]
    async fn relay_on(
        network: &Arc<FaultyNetwork>,
        ca: &crate::mitm::GeneratedCa,
    ) -> (RelayHandle, Arc<TunnelLog>) {
        use std::sync::atomic::Ordering;
        let credential = RelayCredential::parse(
            format!(r#"{{"capture_session_id":"{ID}","token":"ahpx_fake_token"}}"#).as_bytes(),
        )
        .expect("credential");
        let mut relay = DeviceRelay::bind_with_hosts(
            "127.0.0.1:0".parse().expect("listen"),
            RelayTarget {
                url: LlmProxyUrl::parse(&format!("https://localhost:{}", network.proxy.port()))
                    .expect("url"),
                ca_pem: ca.cert_pem.clone(),
                credential,
                dial: None,
            },
            [
                "api.anthropic.com".to_string(),
                REFUSED_BY_PROXY.to_string(),
            ]
            .into(),
        )
        .await
        .expect("bind");
        let lookup_network = Arc::clone(network);
        let lookup: super::super::relay_dial::Lookup = Arc::new(move |_host, _port| {
            let network = Arc::clone(&lookup_network);
            Box::pin(async move {
                match network.lookup.load(Ordering::SeqCst) {
                    LOOKUP_ENFILE => Err(std::io::Error::from_raw_os_error(libc::ENFILE)),
                    LOOKUP_EMFILE => Err(std::io::Error::from_raw_os_error(libc::EMFILE)),
                    LOOKUP_HANGS => std::future::pending().await,
                    LOOKUP_IMPOSTOR => Ok(vec![network.impostor]),
                    LOOKUP_ONLY_DEAD => Ok(vec![network.dead]),
                    _ => Ok(vec![network.proxy]),
                }
            })
        });
        let connect_network = Arc::clone(network);
        let connect: super::super::relay_dial::Connect = Arc::new(move |addr| {
            let unreachable = connect_network.unreachable.load(Ordering::SeqCst);
            Box::pin(async move {
                if unreachable {
                    Err(std::io::Error::from_raw_os_error(libc::EHOSTUNREACH))
                } else {
                    TcpStream::connect(addr).await
                }
            })
        });
        Arc::get_mut(&mut relay.inner).expect("sole owner").dialer = Dialer::with(
            Route::Name {
                host: "localhost".to_string(),
                port: network.proxy.port(),
            },
            lookup,
            vec![Duration::from_millis(5); 4],
            Duration::from_secs(5),
        )
        .with_connect(connect)
        .with_lookup_timeout(Duration::from_millis(50));
        let log = relay.tunnel_log();
        (relay.spawn().expect("spawn"), log)
    }

    /// A network whose proxy is a [`connect_proxy_listener`] of `ca`, with
    /// an impostor of another CA beside it and a loopback port nothing
    /// listens on.
    #[cfg(unix)]
    async fn faulty_network(ca: &crate::mitm::GeneratedCa) -> Arc<FaultyNetwork> {
        let impostor_ca = crate::mitm::generate_ca("relay-scenario-impostor-ca").expect("CA");
        let dead = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("addr");
        Arc::new(FaultyNetwork {
            lookup: std::sync::atomic::AtomicU8::new(LOOKUP_PROXY),
            unreachable: std::sync::atomic::AtomicBool::new(false),
            proxy: connect_proxy_listener(ca).await,
            impostor: tls_listener(&impostor_ca).await,
            dead,
        })
    }

    #[cfg(unix)]
    fn refusal(answer: &TunnelAnswer) -> (String, String) {
        assert!(answer.status_line.contains(" 502 "), "{answer:?}");
        let body = answer.body.as_ref().expect("a JSON body");
        (
            body["error"].as_str().unwrap_or_default().to_string(),
            body["message"].as_str().unwrap_or_default().to_string(),
        )
    }

    /// Decision Q115, the scenario of the macOS device: a relay that worked,
    /// then a full file table (lookups fail with `ENFILE`, then `EMFILE`) and
    /// a route to the proxy that is down (`EHOSTUNREACH` on every connect).
    /// Every tunnel meanwhile is refused `502` with a message naming the
    /// cause, and once the faults clear the very next tunnel opens in the
    /// same relay: nothing in it stays failed.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_relay_names_a_lookup_and_route_outage_and_recovers_without_a_restart() {
        let ca = crate::mitm::generate_ca("relay-scenario-ca").expect("CA");
        let network = faulty_network(&ca).await;
        let (relay, log) = relay_on(&network, &ca).await;
        let addr = relay.local_addr();
        let provider = "api.anthropic.com:443";

        let answer = agent_tunnel(addr, provider).await;
        assert!(answer.status_line.contains(" 200 "), "{answer:?}");

        network.set_unreachable(true);
        for (mode, errno) in [(LOOKUP_ENFILE, "(ENFILE)"), (LOOKUP_EMFILE, "(EMFILE)")] {
            network.set_lookup(mode);
            let (code, message) = refusal(&agent_tunnel(addr, provider).await);
            assert_eq!(code, "remote_relay_proxy_lookup_failed");
            assert!(
                message.starts_with("proxy lookup failed: ") && message.contains(errno),
                "{message}"
            );
            assert!(
                message.contains("; last working address: ")
                    && message.contains("(EHOSTUNREACH), retried 4 times"),
                "{message}"
            );
        }
        // The lookup works again but the route is still down.
        network.set_lookup(LOOKUP_PROXY);
        for _ in 0..3 {
            let (code, message) = refusal(&agent_tunnel(addr, provider).await);
            assert_eq!(code, "remote_relay_proxy_unreachable");
            assert!(message.starts_with("proxy unreachable: "), "{message}");
            assert!(
                message.ends_with("(EHOSTUNREACH), retried 4 times"),
                "{message}"
            );
            assert!(!message.contains("127.0.0.1"), "no address: {message}");
            assert!(!message.contains("ahpx_fake_token"), "no token");
        }

        // The faults clear: the next tunnel opens, in the same relay.
        network.set_unreachable(false);
        let answer = agent_tunnel(addr, provider).await;
        assert!(answer.status_line.contains(" 200 "), "{answer:?}");

        let summary = log.summary_line().expect("refusals");
        assert!(
            summary.contains(
                "refused 5 request(s) the agent made: api.anthropic.com: 3 \
                 remote_relay_proxy_unreachable ("
            ),
            "the most frequent cause first: {summary}"
        );
        relay.shutdown().await;
    }

    /// Decision Q115: a lookup that answers, but only with an address that
    /// cannot be reached, and leaves out the proven one, which is the only
    /// reachable address. The tunnel opens through the proven address.
    /// Before Q115 it was refused `remote_relay_proxy_unreachable`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_lookup_that_leaves_out_the_proven_address_still_opens_the_tunnel() {
        let ca = crate::mitm::generate_ca("relay-scenario-ca").expect("CA");
        let network = faulty_network(&ca).await;
        let (relay, log) = relay_on(&network, &ca).await;
        let addr = relay.local_addr();
        let answer = agent_tunnel(addr, "api.anthropic.com:443").await;
        assert!(answer.status_line.contains(" 200 "), "{answer:?}");
        network.set_lookup(LOOKUP_ONLY_DEAD);
        for _ in 0..3 {
            let answer = agent_tunnel(addr, "api.anthropic.com:443").await;
            assert!(answer.status_line.contains(" 200 "), "{answer:?}");
        }
        assert_eq!(log.summary_line(), None, "nothing was refused");
        relay.shutdown().await;
    }

    /// The open file descriptors of this process.
    #[cfg(unix)]
    fn open_fds() -> usize {
        // Linux lists them in `/proc/self/fd`; macOS and the BSDs in
        // `/dev/fd`. Either listing holds the directory's own descriptor
        // while it is read, the same in every count.
        let dir = if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        };
        std::fs::read_dir(dir).expect("the descriptor listing").count()
    }

    /// One round of [`the_relay_gives_back_every_descriptor_its_tunnels_open`]:
    /// a tunnel opened, and one refused in each way the relay refuses one.
    #[cfg(unix)]
    async fn fd_round(network: &FaultyNetwork, addr: SocketAddr, unreachable_target: &str) {
        let provider = "api.anthropic.com:443";
        network.set_unreachable(false);
        network.set_lookup(LOOKUP_PROXY);
        assert!(agent_tunnel(addr, provider).await.status_line.contains(" 200 "));
        let refused = agent_tunnel(addr, &format!("{REFUSED_BY_PROXY}:443")).await;
        assert!(refused.status_line.contains(" 403 "), "{refused:?}");
        let local = agent_tunnel(addr, unreachable_target).await;
        assert!(local.status_line.contains(" 502 "), "{local:?}");
        network.set_lookup(LOOKUP_IMPOSTOR);
        let (code, _) = refusal(&agent_tunnel(addr, provider).await);
        assert_eq!(code, "remote_relay_proxy_tls_failed");
        network.set_unreachable(true);
        network.set_lookup(LOOKUP_PROXY);
        let (code, _) = refusal(&agent_tunnel(addr, provider).await);
        assert_eq!(code, "remote_relay_proxy_unreachable");
        network.set_lookup(LOOKUP_ENFILE);
        let (code, _) = refusal(&agent_tunnel(addr, provider).await);
        assert_eq!(code, "remote_relay_proxy_lookup_failed");
        network.set_lookup(LOOKUP_HANGS);
        let (code, message) = refusal(&agent_tunnel(addr, provider).await);
        assert_eq!(code, "remote_relay_proxy_lookup_failed");
        assert!(message.contains("timed out"), "{message}");
        let mut get = TcpStream::connect(addr).await.expect("relay");
        get.write_all(b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .expect("write");
        let mut answer = Vec::new();
        let _ = get.read_to_end(&mut answer).await;
        assert!(answer.starts_with(b"HTTP/1.1 405 "));
    }

    /// The relay gives back every descriptor it opens: many tunnels through
    /// the real relay, opened and refused in every way it refuses one (the
    /// proxy unreachable, a failed and a timed-out lookup, an untrusted
    /// certificate, a refusal of the proxy, a target the device cannot
    /// reach, a request that is not `CONNECT`), and the process's descriptor
    /// count is back at its baseline. On the macOS device two relays held 28
    /// descriptors each after 47 hours; this pins that there is no leak.
    ///
    /// The count is of the whole process, so the test needs a process of its
    /// own. nextest runs every test in one; any other harness that would
    /// run it beside other tests gets it re-run alone in a child process
    /// instead (never skipped).
    #[cfg(unix)]
    #[test]
    fn the_relay_gives_back_every_descriptor_its_tunnels_open() {
        if !crate::remote::test_process::isolated(
            module_path!(),
            "the_relay_gives_back_every_descriptor_its_tunnels_open",
        ) {
            return;
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let ca = crate::mitm::generate_ca("relay-fd-ca").expect("CA");
            let network = faulty_network(&ca).await;
            let (relay, log) = relay_on(&network, &ca).await;
            let addr = relay.local_addr();
            let unreachable_target = network.dead.to_string();
            // A first round opens what stays open for the relay's life (the
            // runtime's own descriptors, the resolver, TLS state).
            fd_round(&network, addr, &unreachable_target).await;
            let baseline = open_fds();
            for _ in 0..25 {
                fd_round(&network, addr, &unreachable_target).await;
            }
            let mut now = open_fds();
            for _ in 0..100 {
                if now <= baseline {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                now = open_fds();
            }
            assert!(
                now <= baseline,
                "the relay holds {now} descriptors after 26 rounds of tunnels, {baseline} after \
                 the first"
            );
            assert!(
                log.refusals().iter().map(|refusal| refusal.count).sum::<usize>() >= 26 * 6,
                "every refusal was made"
            );
            relay.shutdown().await;
        });
    }

    #[test]
    fn credential_payload_round_trips_and_redacts() {
        let payload = format!(r#"{{"capture_session_id":"{ID}","token":"ahpx_fake_token"}}"#);
        let credential = RelayCredential::parse(payload.as_bytes()).expect("valid payload");
        assert_eq!(credential.capture_session_id(), ID);
        let expected =
            base64::engine::general_purpose::STANDARD.encode(format!("{ID}:ahpx_fake_token"));
        assert_eq!(
            credential.proxy_authorization(),
            format!("Basic {expected}")
        );
        let debug = format!("{credential:?}");
        assert!(
            !debug.contains("ahpx_fake_token") && !debug.contains(ID),
            "{debug}"
        );
    }

    #[test]
    fn credential_payload_rejects_bad_shapes_without_echoing_them() {
        for payload in [
            r#"{"capture_session_id":"a:b","token":"t"}"#.to_string(),
            r#"{"capture_session_id":"","token":"t"}"#.to_string(),
            format!(r#"{{"capture_session_id":"{ID}","token":"has space"}}"#),
            format!(r#"{{"capture_session_id":"{ID}","token":""}}"#),
            format!(r#"{{"capture_session_id":"{ID}","token":"t","extra":1}}"#),
            "not json secret-value".to_string(),
        ] {
            let error = RelayCredential::parse(payload.as_bytes()).expect_err(&payload);
            assert!(!error.to_string().contains("secret-value"), "{error}");
        }
        let oversized = vec![b'a'; MAX_CREDENTIAL_BYTES + 1];
        assert!(RelayCredential::parse(&oversized).is_err());
    }

    /// The credential shim's key travels on the credential pipe beside the
    /// token: parsed, redacted, and refused when malformed.
    #[test]
    fn credential_payload_carries_the_shim_key() {
        let key = "ab12".repeat(16);
        let payload = format!(
            r#"{{"capture_session_id":"{ID}","token":"ahpx_fake_token","credential_shim_key":"{key}"}}"#
        );
        let credential = RelayCredential::parse(payload.as_bytes()).expect("valid payload");
        let parsed = credential.shim_key().expect("a shim key");
        assert!(
            parsed.matches(&ah_credentials::switch_shim::ShimKey::from_text(
                key.clone()
            ))
        );
        assert!(!format!("{credential:?}").contains(&key));
        // Without one, there is none.
        let plain = format!(r#"{{"capture_session_id":"{ID}","token":"ahpx_fake_token"}}"#);
        assert!(RelayCredential::parse(plain.as_bytes()).expect("plain").shim_key().is_none());
        for bad in ["", "has space", &"k".repeat(MAX_SHIM_KEY_BYTES + 1)] {
            let payload = format!(
                r#"{{"capture_session_id":"{ID}","token":"t","credential_shim_key":"{bad}"}}"#
            );
            assert!(
                RelayCredential::parse(payload.as_bytes()).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn connect_authority_parsing() {
        assert_eq!(
            split_authority("API.Anthropic.com.:443"),
            Some(("api.anthropic.com".to_string(), 443))
        );
        assert_eq!(
            split_authority("[::1]:8443"),
            Some(("::1".to_string(), 8443))
        );
        assert_eq!(split_authority("example.com"), None);
        assert_eq!(split_authority("example.com:0"), None);
        assert_eq!(split_authority("exa mple.com:443"), None);
    }

    #[test]
    fn request_head_parsing() {
        let head = parse_request_head(b"CONNECT api.anthropic.com:443 HTTP/1.1\r\n\r\n")
            .expect("CONNECT head");
        assert_eq!(head.method, "CONNECT");
        assert_eq!(head.target, "api.anthropic.com:443");
        assert!(parse_request_head(b"GARBAGE\r\n\r\n").is_none());
        assert!(parse_request_head(b"GET / HTTP/2\r\n\r\n").is_none());
    }

    #[test]
    fn guest_access_key_admits_only_its_own_basic_credentials() {
        let key = GuestAccessKey::generate().expect("key");
        let other = GuestAccessKey::generate().expect("key");
        assert_eq!(key.expose().len(), 64);
        assert_ne!(key, other, "every session gets a fresh key");
        let basic = |pair: &str| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair)
            )
        };
        assert!(key.admits(&basic(&format!("ah-guest:{}", key.expose()))));
        assert!(key.admits(&format!(
            "basic  {}",
            base64::engine::general_purpose::STANDARD.encode(format!("ah-guest:{}", key.expose()))
        )));
        for refused in [
            basic(&format!("ah-guest:{}", other.expose())),
            basic(&format!("someone:{}", key.expose())),
            basic(&format!("ah-guest:{}x", key.expose())),
            basic("ah-guest:"),
            format!("Bearer {}", key.expose()),
            "Basic not-base64!".to_string(),
            String::new(),
        ] {
            assert!(!key.admits(&refused), "{refused}");
        }
        assert!(!format!("{key:?}").contains(key.expose()));
    }

    #[test]
    fn guest_proxy_env_carries_the_key_in_the_proxy_url() {
        let key = GuestAccessKey::generate().expect("key");
        let env = guest_proxy_env("10.0.2.2", 4321, &key);
        let url = format!("http://ah-guest:{}@10.0.2.2:4321", key.expose());
        assert!(env.contains(&("HTTPS_PROXY", url.clone())));
        assert!(env.contains(&("https_proxy", url)));
        assert!(env.contains(&("NO_PROXY", NO_PROXY_HOSTS.to_string())));
        let env = guest_proxy_env("::1", 1, &key);
        assert!(env[0].1.ends_with("@[::1]:1"), "{}", env[0].1);
    }

    #[test]
    fn header_value_finds_a_header_case_insensitively() {
        let head =
            b"CONNECT a:443 HTTP/1.1\r\nHost: a:443\r\nproxy-AUTHORIZATION:  Basic x \r\n\r\n";
        assert_eq!(header_value(head, "Proxy-Authorization"), Some("Basic x"));
        assert_eq!(header_value(head, "missing"), None);
    }

    #[test]
    fn agent_proxy_env_points_at_the_relay_and_replaces_no_proxy() {
        let env = agent_proxy_env("127.0.0.1:4321".parse().expect("addr"));
        assert!(env.contains(&("HTTPS_PROXY", "http://127.0.0.1:4321".to_string())));
        assert!(env.contains(&("https_proxy", "http://127.0.0.1:4321".to_string())));
        assert!(env.contains(&("NO_PROXY", NO_PROXY_HOSTS.to_string())));
    }

    /// LRC-AREQ5: the replay file round-trips, and a request the proxy
    /// would refuse, a malformed file or a non-object placeholder is
    /// refused without being quoted.
    #[test]
    fn capture_session_replay_round_trips_and_refuses_what_the_proxy_would() {
        let request = serde_json::json!({ "ah_session_id": "ah-1", "agent": "claude" });
        let placeholder = serde_json::json!({ "shape": "codex-chatgpt", "account_id": "a" });
        for placeholder in [None, Some(placeholder)] {
            let replay = CaptureSessionReplay::new(&request, placeholder.clone()).expect("valid");
            let file = replay.to_file_bytes().expect("render");
            assert_eq!(CaptureSessionReplay::parse(&file).expect("parse"), replay);
            assert_eq!(replay.placeholder, placeholder);
        }
        let refused = [
            serde_json::json!({ "request": { "ah_session_id": "x y", "agent": "claude" } }),
            serde_json::json!({ "request": { "ah_session_id": "ah-1", "agent": "no-such-agent" } }),
            serde_json::json!({ "request": request, "placeholder": "secret-ish" }),
            serde_json::json!({ "request": request, "extra": 1 }),
        ];
        for file in refused {
            let error = CaptureSessionReplay::parse(file.to_string().as_bytes())
                .expect_err("refused")
                .to_string();
            assert!(
                !error.contains("secret-ish") && !error.contains("x y"),
                "{error}"
            );
        }
    }

    /// Decision Q118: the wait after a failed capture-session request
    /// doubles from the first wait up to the longest, never below the first.
    #[test]
    fn reopen_backoff_doubles_to_the_longest() {
        let backoff = ReopenBackoff::default();
        assert_eq!(backoff.first, Duration::from_secs(10));
        assert_eq!(backoff.longest, Duration::from_secs(300));
        let mut wait = backoff.first;
        let mut waits = vec![wait];
        for _ in 0..7 {
            wait = backoff.after_failure(wait);
            waits.push(wait);
        }
        assert_eq!(
            waits.iter().map(Duration::as_secs).collect::<Vec<_>>(),
            [10, 20, 40, 80, 160, 300, 300, 300]
        );
        assert_eq!(backoff.after_failure(Duration::ZERO), backoff.first);
        // The bounds are the relay's own: the replay file never carries them.
        let request = serde_json::json!({ "ah_session_id": "ah-1", "agent": "claude" });
        let short = ReopenBackoff {
            first: Duration::from_millis(5),
            longest: Duration::from_millis(20),
        };
        let replay = CaptureSessionReplay::new(&request, None).expect("valid").with_backoff(short);
        let parsed =
            CaptureSessionReplay::parse(&replay.to_file_bytes().expect("render")).expect("parse");
        assert_eq!(parsed.backoff, ReopenBackoff::default());
    }

    /// Decision Q118: the proxy's refusal of the relay's capture-session
    /// request is what the agent gets, status, code, body and `Retry-After`;
    /// an answer that names no code, or is no refusal, gives nothing.
    #[test]
    fn a_refused_capture_session_request_is_passed_on_as_the_proxy_answered_it() {
        let body = br#"{"error":"remote_proxy_no_account","message":"no account"}"#;
        let refusal =
            ProxyRefusal::of(403, b"HTTP/1.1 403 Forbidden\r\n\r\n", body).expect("a refusal");
        assert_eq!(refusal.code, "remote_proxy_no_account");
        let response = String::from_utf8(refusal.response()).expect("text");
        assert!(
            response.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "{response}"
        );
        assert!(response.contains(&format!("Content-Length: {}\r\n", body.len())));
        assert!(response.ends_with(std::str::from_utf8(body).expect("text")));
        assert!(!response.contains("Retry-After"));

        let unavailable = ProxyRefusal::of(
            503,
            b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 7\r\n\r\n",
            br#"{"error":"remote_proxy_token_verifier_unavailable"}"#,
        )
        .expect("a refusal");
        assert!(String::from_utf8_lossy(&unavailable.response()).contains("Retry-After: 7\r\n"));

        assert_eq!(ProxyRefusal::of(201, b"", body), None, "not a refusal");
        assert_eq!(ProxyRefusal::of(403, b"", b"not json"), None, "no code");
        assert_eq!(
            ProxyRefusal::of(403, b"", br#"{"error":""}"#),
            None,
            "empty code"
        );
        assert_eq!(
            ProxyRefusal::of(
                503,
                b"HTTP/1.1 503 X\r\nRetry-After: soon\r\n",
                br#"{"error":"x"}"#
            )
            .and_then(|refusal| refusal.retry_after),
            None,
            "only a delay in seconds is passed on"
        );
    }

    /// LRC-AREQ5: the relay's sessions in order, for the traffic report.
    #[test]
    fn session_succession_names_each_replacement() {
        let session = |id: &str| PresentedSession {
            capture_session_id: id.to_string(),
            authorization: String::new(),
        };
        let mut state = SessionState::new(session("a"));
        assert_eq!(state.after("a"), None);
        state.replace(session("b"));
        state.replace(session("c"));
        assert_eq!(state.after("a").as_deref(), Some("b"));
        assert_eq!(state.after("b").as_deref(), Some("c"));
        assert_eq!(state.after("c"), None);
        assert_eq!(state.after("unknown"), None);
        assert_eq!(state.current.capture_session_id, "c");
        for n in 0..MAX_REMEMBERED_SESSIONS {
            state.replace(session(&format!("s{n}")));
        }
        assert_eq!(state.succession.len(), MAX_REMEMBERED_SESSIONS, "bounded");
    }

    /// The payload every platform's hand-off carries (the Unix FIFO, the
    /// Windows named pipe of decision Q97): one JSON line that parses back
    /// to the same credential, the shim key included, with values that need
    /// JSON escaping kept intact.
    #[test]
    fn credential_payload_line_round_trips() {
        let line = credential_payload_line(ID, "ahpx_\"quoted\\token", None).expect("line");
        assert!(
            line.ends_with('\n') && line.matches('\n').count() == 1,
            "one line"
        );
        let credential = RelayCredential::parse(line.trim_end().as_bytes()).expect("parses");
        assert_eq!(credential.capture_session_id(), ID);
        assert_eq!(credential.token, "ahpx_\"quoted\\token");
        assert!(credential.shim_key().is_none());

        let key = ah_credentials::switch_shim::ShimKey::generate();
        let line = credential_payload_line(ID, "ahpx_fake", Some(&key)).expect("line");
        let credential = RelayCredential::parse(line.trim_end().as_bytes()).expect("parses");
        assert!(credential.shim_key().expect("the key").matches(&key));
    }

    /// An invalid credential is refused before any pipe exists, without
    /// echoing the token.
    #[test]
    fn credential_payload_line_refuses_invalid_credentials() {
        for (id, token) in [
            ("a:b", "ahpx_fake"),
            (ID, "has space"),
            (ID, ""),
            ("", "ahpx"),
        ] {
            let error = credential_payload_line(id, token, None).expect_err("refused");
            assert!(
                matches!(error, RelayError::Credential(_)) && !error.to_string().contains("ahpx"),
                "{error}"
            );
        }
        let long = "a".repeat(MAX_TOKEN_BYTES + 1);
        assert!(credential_payload_line(ID, &long, None).is_err());
    }

    /// The framing the readers share: nothing until a newline, the first
    /// line only, and a cap on a line that never ends.
    #[test]
    fn credential_line_frames_the_first_line() {
        let line = credential_payload_line(ID, "ahpx_fake", None).expect("line");
        let bytes = line.as_bytes();
        assert!(matches!(
            credential_line(&bytes[..bytes.len() - 1]),
            CredentialLine::Incomplete
        ));
        assert!(matches!(credential_line(b""), CredentialLine::Incomplete));
        let mut two_lines = bytes.to_vec();
        two_lines.extend_from_slice(b"garbage that is never parsed\n");
        match credential_line(&two_lines) {
            CredentialLine::Complete(Ok(credential)) => {
                assert_eq!(credential.capture_session_id(), ID);
            }
            other => panic!("expected the first line, got {other:?}"),
        }
        assert!(matches!(
            credential_line(b"not json\n"),
            CredentialLine::Complete(Err(RelayError::Credential(_)))
        ));
        assert!(matches!(
            credential_line(&vec![b'x'; MAX_CREDENTIAL_BYTES + 1]),
            CredentialLine::TooLarge
        ));
        assert!(matches!(
            credential_line(&vec![b'x'; MAX_CREDENTIAL_BYTES]),
            CredentialLine::Incomplete
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn credential_fifo_round_trips_and_is_unlinked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = create_credential_fifo(dir.path(), ID, "ahpx_fake").expect("create FIFO");
        let credential = read_credential_fifo(&fifo).await.expect("read FIFO");
        assert_eq!(credential.capture_session_id(), ID);
        assert_eq!(credential.token, "ahpx_fake");
        assert!(!fifo.exists(), "the FIFO is unlinked once read");
        assert!(
            !fifo.parent().expect("dir").exists(),
            "its directory is removed"
        );
        // Nothing can read it a second time.
        assert!(read_credential_fifo(&fifo).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn credential_fifo_hands_over_the_shim_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key = ah_credentials::switch_shim::ShimKey::generate();
        let fifo = create_credential_fifo_with_shim_key(dir.path(), ID, "ahpx_fake", Some(&key))
            .expect("create FIFO");
        let credential = read_credential_fifo(&fifo).await.expect("read FIFO");
        assert_eq!(credential.capture_session_id(), ID);
        assert!(credential.shim_key().expect("the key").matches(&key));
        assert!(!fifo.exists(), "the FIFO is unlinked once read");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn credential_fifo_refuses_files_links_and_open_modes() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        // A regular file holding a payload is refused.
        let private = dir.path().join("private");
        std::fs::create_dir(&private).expect("dir");
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let file = private.join("credential");
        std::fs::write(
            &file,
            format!("{{\"capture_session_id\":\"{ID}\",\"token\":\"ahpx_fake\"}}\n"),
        )
        .expect("write");
        let error = read_credential_fifo(&file).await.expect_err("a regular file is refused");
        assert!(error.to_string().contains("not a FIFO"), "{error}");

        // A symlink to a real FIFO is refused.
        let fifo = create_credential_fifo(dir.path(), ID, "ahpx_fake").expect("create FIFO");
        let link = private.join("link");
        std::os::unix::fs::symlink(&fifo, &link).expect("symlink");
        let error = read_credential_fifo(&link).await.expect_err("a symlink is refused");
        assert!(error.to_string().contains("not a FIFO"), "{error}");

        // A FIFO in a directory others can enter is refused.
        let fifo_dir = fifo.parent().expect("dir").to_path_buf();
        std::fs::set_permissions(&fifo_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let error = read_credential_fifo(&fifo).await.expect_err("an open directory is refused");
        assert!(error.to_string().contains("directory"), "{error}");
        std::fs::set_permissions(&fifo_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");

        // A FIFO others can open is refused.
        std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let error = read_credential_fifo(&fifo).await.expect_err("an open FIFO is refused");
        assert!(
            error.to_string().contains("no group or other access"),
            "{error}"
        );
        std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o600)).expect("chmod");

        // Restored, it reads.
        assert_eq!(
            read_credential_fifo(&fifo).await.expect("read").capture_session_id(),
            ID
        );
    }

    #[cfg(unix)]
    #[test]
    fn credential_fifo_refuses_an_invalid_credential_before_creating_anything() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(create_credential_fifo(dir.path(), "a:b", "ahpx_fake").is_err());
        assert!(create_credential_fifo(dir.path(), ID, "has space").is_err());
        assert_eq!(std::fs::read_dir(dir.path()).expect("list").count(), 0);
    }

    /// The records reader frames a kept-alive answer by its headers, found
    /// case-insensitively and never in the status line.
    #[test]
    fn answer_headers_are_read_case_insensitively() {
        let head = "HTTP/1.1 200 OK\r\nContent-Length: 42\r\nconnection: keep-alive\r\n\r\n";
        assert_eq!(answer_header(head, "content-length"), Some("42"));
        assert_eq!(answer_header(head, "Connection"), Some("keep-alive"));
        assert_eq!(answer_header(head, "content-type"), None);
        assert_eq!(
            answer_header("HTTP/1.1 200 OK\r\n\r\n", "HTTP/1.1 200 OK"),
            None
        );
    }
}
