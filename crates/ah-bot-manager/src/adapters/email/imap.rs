// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IMAP inbound transport seam.
//!
//! ## M1 / M2 / M3 status
//!
//! - **M1**: shipped against the `async-imap` 0.11 crate so M3's
//!   production wiring can land without API churn — the implementations
//!   short-circuited to a `NotImplemented`-style error.
//!
//! - **M2**: implements [`validate_imap_credentials`] — opens an
//!   IMAP connection, runs LOGIN, runs LOGOUT.
//!
//! - **M3**: implements the full poll surface against the M2 LOGIN
//!   path:
//!   - [`fetch_unseen_uids`] opens an IMAP connection, SELECTs INBOX,
//!     runs `UID SEARCH UNSEEN` and returns the UID list.
//!   - [`fetch_uid`] runs `UID FETCH <uid> BODY[]` and returns the raw
//!     RFC 5322 bytes.
//!   - [`mark_uid_seen`] runs `UID STORE <uid> +FLAGS (\Seen)`.
//!   - [`move_uid_to_folder`] runs `UID COPY <uid> <folder>` + STORE
//!     +FLAGS Deleted (the move idiom for IMAP4rev1; IMAP4rev2 added a
//!     dedicated MOVE command which we may adopt in a follow-up).
//!   - [`imap_idle_wait`] opens an IMAP IDLE and returns when the server
//!     reports new messages or the cancellation token fires.
//!
//!   All five functions use a plaintext TCP connection — production
//!   deployments wrap with TLS when the operator points at a TLS port
//!   (the M3 MailboxPollWorker selects the wrapper based on the
//!   `imap_tls` install metadata flag — defaulting to false for the
//!   tests against the embedded fake-IMAP listener).

use std::time::Duration;

use async_imap::Client;
use async_imap::extensions::idle::IdleResponse;
use futures::StreamExt;
use tokio::net::TcpStream;
use tokio_util::compat::TokioAsyncReadCompatExt;

use super::client::{EmailError, InboundMessageUid, RawEmail};

/// Outcome of an IMAP credentials validation attempt.
pub type ValidateImapResult = Result<(), EmailError>;

/// Connection timeout for the IMAP validation handshake.
const IMAP_VALIDATE_TIMEOUT: Duration = Duration::from_secs(10);

/// Overall poll/fetch timeout for the M3 surfaces.  Smaller-than-IDLE
/// because a poll cycle that takes longer than 20 s is a sign the
/// connection is wedged.
const IMAP_FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// Open a plaintext TCP connection to the named IMAP server, perform an
/// IMAP LOGIN with the given credentials, then LOGOUT cleanly.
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

    let stream = tcp.compat();
    let client = Client::new(stream);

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

/// Connect + LOGIN + SELECT INBOX + UID SEARCH UNSEEN.  Returns the
/// list of unseen UIDs.  M3's MailboxPollWorker calls this on the
/// post-IDLE wake-up path.
pub async fn fetch_unseen_uids(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
) -> Result<Vec<InboundMessageUid>, EmailError> {
    let connect_addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, TcpStream::connect(&connect_addr))
        .await
        .map_err(|_| EmailError::Imap(format!("connect to {connect_addr}: timeout")))?
        .map_err(|e| EmailError::Imap(format!("connect to {connect_addr}: {e}")))?;
    let stream = tcp.compat();
    let client = Client::new(stream);
    let result = tokio::time::timeout(IMAP_FETCH_TIMEOUT, async move {
        let mut session = match client.login(username, password).await {
            Ok(s) => s,
            Err((err, _)) => return Err(EmailError::Imap(format!("LOGIN failed: {err}"))),
        };
        session
            .select("INBOX")
            .await
            .map_err(|e| EmailError::Imap(format!("SELECT INBOX: {e}")))?;
        let uids = session
            .uid_search("UNSEEN")
            .await
            .map_err(|e| EmailError::Imap(format!("UID SEARCH UNSEEN: {e}")))?;
        let _ = session.logout().await;
        Ok::<Vec<u32>, EmailError>(uids.into_iter().collect())
    })
    .await
    .map_err(|_| EmailError::Imap(format!("UID SEARCH to {connect_addr}: timeout")))??;

    Ok(result.into_iter().map(|uid| InboundMessageUid { uid }).collect())
}

