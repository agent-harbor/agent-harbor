// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IMAP IDLE inbound transport seam for M3's production deployment.
//!
//! **M1 STATUS**: Mailpit 1.29.6 (the ah devshell version) has no IMAP
//! listener, so the M1 integration tests exercise the
//! [`super::client::MailpitHttpEmailApiClient`] (Mailpit's HTTP API)
//! instead of opening a real IMAP connection.  This module ships
//! against the `async-imap` 0.11 crate so M3's production wiring can
//! land without API churn — but the M1 implementations short-circuit
//! to a `NotImplemented`-style error.
//!
//! The reason for the M1 short-circuit (rather than a full async-imap
//! integration today) is that async-imap's `Client<T>` requires
//! `T: futures::AsyncRead + futures::AsyncWrite + Unpin`, which
//! `tokio::net::TcpStream` does NOT implement.  Bridging those
//! requires `tokio-util::compat::TokioAsyncReadCompatExt`, a TLS
//! wrapper (`async-native-tls` or `tokio-rustls` with a compat seam),
//! and the IDLE wait-loop scaffolding — all of which is M3's
//! `MailboxPollWorker` supervisor work.

use super::client::{EmailError, InboundMessageUid, RawEmail};

/// M3 will implement this against real IMAP.  M1 returns
/// `EmailError::Invalid` so the trait surface compiles without
/// pulling the full async-imap + tokio-util compat stack into the
/// M1 build.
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
