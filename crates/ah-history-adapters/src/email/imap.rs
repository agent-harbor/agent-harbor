// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Any IMAP mailbox (RFC 9051, and the IMAP4rev1 servers of RFC 3501), into
//! the `email` source.
//!
//! The adapter logs in (`LOGIN`, over TLS from the first byte, RFC 8314; a
//! plaintext connection only to a loopback server, which the configuration
//! enforces), opens each configured mailbox read-only (`EXAMINE`, so no
//! message gains `\Seen`), lists the messages after the last one it read
//! (`UID SEARCH UID <n>:*`) and fetches them without marking them
//! (`BODY.PEEK[]`). Messages are threaded by their headers
//! ([`super::parse_mail`]).
//!
//! **Bound.** Nothing else bounds what an IMAP server sends (the HTTP
//! adapters bound each response as it is read), so the adapter asks for the
//! page's sizes before any message's bytes, in one command (`UID FETCH
//! <uids> (UID RFC822.SIZE)`, RFC 9051 § 7.5.2: a size carries no literal),
//! then fetches each message in a command of its own: `BODY.PEEK[]` within
//! [`MAX_MESSAGE_BYTES`], and the partial fetch `BODY.PEEK[]<0.N>`
//! (RFC 9051 § 6.4.5) of its first [`MAX_MESSAGE_BYTES`] above it, so its
//! headers still thread it. Each message is parsed before the next is
//! fetched, so neither a message nor a page holds more than the bound in
//! raw bytes. A message read in part says so at the start of its body
//! ([`partial_note`]): the stored message has no field for it.
//!
//! **Position.** Per mailbox, its `UIDVALIDITY` and the highest UID read; a
//! page is up to [`MESSAGES_PER_PAGE`] messages of the current mailbox. A
//! changed `UIDVALIDITY` (RFC 9051 § 2.3.1.1) means the UIDs were reassigned,
//! so that mailbox is read again from the start (the store merges by
//! `Message-ID`, so nothing is duplicated). The final position keeps every
//! mailbox's highest UID, so the next pass reads only new mail.
//!
//! **Account.** The partition is `imap:<login>` when the login is an
//! address, else `imap:<login>@<host>`.

use std::collections::BTreeMap;
use std::sync::Arc;

use ah_config_types::data_sources::history_accounts::{ImapAccount, ImapSecurity};
use ah_domain_types::conversation::EMAIL_SOURCE;
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio_util::compat::TokioAsyncReadCompatExt as _;

use super::{MAX_MESSAGE_BYTES, ParsedMail, parse_mail, readable, threads_of};
use crate::error::{AdapterError, scrub};
use crate::http::Secret;
use crate::model::{decode_position, encode_position};

/// The platform name.
pub const PLATFORM: &str = "imap";
/// Messages per page.
pub const MESSAGES_PER_PAGE: usize = 50;
/// How long one IMAP step may take.
pub const STEP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// A mailbox as `EXAMINE` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailboxState {
    /// Its `UIDVALIDITY`.
    pub uid_validity: u32,
    /// How many messages it holds.
    pub exists: u32,
}

/// The IMAP commands the adapter issues.
#[async_trait::async_trait]
pub trait ImapApi: Send + Sync {
    /// `EXAMINE mailbox`.
    async fn examine(&self, mailbox: &str) -> Result<MailboxState, AdapterError>;
    /// `UID SEARCH UID <after+1>:*` in the examined mailbox, ascending.
    async fn uids_after(&self, after: u32) -> Result<Vec<u32>, AdapterError>;
    /// `UID FETCH <uids> (UID RFC822.SIZE)` in the examined mailbox: each
    /// message's size in octets, by UID. A message the server no longer
    /// holds is left out.
    async fn sizes(&self, uids: &[u32]) -> Result<BTreeMap<u32, u32>, AdapterError>;
    /// Message `uid` of the examined mailbox, of `size` octets (from
    /// [`ImapApi::sizes`]), in a command of its own: `UID FETCH <uid> (UID
    /// BODY.PEEK[])` within [`MAX_MESSAGE_BYTES`], else `UID FETCH <uid>
    /// (UID BODY.PEEK[]<0.N>)`, its first [`MAX_MESSAGE_BYTES`] octets.
    /// `None` when the server returned no body for it.
    async fn fetch(&self, uid: u32, size: u32) -> Result<Option<Vec<u8>>, AdapterError>;
}