/// Fetch one UID's raw RFC 5322 body.
pub async fn fetch_uid(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    uid: u32,
) -> Result<RawEmail, EmailError> {
    let connect_addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, TcpStream::connect(&connect_addr))
        .await
        .map_err(|_| EmailError::Imap(format!("connect to {connect_addr}: timeout")))?
        .map_err(|e| EmailError::Imap(format!("connect to {connect_addr}: {e}")))?;
    let stream = tcp.compat();
    let client = Client::new(stream);
    let raw = tokio::time::timeout(IMAP_FETCH_TIMEOUT, async move {
        let mut session = match client.login(username, password).await {
            Ok(s) => s,
            Err((err, _)) => return Err(EmailError::Imap(format!("LOGIN failed: {err}"))),
        };
        session
            .select("INBOX")
            .await
            .map_err(|e| EmailError::Imap(format!("SELECT INBOX: {e}")))?;
        let mut stream = session
            .uid_fetch(uid.to_string(), "BODY[]")
            .await
            .map_err(|e| EmailError::Imap(format!("UID FETCH: {e}")))?;
        let mut raw = Vec::new();
        while let Some(msg) = stream.next().await {
            let msg = msg.map_err(|e| EmailError::Imap(format!("UID FETCH item: {e}")))?;
            if let Some(body) = msg.body() {
                raw = body.to_vec();
                break;
            }
        }
        drop(stream);
        let _ = session.logout().await;
        if raw.is_empty() {
            return Err(EmailError::Imap(format!("UID {uid} body empty / missing")));
        }
        Ok::<Vec<u8>, EmailError>(raw)
    })
    .await
    .map_err(|_| EmailError::Imap(format!("UID FETCH to {connect_addr}: timeout")))??;

    Ok(RawEmail { uid, raw })
}

/// Mark a UID as \Seen.
pub async fn mark_uid_seen(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    uid: u32,
) -> Result<(), EmailError> {
    let connect_addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, TcpStream::connect(&connect_addr))
        .await
        .map_err(|_| EmailError::Imap(format!("connect to {connect_addr}: timeout")))?
        .map_err(|e| EmailError::Imap(format!("connect to {connect_addr}: {e}")))?;
    let stream = tcp.compat();
    let client = Client::new(stream);
    tokio::time::timeout(IMAP_FETCH_TIMEOUT, async move {
        let mut session = match client.login(username, password).await {
            Ok(s) => s,
            Err((err, _)) => return Err(EmailError::Imap(format!("LOGIN failed: {err}"))),
        };
        session
            .select("INBOX")
            .await
            .map_err(|e| EmailError::Imap(format!("SELECT INBOX: {e}")))?;
        {
            let stream = session
                .uid_store(uid.to_string(), "+FLAGS (\\Seen)")
                .await
                .map_err(|e| EmailError::Imap(format!("UID STORE: {e}")))?;
            // Drain the response stream.  uid_store's stream is not
            // Unpin so we box-pin it.
            let mut pinned = Box::pin(stream);
            while pinned.next().await.is_some() {}
        }
        let _ = session.logout().await;
        Ok::<(), EmailError>(())
    })
    .await
    .map_err(|_| EmailError::Imap(format!("UID STORE to {connect_addr}: timeout")))??;
    Ok(())
}

