// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IMAP inbound transport seam.
//!
//! ## M1 / M2 / M3 status
//!
//! - **M1**: shipped against the `async-imap` 0.11 crate so M3's
//!   production wiring can land without API churn — the implementations
//!   short-circuited to a `NotImplemented`-style error.  Mailpit 1.29.6
//!   has no IMAP listener so the M1 integration tests exercise
//!   [`super::client::MailpitHttpEmailApiClient`] (Mailpit's HTTP API)
//!   instead.
//!
//! - **M2**: implements [`validate_imap_credentials`] — opens an
//!   IMAP connection, runs LOGIN, runs LOGOUT, and reports success /
//!   failure.  Used by the per-tenant install handler
//!   (`crates/ah-rest-server/src/handlers/email_oauth.rs`) to validate
//!   the admin-supplied credentials before persisting the install
//!   row.  This is the only IMAP path that M2 needs — the polling /
//!   fetch / mark-seen surfaces continue to short-circuit to
//!   `EmailError::Invalid` (M3 lands them).
//!
//!   The validation path uses a plaintext TCP connection (no STARTTLS).
//!   Production deployments wrap the connection with TLS via
//!   `async-native-tls` in M3 — for the validation handshake against a
//!   trusted internal mailbox the plaintext path is adequate, and the
//!   M2 verification test exercises an embedded fake-IMAP TCP listener
//!   that doesn't speak TLS.
//!
//! - **M3**: ships the `MailboxPollWorker` supervisor which adds the
//!   IDLE wait-loop, the `tokio-rustls` TLS wrapper, and the reconnect
//!   policy from Slack M4's Socket Mode precedent.

use std::time::Duration;

use async_imap::Client;
use tokio::net::TcpStream;
use tokio_util::compat::TokioAsyncReadCompatExt;

use super::client::{EmailError, InboundMessageUid, RawEmail};

/// Outcome of an IMAP credentials validation attempt.
///
/// `Ok(())` — the server accepted the LOGIN command.  An error indicates
/// the connection succeeded but LOGIN was rejected, or the connection
/// itself failed.  The install handler maps the error variants to
/// the 400 response shape the spec calls out.
pub type ValidateImapResult = Result<(), EmailError>;

/// Connection timeout for the IMAP validation handshake.  The handler
/// runs this synchronously on the install POST, so the timeout is
/// short — admins won't tolerate a 30-second hang.
const IMAP_VALIDATE_TIMEOUT: Duration = Duration::from_secs(10);

/// Open a plaintext TCP connection to the named IMAP server, perform an
/// IMAP LOGIN with the given credentials, then LOGOUT cleanly.  Returns
/// `Ok(())` on success.
///
/// Error mapping:
/// - Connection refused / unreachable host → [`EmailError::Imap`] with
///   "connect" in the message.
/// - LOGIN rejected by the server (NO / BAD response) →
///   [`EmailError::Imap`] with "LOGIN" in the message.
/// - Server-greeting parse failure → [`EmailError::Imap`].
///
/// The function is M2's only production IMAP surface.  The polling
/// methods below still short-circuit to `Invalid` until M3 lands.
pub async fn validate_imap_credentials(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
) -> ValidateImapResult {
    let connect_addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, TcpStream::connect(&connect_addr))
        .await
        .map_err(|_| EmailError::Imap(format!("connect to {connect_addr}: timeout")))?
        .map_err(|e| EmailError::Imap(format!("connect to {connect_addr}: {e}")))?;

    // async-imap requires a `futures::AsyncRead + futures::AsyncWrite`
    // stream — `tokio-util::compat` bridges tokio's traits to the
    // futures crate.
    let stream = tcp.compat();
    let client = Client::new(stream);

    // Reading the server greeting + executing LOGIN both block on the
    // server; cap the entire handshake at IMAP_VALIDATE_TIMEOUT.
    let session_result = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, async move {
        let session = client.login(username, password).await;
        match session {
            Ok(mut sess) => {
                let _ = sess.logout().await;
                Ok(())
            }
            Err((err, _client)) => Err(EmailError::Imap(format!("LOGIN failed: {err}"))),
        }
    })
    .await;

    match session_result {
        Ok(inner) => inner,
        Err(_) => Err(EmailError::Imap(format!(
            "LOGIN handshake to {connect_addr}: timeout"
        ))),
    }
}

/// M3 will implement this against real IMAP.  M1+M2 returns
/// `EmailError::Invalid` so the trait surface compiles without
/// pulling the full async-imap + IDLE-loop stack into the build.
pub async fn fetch_unseen_uids(
    _host: &str,
    _port: u16,
    _username: &str,
    _password: &str,
) -> Result<Vec<InboundMessageUid>, EmailError> {
    Err(EmailError::Invalid(
        "RealEmailApiClient::poll_inbox via IMAP is M3 scope; M1 \
         integration tests use MailpitHttpEmailApiClient (Mailpit's \
         HTTP API) instead"
            .into(),
    ))
}

/// M3 will implement this against real IMAP.
pub async fn fetch_uid(
    _host: &str,
    _port: u16,
    _username: &str,
    _password: &str,
    _uid: u32,
) -> Result<RawEmail, EmailError> {
    Err(EmailError::Invalid(
        "RealEmailApiClient::fetch_message_by_uid via IMAP is M3 \
         scope; M1 integration tests use MailpitHttpEmailApiClient"
            .into(),
    ))
}

/// M3 will implement this against real IMAP.
pub async fn mark_uid_seen(
    _host: &str,
    _port: u16,
    _username: &str,
    _password: &str,
    _uid: u32,
) -> Result<(), EmailError> {
    Err(EmailError::Invalid(
        "RealEmailApiClient::mark_as_seen via IMAP is M3 scope".into(),
    ))
}

/// M3 will implement this against real IMAP.
pub async fn move_uid_to_folder(
    _host: &str,
    _port: u16,
    _username: &str,
    _password: &str,
    _uid: u32,
    _folder: &str,
) -> Result<(), EmailError> {
    Err(EmailError::Invalid(
        "RealEmailApiClient::move_to_folder via IMAP is M3 scope".into(),
    ))
}