/// The byte stream under a session.
trait Transport: futures::AsyncRead + futures::AsyncWrite + Unpin + Send + std::fmt::Debug {}
impl<T> Transport for T where
    T: futures::AsyncRead + futures::AsyncWrite + Unpin + Send + std::fmt::Debug
{
}

type Session = async_imap::Session<Box<dyn Transport>>;

/// IMAP over the network.
pub struct RealImapApi {
    server: ImapAccount,
    password: Secret,
    session: tokio::sync::Mutex<Option<Session>>,
}

impl std::fmt::Debug for RealImapApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealImapApi")
            .field("host", &self.server.host)
            .field("port", &self.server.port)
            .finish_non_exhaustive()
    }
}

fn imap_error(step: &str, error: impl std::fmt::Display) -> AdapterError {
    AdapterError::Status {
        platform: PLATFORM,
        status: step.to_string(),
        detail: scrub(&error.to_string()),
    }
}

async fn timed<T>(
    step: &str,
    future: impl std::future::Future<Output = T>,
) -> Result<T, AdapterError> {
    tokio::time::timeout(STEP_TIMEOUT, future)
        .await
        .map_err(|_| AdapterError::Transport {
            platform: PLATFORM,
            detail: format!("{step} timed out"),
        })
}

/// A TLS client configuration that trusts the platform's roots.
fn tls_connector() -> Result<tokio_rustls::TlsConnector, AdapterError> {
    let mut roots = rustls::RootCertStore::empty();
    let loaded = rustls_native_certs::load_native_certs();
    for cert in loaded.certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        return Err(AdapterError::Config(
            "imap: the platform's certificate store holds no root".to_string(),
        ));
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| AdapterError::Config(format!("imap TLS: {error}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

impl RealImapApi {
    /// A client of `server`, signing in with `password`.
    pub fn new(server: ImapAccount, password: Secret) -> Self {
        Self {
            server,
            password,
            session: tokio::sync::Mutex::new(None),
        }
    }

    async fn connect(&self) -> Result<Session, AdapterError> {
        let address = format!("{}:{}", self.server.host, self.server.port);
        let tcp = timed("connect", TcpStream::connect(&address)).await?.map_err(|error| {
            AdapterError::Transport {
                platform: PLATFORM,
                detail: scrub(&format!("connect to {address}: {error}")),
            }
        })?;
        let stream: Box<dyn Transport> = match self.server.security {
            ImapSecurity::Tls => {
                let name = rustls::pki_types::ServerName::try_from(self.server.host.clone())
                    .map_err(|error| AdapterError::Config(format!("imap host: {error}")))?;
                let tls = timed("TLS handshake", tls_connector()?.connect(name, tcp))
                    .await?
                    .map_err(|error| AdapterError::Transport {
                        platform: PLATFORM,
                        detail: scrub(&format!("TLS handshake with {address}: {error}")),
                    })?;
                Box::new(tls.compat())
            }
            ImapSecurity::None => Box::new(tcp.compat()),
        };
        let client = async_imap::Client::new(stream);
        match timed(
            "LOGIN",
            client.login(&self.server.username, self.password.expose()),
        )
        .await?
        {
            Ok(session) => Ok(session),
            Err((error, _)) => Err(AdapterError::Auth {
                platform: PLATFORM,
                detail: scrub(&format!("LOGIN was refused: {error}")),
            }),
        }
    }

    async fn with_session<T>(
        &self,
        run: impl for<'s> FnOnce(
            &'s mut Session,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<T, AdapterError>> + Send + 's>,
        >,
    ) -> Result<T, AdapterError> {
        let mut guard = self.session.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        let session = guard
            .as_mut()
            .ok_or_else(|| AdapterError::Config("the IMAP session is not open".to_string()))?;
        let result = run(session).await;
        if result.is_err() {
            // A failed command may leave the stream mid-response; the next
            // call starts a fresh session.
            *guard = None;
        }
        result
    }
}

#[async_trait::async_trait]
impl ImapApi for RealImapApi {
    async fn examine(&self, mailbox: &str) -> Result<MailboxState, AdapterError> {
        let mailbox = mailbox.to_string();
        self.with_session(move |session| {
            Box::pin(async move {
                let opened = timed("EXAMINE", session.examine(&mailbox))
                    .await?
                    .map_err(|error| imap_error("EXAMINE", error))?;
                Ok(MailboxState {
                    uid_validity: opened.uid_validity.unwrap_or(0),
                    exists: opened.exists,
                })
            })
        })
        .await
    }

    async fn uids_after(&self, after: u32) -> Result<Vec<u32>, AdapterError> {
        self.with_session(move |session| {
            Box::pin(async move {
                let found = timed(
                    "UID SEARCH",
                    session.uid_search(format!("UID {}:*", after.saturating_add(1))),
                )
                .await?
                .map_err(|error| imap_error("UID SEARCH", error))?;
                // `n:*` always includes the highest UID, even below `n`.
                let mut uids: Vec<u32> = found.into_iter().filter(|uid| *uid > after).collect();
                uids.sort_unstable();
                Ok(uids)
            })
        })
        .await
    }

    async fn sizes(&self, uids: &[u32]) -> Result<BTreeMap<u32, u32>, AdapterError> {
        if uids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let set = uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let wanted = uids.to_vec();
        self.with_session(move |session| {
            Box::pin(async move {
                let sizes = fetch_each(session, &set, "(UID RFC822.SIZE)", |fetch| {
                    let uid = fetch.uid?;
                    // Only the UIDs asked for: a server may add unsolicited
                    // FETCH responses (RFC 9051 § 7.5.2).
                    wanted.contains(&uid).then_some((uid, fetch.size?))
                })
                .await?;
                Ok(sizes.into_iter().collect())
            })
        })
        .await
    }

    async fn fetch(&self, uid: u32, size: u32) -> Result<Option<Vec<u8>>, AdapterError> {
        self.with_session(move |session| {
            Box::pin(async move {
                let bodies = fetch_each(session, &uid.to_string(), &body_query(size), |fetch| {
                    // Only this message's response (see `sizes`).
                    if fetch.uid? != uid {
                        return None;
                    }
                    fetch.body().map(<[u8]>::to_vec)
                })
                .await?;
                Ok(bodies.into_iter().next())
            })
        })
        .await
    }
}

/// Whether a message of `size` octets is above [`MAX_MESSAGE_BYTES`], so
/// only its first [`MAX_MESSAGE_BYTES`] are read.
fn read_in_part(size: u32) -> bool {
    !usize::try_from(size).is_ok_and(|size| size <= MAX_MESSAGE_BYTES)
}

/// The note that opens the body of a message read in part, so it does not
/// pass for the whole message.
pub fn partial_note(size: u32) -> String {
    format!("[Only the first {MAX_MESSAGE_BYTES} of this message's {size} bytes were read.]")
}

/// The fetch items of one message's body: whole within
/// [`MAX_MESSAGE_BYTES`], else its first [`MAX_MESSAGE_BYTES`] octets
/// (RFC 9051 § 6.4.5, `BODY[]<origin.octets>`).
fn body_query(size: u32) -> String {
    if read_in_part(size) {
        format!("(UID BODY.PEEK[]<0.{MAX_MESSAGE_BYTES}>)")
    } else {
        "(UID BODY.PEEK[])".to_string()
    }
}

/// `UID FETCH <set> <query>`, keeping what `keep` takes from each response.
async fn fetch_each<T>(
    session: &mut Session,
    set: &str,
    query: &str,
    keep: impl Fn(&async_imap::types::Fetch) -> Option<T>,
) -> Result<Vec<T>, AdapterError> {
    let mut out = Vec::new();
    let mut stream = timed("UID FETCH", session.uid_fetch(set, query))
        .await?
        .map_err(|error| imap_error("UID FETCH", error))?;
    while let Some(item) = timed("UID FETCH", stream.next()).await? {
        let fetch = item.map_err(|error| imap_error("UID FETCH", error))?;
        out.extend(keep(&fetch));
    }
    Ok(out)
}

/// One mailbox's progress.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxProgress {
    /// Its `UIDVALIDITY` when it was read.
    pub uid_validity: u32,
    /// The highest UID read.
    pub last_uid: u32,
}

/// Where an IMAP sync stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImapPosition {
    /// The mailbox being read (an index into the configured list).
    #[serde(default)]
    pub mailbox: usize,
    /// Each mailbox's progress, by name.
    #[serde(default)]
    pub mailboxes: BTreeMap<String, MailboxProgress>,
}

/// The IMAP history adapter.
pub struct ImapAdapter<A: ImapApi> {
    api: A,
    mailboxes: Vec<String>,
    address: Option<String>,
    account: SyncAccount,
    partition: String,
    per_page: usize,
}

impl<A: ImapApi> std::fmt::Debug for ImapAdapter<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapAdapter")
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

/// The account id of a login on `host`.
pub fn imap_account_id(username: &str, host: &str) -> String {
    let login = username.trim().to_ascii_lowercase();
    if login.contains('@') {
        login
    } else {
        format!("{login}@{}", host.trim().to_ascii_lowercase())
    }
}

impl<A: ImapApi> ImapAdapter<A> {
    /// An adapter of `server`'s mailboxes; `expected` pins the account id.
    ///
    /// # Errors
    ///
    /// [`AdapterError::AccountMismatch`] when the login is not the pinned
    /// account.
    pub fn new(api: A, server: &ImapAccount, expected: Option<&str>) -> Result<Self, AdapterError> {
        let account_id = imap_account_id(&server.username, &server.host);
        if let Some(expected) = expected {
            if !expected.eq_ignore_ascii_case(&account_id) {
                return Err(AdapterError::AccountMismatch {
                    platform: PLATFORM,
                    expected: expected.to_string(),
                    actual: account_id,
                });
            }
        }
        let account = SyncAccount {
            platform: PLATFORM.to_string(),
            account_id: account_id.clone(),
            label: Some(account_id.clone()),
        };
        Ok(Self {
            partition: account.partition(),
            address: account_id.contains('@').then_some(account_id),
            api,
            mailboxes: server.mailboxes.clone(),
            account,
            per_page: MESSAGES_PER_PAGE,
        })
    }

    /// The same adapter with another page size (tests).
    pub fn with_per_page(mut self, per_page: usize) -> Self {
        self.per_page = per_page.max(1);
        self
    }

    /// The API the adapter calls (a test reads a double's recorded calls).
    pub fn api(&self) -> &A {
        &self.api
    }

    /// One page (see the module documentation).
    ///
    /// # Errors
    ///
    /// The server's, a malformed message, or a foreign position.
    pub async fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        let mut position: ImapPosition = decode_position(PLATFORM, position)?;
        let mut mails: Vec<(String, ParsedMail)> = Vec::new();
        while position.mailbox < self.mailboxes.len() {
            let mailbox = self.mailboxes[position.mailbox].clone();
            let state = self.api.examine(&mailbox).await?;
            let progress = position.mailboxes.entry(mailbox.clone()).or_default();
            if progress.uid_validity != state.uid_validity {
                *progress = MailboxProgress {
                    uid_validity: state.uid_validity,
                    last_uid: 0,
                };
            }
            let pending = self.api.uids_after(progress.last_uid).await?;
            let batch: Vec<u32> = pending.iter().copied().take(self.per_page).collect();
            if batch.is_empty() {
                position.mailbox += 1;
                continue;
            }
            // The page's sizes in one command, then one message at a time,
            // parsed before the next is fetched, so the page holds at most
            // one raw message.
            let sizes = self.api.sizes(&batch).await?;
            for uid in &batch {
                // A message expunged since the search has no size.
                let Some(&size) = sizes.get(uid) else {
                    continue;
                };
                let Some(raw) = self.api.fetch(*uid, size).await? else {
                    continue;
                };
                let fallback = format!("{mailbox}/{}/{uid}", state.uid_validity);
                let Some(mut mail) = readable(
                    PLATFORM,
                    &fallback,
                    parse_mail(PLATFORM, &raw, &fallback, None),
                )?
                else {
                    continue;
                };
                if read_in_part(size) {
                    // First, where bounding the body cannot cut it off.
                    mail.body = if mail.body.is_empty() {
                        partial_note(size)
                    } else {
                        format!("{}\n\n{}", partial_note(size), mail.body)
                    };
                }
                mails.push((mail.thread.clone(), mail));
            }
            if let Some(last) = batch.last() {
                progress.last_uid = progress.last_uid.max(*last);
            }
            if pending.len() <= batch.len() {
                position.mailbox += 1;
            }
            break;
        }
        let complete = position.mailbox >= self.mailboxes.len();
        if complete {
            // The next pass starts again at the first mailbox, after each
            // mailbox's highest UID.
            position.mailbox = 0;
        }
        Ok(AdapterPage {
            conversations: threads_of(&self.account, self.address.as_deref(), mails, &|_| None),
            next_position: Some(encode_position(PLATFORM, &position)?),
            complete,
        })
    }
}

#[async_trait::async_trait]
impl<A: ImapApi> HistoryAdapter for ImapAdapter<A> {
    fn source(&self) -> &str {
        EMAIL_SOURCE
    }

    fn partition(&self) -> Option<&str> {
        Some(&self.partition)
    }

    fn account(&self) -> Option<SyncAccount> {
        Some(self.account.clone())
    }

    async fn fetch_page(&self, position: Option<&str>) -> Result<AdapterPage, String> {
        self.page(position).await.map_err(AdapterError::into_seam)
    }
}