/// Move a UID to `folder` via UID COPY + UID STORE +FLAGS \Deleted +
/// EXPUNGE.
pub async fn move_uid_to_folder(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    uid: u32,
    folder: &str,
) -> Result<(), EmailError> {
    let connect_addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, TcpStream::connect(&connect_addr))
        .await
        .map_err(|_| EmailError::Imap(format!("connect to {connect_addr}: timeout")))?
        .map_err(|e| EmailError::Imap(format!("connect to {connect_addr}: {e}")))?;
    let stream = tcp.compat();
    let client = Client::new(stream);
    let folder_owned = folder.to_string();
    tokio::time::timeout(IMAP_FETCH_TIMEOUT, async move {
        let mut session = match client.login(username, password).await {
            Ok(s) => s,
            Err((err, _)) => return Err(EmailError::Imap(format!("LOGIN failed: {err}"))),
        };
        session
            .select("INBOX")
            .await
            .map_err(|e| EmailError::Imap(format!("SELECT INBOX: {e}")))?;
        session
            .uid_copy(uid.to_string(), &folder_owned)
            .await
            .map_err(|e| EmailError::Imap(format!("UID COPY: {e}")))?;
        {
            let stream = session
                .uid_store(uid.to_string(), "+FLAGS (\\Deleted)")
                .await
                .map_err(|e| EmailError::Imap(format!("UID STORE +Deleted: {e}")))?;
            let mut pinned = Box::pin(stream);
            while pinned.next().await.is_some() {}
        }
        if let Ok(s) = session.expunge().await {
            let mut pinned = Box::pin(s);
            while pinned.next().await.is_some() {}
        }
        let _ = session.logout().await;
        Ok::<(), EmailError>(())
    })
    .await
    .map_err(|_| EmailError::Imap(format!("UID move to {connect_addr}: timeout")))??;
    Ok(())
}

/// Outcome of one [`imap_idle_wait`] cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleWakeup {
    /// IDLE was cancelled by the supplied cancellation token.
    Cancelled,
    /// The server reported new activity (NewMessage or NewExpunge) or
    /// the IDLE timeout elapsed.  Caller should re-poll UID SEARCH
    /// UNSEEN.
    NewActivity,
}

/// Open an IMAP IDLE session and wait until either the server reports
/// new activity OR `cancel.cancelled()` fires.  IMAP IDLE must be
/// re-established every ~29 minutes (servers commonly disconnect after
/// 30) — pass an `idle_timeout` of ~25 minutes to be safe.
///
/// The connection is opened fresh on each call.  Production keeps the
/// session reused across cycles for efficiency, but a fresh connection
/// per cycle is simpler, more robust against IMAP servers that quietly
/// close after IDLE timeout, and adequate for the multi-tenant test
/// workload.
pub async fn imap_idle_wait(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    idle_timeout: Duration,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<IdleWakeup, EmailError> {
    let connect_addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, TcpStream::connect(&connect_addr))
        .await
        .map_err(|_| EmailError::Imap(format!("connect to {connect_addr}: timeout")))?
        .map_err(|e| EmailError::Imap(format!("connect to {connect_addr}: {e}")))?;
    let stream = tcp.compat();
    let client = Client::new(stream);

    let mut session = match client.login(username, password).await {
        Ok(s) => s,
        Err((err, _)) => return Err(EmailError::Imap(format!("LOGIN failed: {err}"))),
    };
    session
        .select("INBOX")
        .await
        .map_err(|e| EmailError::Imap(format!("SELECT INBOX: {e}")))?;

    // Start IDLE.
    let mut idle = session.idle();
    idle.init().await.map_err(|e| EmailError::Imap(format!("IDLE init: {e}")))?;

    // Race the wait with the cancellation token.
    let (wait_future, interrupt) = idle.wait_with_timeout(idle_timeout);

    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            drop(interrupt);
            IdleWakeup::Cancelled
        }
        res = wait_future => {
            match res {
                Ok(IdleResponse::NewData(_)) => IdleWakeup::NewActivity,
                Ok(IdleResponse::Timeout) => IdleWakeup::NewActivity,
                Ok(IdleResponse::ManualInterrupt) => IdleWakeup::Cancelled,
                Err(e) => return Err(EmailError::Imap(format!("IDLE wait error: {e}"))),
            }
        }
    };

    // Always end IDLE cleanly.
    match idle.done().await {
        Ok(mut s) => {
            let _ = s.logout().await;
        }
        Err(e) => return Err(EmailError::Imap(format!("IDLE done: {e}"))),
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// A configured mailbox, over TLS or plaintext (Inbound Email M8)
// ---------------------------------------------------------------------------

/// A mailbox on an IMAP server, with the credentials to open it: the catch-all
/// mailbox of a self-hosted deployment's IMAP inbound source
/// (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes").
///
/// Unlike the per-install helpers above, which assume plaintext and `INBOX`,
/// an endpoint selects the configured folder and wraps its connection in
/// implicit TLS (IMAPS,
/// [RFC 8314 §3.2](https://www.rfc-editor.org/rfc/rfc8314#section-3.2)) through
/// an [`ImapTls`] the caller supplies — the server carries the TLS stack, so
/// this crate (shared with other workspaces) needs none. `Debug` omits the
/// password.
#[derive(Clone)]
pub struct ImapEndpoint {
    /// Server host name (also the TLS server name).
    pub host: String,
    /// Server port.
    pub port: u16,
    /// Implicit TLS, or `None` for plaintext — for a server on the same host
    /// or a TLS-terminating local proxy only.
    pub tls: Option<std::sync::Arc<dyn ImapTls>>,
    /// Login user name.
    pub username: String,
    /// Login password; wiped when the endpoint is dropped.
    pub password: zeroize::Zeroizing<String>,
    /// The folder to open.
    pub mailbox: String,
}

impl std::fmt::Debug for ImapEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapEndpoint")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls.is_some())
            .field("username", &self.username)
            .field("mailbox", &self.mailbox)
            .finish_non_exhaustive()
    }
}

/// Wraps a connected TCP stream in TLS for an [`ImapEndpoint`], verifying the
/// server as `host`.
#[async_trait::async_trait]
pub trait ImapTls: Send + Sync {
    /// The TLS stream over `tcp`, or an error naming why the handshake failed.
    async fn wrap(&self, host: &str, tcp: TcpStream) -> Result<Box<dyn ImapTransport>, EmailError>;
}

/// The byte stream under an IMAP session: plaintext TCP or TLS over TCP.
pub trait ImapTransport:
    futures::AsyncRead + futures::AsyncWrite + Unpin + Send + std::fmt::Debug
{
}

impl<T> ImapTransport for T where
    T: futures::AsyncRead + futures::AsyncWrite + Unpin + Send + std::fmt::Debug
{
}

type ImapSession = async_imap::Session<Box<dyn ImapTransport>>;

impl ImapEndpoint {
    /// Connect, log in and select the mailbox: one authenticated
    /// [`ImapMailboxSession`] for a whole poll cycle. Each step is bounded by
    /// the connect timeout.
    ///
    /// Callers fetch and mark messages through the one session rather than
    /// connecting per message: providers (Gmail / Google Workspace, Fastmail)
    /// throttle or temporarily lock out an account that logs in repeatedly.
    pub async fn connect(&self) -> Result<ImapMailboxSession, EmailError> {
        let connect_addr = format!("{}:{}", self.host, self.port);
        let tcp = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, TcpStream::connect(&connect_addr))
            .await
            .map_err(|_| EmailError::Imap(format!("connect to {connect_addr}: timeout")))?
            .map_err(|e| EmailError::Imap(format!("connect to {connect_addr}: {e}")))?;
        let stream: Box<dyn ImapTransport> = match &self.tls {
            Some(tls) => tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, tls.wrap(&self.host, tcp))
                .await
                .map_err(|_| {
                    EmailError::Imap(format!("TLS handshake with {connect_addr}: timeout"))
                })??,
            None => Box::new(tcp.compat()),
        };
        // The server greeting is consumed by LOGIN, as in the helpers above.
        let client = Client::new(stream);
        let mut session = tokio::time::timeout(
            IMAP_VALIDATE_TIMEOUT,
            client.login(&self.username, self.password.as_str()),
        )
        .await
        .map_err(|_| EmailError::Imap(format!("LOGIN to {connect_addr}: timeout")))?
        .map_err(|(err, _)| EmailError::Imap(format!("LOGIN failed: {err}")))?;
        tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, session.select(&self.mailbox))
            .await
            .map_err(|_| EmailError::Imap(format!("SELECT {}: timeout", self.mailbox)))?
            .map_err(|e| EmailError::Imap(format!("SELECT {}: {e}", self.mailbox)))?;
        Ok(ImapMailboxSession {
            session,
            server: connect_addr,
        })
    }
}

/// An authenticated IMAP session with the endpoint's mailbox selected, opened
/// by [`ImapEndpoint::connect`]. Every command addresses messages by UID
/// ([RFC 3501 §6.4.8](https://www.rfc-editor.org/rfc/rfc3501#section-6.4.8)),
/// which stays valid while other messages are flagged or expunged, unlike a
/// sequence number.
///
/// Each command is bounded by a timeout. After any error the session's
/// protocol state is unknown (a timed-out command may still be answered), so
/// the caller must stop using it and drop it; it is never reconnected
/// internally.
pub struct ImapMailboxSession {
    session: ImapSession,
    /// `host:port`, for error messages.
    server: String,
}

impl std::fmt::Debug for ImapMailboxSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapMailboxSession")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

impl ImapMailboxSession {
    /// Fetch up to `limit` unseen messages, oldest UID first, **without**
    /// marking them seen (`BODY.PEEK[]`): the caller marks each one with
    /// [`Self::mark_seen`] once it has been handed on, so a message whose
    /// processing fails transiently is fetched again by the next poll.
    pub async fn fetch_unseen(&mut self, limit: usize) -> Result<Vec<RawEmail>, EmailError> {
        let session = &mut self.session;
        tokio::time::timeout(IMAP_FETCH_TIMEOUT * 3, async {
            let mut uids: Vec<u32> = session
                .uid_search("UNSEEN")
                .await
                .map_err(|e| EmailError::Imap(format!("UID SEARCH UNSEEN: {e}")))?
                .into_iter()
                .collect();
            uids.sort_unstable();
            uids.truncate(limit);
            let mut messages = Vec::with_capacity(uids.len());
            for uid in uids {
                let mut stream = session
                    .uid_fetch(uid.to_string(), "BODY.PEEK[]")
                    .await
                    .map_err(|e| EmailError::Imap(format!("UID FETCH {uid}: {e}")))?;
                let mut raw = None;
                while let Some(item) = stream.next().await {
                    let item =
                        item.map_err(|e| EmailError::Imap(format!("UID FETCH {uid}: {e}")))?;
                    if raw.is_none() {
                        raw = item.body().map(<[u8]>::to_vec);
                    }
                }
                drop(stream);
                // A UID that vanished between SEARCH and FETCH (expunged by
                // another client) is simply skipped.
                if let Some(raw) = raw.filter(|raw| !raw.is_empty()) {
                    messages.push(RawEmail { uid, raw });
                }
            }
            Ok(messages)
        })
        .await
        .map_err(|_| EmailError::Imap(format!("polling {}: timeout", self.server)))?
    }

    /// Mark `uid` seen (`UID STORE <uid> +FLAGS (\Seen)`). Idempotent.
    pub async fn mark_seen(&mut self, uid: u32) -> Result<(), EmailError> {
        let session = &mut self.session;
        tokio::time::timeout(IMAP_FETCH_TIMEOUT, async {
            let stream = session
                .uid_store(uid.to_string(), "+FLAGS (\\Seen)")
                .await
                .map_err(|e| EmailError::Imap(format!("UID STORE {uid}: {e}")))?;
            let mut pinned = Box::pin(stream);
            while let Some(item) = pinned.next().await {
                item.map_err(|e| EmailError::Imap(format!("UID STORE {uid}: {e}")))?;
            }
            Ok(())
        })
        .await
        .map_err(|_| EmailError::Imap(format!("marking UID {uid} seen: timeout")))?
    }

    /// End the session with `LOGOUT`, best effort and bounded: a server that
    /// already dropped the connection, or does not answer, is not an error.
    pub async fn logout(mut self) {
        let _ = tokio::time::timeout(IMAP_VALIDATE_TIMEOUT, self.session.logout()).await;
    }
}
