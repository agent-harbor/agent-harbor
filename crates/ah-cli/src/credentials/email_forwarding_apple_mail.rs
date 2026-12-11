// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Apple Mail login-mail source (`specs/Email-Login-Link-Forwarding.md`
//! § "Apple Mail read (CLD-M8)"; Cloud Sessions CLD-M8,
//! `specs/3rd-Party-Agents/Claude-Code-Web.md` CLD-AREQ6).
//!
//! On the Macs whose Mail.app already syncs the mailboxes the accounts'
//! sign-in mail reaches, the email-login driver takes its sign-in mail from
//! Mail's own store: no forwarding rule, no IMAP password.
//!
//! **Mail hosts.** One login polls a list of [`MailHost`]s (`--mail-host`):
//! this host, read by this process ([`LocalMailHost`]; in the GUI session,
//! which has Full Disk Access where an ssh session does not), and other
//! fleet Macs read over ssh ([`RemoteMailHost`]: their Envelope Index
//! queried there with the system `sqlite3`, read-only and in place, then the
//! chosen `.emlx`). A host that cannot be read is reported by its named
//! failure and left out; the login fails only when no host can be read. Like the IMAP read
//! (§ 6), this reads a whole mailbox and is **not** least privilege. What
//! Agent Harbor's code does with it is narrow:
//!
//! * **Read only, in place.** The Envelope Index
//!   (`~/Library/Mail/V<n>/MailData/Envelope Index`, SQLite in WAL mode) is
//!   opened with `mode=ro` — **not** `immutable=1`, because the newest rows
//!   are still in the write-ahead log, which an immutable open ignores
//!   (<https://www.sqlite.org/uri.html#uriimmutable>). It is **never
//!   copied** (it is over a gigabyte, and leaked copies have filled disks).
//!   Message files (`.emlx`) are read with plain reads. Nothing is ever
//!   written to Mail's store.
//! * **Scoped reads.** The index is queried only while a pending login is
//!   open, for messages of the login's sender domains, received since the
//!   login opened (less the clock skew), whose `To:` recipient is the
//!   account's own address, newest first, at most [`MAX_CANDIDATES`]. The
//!   index is a pre-filter only: each message's bytes then pass whole-body
//!   DKIM and DMARC alignment (`ah-bot-manager`'s authenticator), a `To:`
//!   covered by that signature must name the account, and the login
//!   mailboxes' acceptance rules apply
//!   ([`ah_credentials::email_link::accept_for_request`]), with Claude's
//!   link shape ([`ah_credentials::login_sender_profiles::CLAUDE_MAGIC_LINK`]).
//!   The matches already indexed when the login opens are its **baseline**
//!   and are never its mail; a consumed message is never used again.
//! * **Mail delays.** Mail fetches on its own schedule. While a login waits,
//!   the inbox asks Mail to check for new mail at most every
//!   [`NUDGE_INTERVAL`] ([`MailApp::check_for_new_mail`], `osascript`). A
//!   message Mail has indexed but not downloaded (Mail does not download the
//!   bodies of Gmail's Spam folder) is asked for once by its source
//!   ([`MailApp::message_source`]); the source is used only in memory.
//! * **Full Disk Access.** macOS keeps `~/Library/Mail` from any process
//!   without Full Disk Access (TCC), a launchd agent included: every read
//!   fails with `EPERM`. That is reported as `full-disk-access-missing`
//!   ([`AppleMailError::NoFullDiskAccess`]), never as "no mail".
//!
//! Nothing here logs an address, a subject, a body, a link or a path inside
//! Mail's store beyond the store root.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_bot_manager::adapters::email::authentication::{InboundMailAuthenticator, MailAuthError};
use ah_credentials::email_imap_source::parse_inbound_email;
use ah_credentials::email_link::{
    ARRIVAL_CLOCK_SKEW_SECS, PendingLinkRequest, ResolvedLink, accept_for_request,
};
use ah_credentials::login_sender_profiles::{
    LoginSenderProfiles, is_forwarding_confirmation_profile,
};
use ah_credentials::{LoginMailChannel, LoginMailChannelError, PendingLogin};
use chrono::{DateTime, TimeZone as _, Utc};
use uuid::Uuid;
use zeroize::Zeroizing;

/// At most this many index matches are considered per read (newest first).
pub const MAX_CANDIDATES: usize = 10;

/// The longest a pending login of the inbox stays open.
pub const MAX_PENDING_TTL: Duration = Duration::from_secs(900);

/// How often a waiting login asks Mail to check for new mail.
pub const NUDGE_INTERVAL: Duration = Duration::from_secs(60);

/// The largest `.emlx` file read (a sign-in mail is ~40 KB).
pub const MAX_EMLX_BYTES: u64 = 16 * 1024 * 1024;

/// How long the index waits for Mail's write lock before a read fails.
const INDEX_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Why Mail's store could not be read. The text names the store root and
/// the remedy, never an address or a message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AppleMailError {
    /// The process may not read `~/Library/Mail`: macOS Full Disk Access
    /// is not granted to it (or to the terminal / launchd agent that starts
    /// it).
    #[error(
        "this process may not read Apple Mail's store {path} ({detail}): grant Full Disk Access \
         to the program that runs `ah` (System Settings > Privacy & Security > Full Disk Access: \
         the terminal app, or the launchd agent's executable), then start it again \
         (full-disk-access-missing)"
    )]
    NoFullDiskAccess {
        /// The store path that was refused.
        path: String,
        /// The OS error.
        detail: String,
    },
    /// No Apple Mail store (`~/Library/Mail/V<n>` with an Envelope Index).
    #[error("no Apple Mail store with an Envelope Index under {0} (no-apple-mail-store)")]
    NoStore(String),
    /// A remote mail host could not be reached (ssh failed or timed out).
    #[error("the mail host {host} cannot be reached: {detail} (mail-host-unreachable)")]
    Unreachable {
        /// The host.
        host: String,
        /// What failed.
        detail: String,
    },
    /// The Envelope Index could not be queried (busy, or an unexpected
    /// schema).
    #[error("Apple Mail's Envelope Index could not be read: {0} (envelope-index-unreadable)")]
    Index(String),
}

impl AppleMailError {
    /// The stable failure code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoFullDiskAccess { .. } => "full-disk-access-missing",
            Self::NoStore(_) => "no-apple-mail-store",
            Self::Unreachable { .. } => "mail-host-unreachable",
            Self::Index(_) => "envelope-index-unreadable",
        }
    }

    /// Classify an I/O failure on `path` inside Mail's store. The store is
    /// the user's own, so a permission refusal there is macOS's privacy
    /// protection (TCC answers `EPERM`), i.e. missing Full Disk Access.
    fn from_io(path: &Path, error: &std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::PermissionDenied => Self::NoFullDiskAccess {
                path: path.display().to_string(),
                detail: error.to_string(),
            },
            ErrorKind::NotFound => Self::NoStore(path.display().to_string()),
            _ => Self::Index(format!("{}: {error}", path.display())),
        }
    }
}

/// A message the Envelope Index lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedMessage {
    /// The index's row id (also the `.emlx` file name).
    pub rowid: i64,
    /// Mail's received time (the server's arrival time).
    pub received_at: DateTime<Utc>,
    /// The mailbox URL (`imap://<account uuid>/<percent-encoded path>`).
    pub mailbox_url: String,
}

/// What the index is asked for.
#[derive(Debug, Clone)]
pub struct CandidateQuery<'a> {
    /// Authenticated sender domains (the `From:` domain must be one).
    pub sender_domains: &'a [String],
    /// The `To:` recipient (the account's own address).
    pub recipient: &'a str,
    /// Only messages received at or after this time.
    pub since: DateTime<Utc>,
}

/// Apple Mail's store on this host: `~/Library/Mail/V<n>`.
#[derive(Debug, Clone)]
pub struct AppleMailStore {
    root: PathBuf,
}

/// The Envelope Index's path below a store root.
const INDEX_RELATIVE: &str = "MailData/Envelope Index";

impl AppleMailStore {
    /// The store at `root` (`…/Library/Mail/V10`), as found.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The store of this user: the highest `V<n>` under `mail_dir`
    /// (`~/Library/Mail`) that holds an Envelope Index.
    pub fn discover(mail_dir: &Path) -> Result<Self, AppleMailError> {
        let entries =
            std::fs::read_dir(mail_dir).map_err(|e| AppleMailError::from_io(mail_dir, &e))?;
        let mut best: Option<(u32, PathBuf)> = None;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(version) = name
                .to_str()
                .and_then(|n| n.strip_prefix('V'))
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let root = entry.path();
            if root.join(INDEX_RELATIVE).is_file()
                && best.as_ref().is_none_or(|(v, _)| version > *v)
            {
                best = Some((version, root));
            }
        }
        best.map(|(_, root)| Self { root })
            .ok_or_else(|| AppleMailError::NoStore(mail_dir.display().to_string()))
    }

    /// `~/Library/Mail` of the current user.
    pub fn user_mail_dir() -> Option<PathBuf> {
        dirs::home_dir().map(|home| home.join("Library").join("Mail"))
    }

    /// The store root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The Envelope Index.
    pub fn index_path(&self) -> PathBuf {
        self.root.join(INDEX_RELATIVE)
    }

    /// Prove the store readable: list its root and open the index file for
    /// reading (the access macOS's privacy protection checks).
    pub fn check_readable(&self) -> Result<(), AppleMailError> {
        std::fs::read_dir(&self.root).map_err(|e| AppleMailError::from_io(&self.root, &e))?;
        let index = self.index_path();
        std::fs::File::open(&index).map_err(|e| AppleMailError::from_io(&index, &e))?;
        Ok(())
    }

    /// Open the index read-only, in place (module documentation): a `file:`
    /// URI with `mode=ro`, never `immutable`, so the WAL is read.
    fn open_index(&self) -> Result<rusqlite::Connection, AppleMailError> {
        let index = self.index_path();
        std::fs::File::open(&index).map_err(|e| AppleMailError::from_io(&index, &e))?;
        let uri = url::Url::from_file_path(&index)
            .map_err(|()| AppleMailError::Index("the index path is not absolute".to_string()))?;
        let uri = format!("{uri}?mode=ro");
        let connection = rusqlite::Connection::open_with_flags(
            uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| AppleMailError::Index(e.to_string()))?;
        connection
            .busy_timeout(INDEX_BUSY_TIMEOUT)
            .map_err(|e| AppleMailError::Index(e.to_string()))?;
        Ok(connection)
    }

    /// The messages matching `query`, newest first, at most
    /// [`MAX_CANDIDATES`] (module documentation). A pre-filter: nothing here
    /// is trusted beyond choosing which messages to read.
    pub fn candidates(
        &self,
        query: &CandidateQuery<'_>,
    ) -> Result<Vec<IndexedMessage>, AppleMailError> {
        let connection = self.open_index()?;
        // `addresses.address` is `COLLATE NOCASE`, so `=` ignores case;
        // `recipients.type` 0 is `To:` (1 is `Cc:`).
        let mut statement = connection
            .prepare(
                "SELECT m.ROWID, m.date_received, mb.url \
                 FROM messages m \
                 JOIN addresses s ON s.ROWID = m.sender \
                 JOIN mailboxes mb ON mb.ROWID = m.mailbox \
                 WHERE m.date_received >= ?1 \
                   AND m.deleted = 0 \
                   AND s.address LIKE ?2 ESCAPE '\\' \
                   AND EXISTS (SELECT 1 FROM recipients r \
                               JOIN addresses a ON a.ROWID = r.address \
                               WHERE r.message = m.ROWID AND r.type = 0 AND a.address = ?3) \
                 ORDER BY m.date_received DESC, m.ROWID DESC \
                 LIMIT ?4",
            )
            .map_err(|e| AppleMailError::Index(e.to_string()))?;
        let mut found: Vec<IndexedMessage> = Vec::new();
        for domain in query.sender_domains {
            let pattern = format!("%@{}", like_escape(domain));
            let rows = statement
                .query_map(
                    rusqlite::params![
                        query.since.timestamp(),
                        pattern,
                        query.recipient,
                        MAX_CANDIDATES as i64
                    ],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .map_err(|e| AppleMailError::Index(e.to_string()))?;
            for row in rows {
                let (rowid, received, mailbox_url) =
                    row.map_err(|e| AppleMailError::Index(e.to_string()))?;
                let Some(received_at) =
                    received.and_then(|secs| Utc.timestamp_opt(secs, 0).single())
                else {
                    continue;
                };
                if !found.iter().any(|m| m.rowid == rowid) {
                    found.push(IndexedMessage {
                        rowid,
                        received_at,
                        mailbox_url,
                    });
                }
            }
        }
        found.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.rowid.cmp(&a.rowid)));
        found.truncate(MAX_CANDIDATES);
        Ok(found)
    }

    /// The `.emlx` (or `.partial.emlx`) of `message`, when Mail downloaded
    /// it: `Ok(None)` when it is not on disk.
    pub fn emlx_path(&self, message: &IndexedMessage) -> Result<Option<PathBuf>, AppleMailError> {
        let Some(mailbox_dir) = self.mailbox_dir(&message.mailbox_url) else {
            return Ok(None);
        };
        let entries = match std::fs::read_dir(&mailbox_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(AppleMailError::from_io(&mailbox_dir, &error)),
        };
        let shard = shard_path(message.rowid);
        for entry in entries.flatten() {
            let path = entry.path();
            // The per-mailbox store directory (a UUID); sub-mailboxes are
            // `*.mbox` siblings of it.
            let is_store_dir = path.is_dir()
                && path.extension().is_none_or(|ext| ext != "mbox")
                && path.join("Data").is_dir();
            if !is_store_dir {
                continue;
            }
            let messages = path.join("Data").join(&shard).join("Messages");
            for name in [
                format!("{}.emlx", message.rowid),
                format!("{}.partial.emlx", message.rowid),
            ] {
                let candidate = messages.join(name);
                if candidate.is_file() {
                    return Ok(Some(candidate));
                }
            }
        }
        Ok(None)
    }

    /// The raw RFC 5322 message of `message`, when Mail downloaded it.
    pub fn read_message(
        &self,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, AppleMailError> {
        let Some(path) = self.emlx_path(message)? else {
            return Ok(None);
        };
        let size = std::fs::metadata(&path).map_err(|e| AppleMailError::from_io(&path, &e))?.len();
        if size > MAX_EMLX_BYTES {
            return Ok(None);
        }
        let bytes =
            Zeroizing::new(std::fs::read(&path).map_err(|e| AppleMailError::from_io(&path, &e))?);
        Ok(emlx_message(&bytes).map(|raw| Zeroizing::new(raw.to_vec())))
    }

    /// The directory of the mailbox `url` in this store.
    fn mailbox_dir(&self, url: &str) -> Option<PathBuf> {
        mailbox_relative_dir(url).map(|relative| self.root.join(relative))
    }
}

/// The directory of the mailbox `url` relative to a store root
/// (`imap://<account>/<a>/<b>` → `<account>/<a>.mbox/<b>.mbox`), or `None`
/// for a URL that does not name one safely (no `..`, no separators inside a
/// segment).
fn mailbox_relative_dir(url: &str) -> Option<PathBuf> {
    let (_, rest) = url.split_once("://")?;
    let (account, path) = rest.split_once('/')?;
    let account_ok =
        !account.is_empty() && account.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !account_ok {
        return None;
    }
    let mut dir = PathBuf::from(account);
    for segment in path.split('/') {
        let decoded = urlencoding::decode(segment).ok()?;
        if decoded.is_empty()
            || decoded == "."
            || decoded == ".."
            || decoded.contains(['/', '\\', '\0'])
        {
            return None;
        }
        dir.push(format!("{decoded}.mbox"));
    }
    Some(dir)
}

/// `domain` escaped for a `LIKE … ESCAPE '\'` pattern.
fn like_escape(domain: &str) -> String {
    domain.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// The `Data/` sub-path of a row id: the digits of `rowid / 1000`, last
/// digit first, one directory each (`763155` → `3/6/7`); empty below 1000.
pub fn shard_path(rowid: i64) -> PathBuf {
    let thousands = rowid.max(0) / 1000;
    if thousands == 0 {
        return PathBuf::new();
    }
    thousands.to_string().chars().rev().map(|c| c.to_string()).collect()
}

/// The RFC 5322 message inside an `.emlx` file: a first line holding its
/// length in bytes, the message, then Mail's property list.
pub fn emlx_message(bytes: &[u8]) -> Option<&[u8]> {
    let newline = bytes.iter().position(|b| *b == b'\n')?;
    let length: usize = std::str::from_utf8(&bytes[..newline]).ok()?.trim().parse().ok()?;
    let rest = &bytes[newline + 1..];
    (length <= rest.len()).then(|| &rest[..length])
}

/// `raw` with every bare `LF` made `CRLF`: Mail stores messages with `LF`
/// line ends, and a DKIM signature covers the message in its wire form
/// (RFC 5322 §2.1, RFC 6376 §3.4).
pub fn to_crlf(raw: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 40);
    let mut previous = 0u8;
    for &byte in raw {
        if byte == b'\n' && previous != b'\r' {
            out.push(b'\r');
        }
        out.push(byte);
        previous = byte;
    }
    Zeroizing::new(out)
}

/// What the inbox asks of Mail.app itself (module documentation). The
/// production implementation is [`OsascriptMailApp`]; a host without
/// Mail.app (and the tests, which run without one) use [`NoMailApp`].
#[async_trait::async_trait]
pub trait MailApp: Send + Sync {
    /// Ask Mail to check every account for new mail.
    async fn check_for_new_mail(&self) -> Result<(), String>;

    /// The raw source of the message `rowid` of the mailbox `mailbox_url`,
    /// which Mail fetches from the server when it has not downloaded it.
    async fn message_source(
        &self,
        rowid: i64,
        mailbox_url: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
}

/// A [`MailApp`] that asks nothing (no Mail.app to ask).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoMailApp;

#[async_trait::async_trait]
impl MailApp for NoMailApp {
    async fn check_for_new_mail(&self) -> Result<(), String> {
        Ok(())
    }

    async fn message_source(
        &self,
        _rowid: i64,
        _mailbox_url: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Ok(None)
    }
}

/// Mail.app through `osascript` (AppleScript), each call bounded by
/// [`OsascriptMailApp::timeout`]. Needs the GUI session (Automation
/// permission for Mail is asked for once).
#[derive(Debug, Clone)]
pub struct OsascriptMailApp {
    /// The longest one AppleScript call may take (a busy Mail answers
    /// slowly; the call is then abandoned and the read goes on).
    pub timeout: Duration,
}

impl Default for OsascriptMailApp {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(45),
        }
    }
}

impl OsascriptMailApp {
    async fn run(&self, script: &str) -> Result<Zeroizing<Vec<u8>>, String> {
        let child = tokio::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("osascript: {e}"))?;
        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| format!("Mail did not answer within {:?}", self.timeout))?
            .map_err(|e| format!("osascript: {e}"))?;
        if !output.status.success() {
            // stderr names the AppleScript error; it never holds the source.
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("osascript failed: {}", stderr.trim()));
        }
        Ok(Zeroizing::new(output.stdout))
    }
}

/// The AppleScript literal of `text`, or `None` when it holds a character
/// that would need escaping (a mailbox name never does on the hosts seen).
fn applescript_string(text: &str) -> Option<String> {
    (!text.contains(['"', '\\', '\n', '\r'])).then(|| format!("\"{text}\""))
}

#[async_trait::async_trait]
impl MailApp for OsascriptMailApp {
    async fn check_for_new_mail(&self) -> Result<(), String> {
        self.run(NUDGE_SCRIPT).await.map(drop)
    }

    async fn message_source(
        &self,
        rowid: i64,
        mailbox_url: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let Some(script) = source_script(rowid, mailbox_url) else {
            return Ok(None);
        };
        Ok(script_answer(&self.run(&script).await?))
    }
}

/// The AppleScript that asks Mail to check every account for new mail.
const NUDGE_SCRIPT: &str = "tell application \"Mail\" to check for new mail";

/// The AppleScript that returns the raw source of the message `rowid` of
/// the mailbox `mailbox_url` (`imap://<account id>/<percent-encoded path>`):
/// Mail's AppleScript `id` of an account is that UUID, and of a message its
/// Envelope Index row id. `None` for a URL it cannot name safely.
fn source_script(rowid: i64, mailbox_url: &str) -> Option<String> {
    let (account, path) =
        mailbox_url.split_once("://").and_then(|(_, rest)| rest.split_once('/'))?;
    let path = urlencoding::decode(path).ok()?;
    let account = applescript_string(account)?;
    let mailbox = applescript_string(&path)?;
    Some(format!(
        "tell application \"Mail\"\n\
         set theAccount to first account whose id is {account}\n\
         set theMailbox to mailbox {mailbox} of theAccount\n\
         return source of (first message of theMailbox whose id is {rowid})\n\
         end tell"
    ))
}

/// `osascript`'s answer without the one newline it ends with; `None` when
/// empty.
fn script_answer(answer: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let trimmed = answer.strip_suffix(b"\n").unwrap_or(answer);
    (!trimmed.is_empty()).then(|| Zeroizing::new(trimmed.to_vec()))
}

/// One Mac whose Mail.app holds sign-in mail (module documentation, "Mail
/// hosts"): this host, read in process ([`LocalMailHost`]), or another fleet
/// Mac, read over ssh ([`RemoteMailHost`]). Every method is read-only
/// towards Mail's store.
#[async_trait::async_trait]
pub trait MailHost: Send + Sync {
    /// The host's name in reports (`local`, or the ssh host).
    fn name(&self) -> &str;

    /// Prove the host's store readable.
    async fn check_readable(&self) -> Result<(), AppleMailError>;

    /// The index matches of `query` (an [`AppleMailStore::candidates`] on
    /// that host).
    async fn candidates(
        &self,
        query: &CandidateQuery<'_>,
    ) -> Result<Vec<IndexedMessage>, AppleMailError>;

    /// The raw message of `message` from its `.emlx`, when Mail downloaded
    /// it.
    async fn read_message(
        &self,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, AppleMailError>;

    /// Ask that host's Mail to check for new mail.
    async fn check_for_new_mail(&self) -> Result<(), String>;

    /// Ask that host's Mail for the source of `message` (it fetches a body
    /// it has not downloaded).
    async fn message_source(
        &self,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String>;
}

/// This host's Mail store, read by this process: the process itself needs
/// Full Disk Access (module documentation).
pub struct LocalMailHost {
    store: AppleMailStore,
    app: Arc<dyn MailApp>,
}

impl LocalMailHost {
    /// The host over `store`, asking Mail.app through `app`.
    pub fn new(store: AppleMailStore, app: Arc<dyn MailApp>) -> Self {
        Self { store, app }
    }
}

#[async_trait::async_trait]
impl MailHost for LocalMailHost {
    fn name(&self) -> &str {
        LOCAL_MAIL_HOST
    }

    async fn check_readable(&self) -> Result<(), AppleMailError> {
        self.store.check_readable()
    }

    async fn candidates(
        &self,
        query: &CandidateQuery<'_>,
    ) -> Result<Vec<IndexedMessage>, AppleMailError> {
        self.store.candidates(query)
    }

    async fn read_message(
        &self,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, AppleMailError> {
        self.store.read_message(message)
    }

    async fn check_for_new_mail(&self) -> Result<(), String> {
        self.app.check_for_new_mail().await
    }

    async fn message_source(
        &self,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        self.app.message_source(message.rowid, &message.mailbox_url).await
    }
}

/// The name of this host in a `--mail-host` list.
pub const LOCAL_MAIL_HOST: &str = "local";

/// The shell script a [`RemoteMailHost`] runs on the Mac (`/bin/sh -s`, the
/// script on stdin). It finds the user's store (the highest
/// `~/Library/Mail/V<n>` with an Envelope Index) and then, by its first
/// argument:
///
/// * `check` — nothing more;
/// * `query <sql>` — runs the read-only query with the system `sqlite3`
///   (`-readonly`, a `file:` URI with `mode=ro`: the WAL is read, nothing is
///   copied) and prints JSON rows;
/// * `emlx <mailbox dir> <shard> <rowid>` — prints the message's `.emlx`
///   (exit 3 when it is not on disk);
/// * `osascript <script>` — runs an AppleScript (Mail's nudge or a source).
///
/// A permission refusal on the store (macOS answers `Operation not
/// permitted` to a process without Full Disk Access) exits 77, a missing
/// store 78.
const REMOTE_SCRIPT: &str = r#"set -u
fail() { code=$1; shift; printf '%s\n' "$*" >&2; exit "$code"; }
probe() {
  if ! out=$(ls -d "$1/." 2>&1 >/dev/null) || ! out=$(ls "$1" 2>&1 >/dev/null); then
    case $out in
      *"not permitted"*|*"ermission denied"*) fail 77 "$out" ;;
      *"No such file"*) fail 78 "$out" ;;
      *) fail 79 "$out" ;;
    esac
  fi
}
mode=$1; shift
if [ "$mode" = osascript ]; then exec osascript -e "$1"; fi
mail="$HOME/Library/Mail"
probe "$mail"
store=""; best=-1
for d in "$mail"/V*; do
  v=${d##*/V}
  case $v in ''|*[!0-9]*) continue ;; esac
  if [ -f "$d/MailData/Envelope Index" ] && [ "$v" -gt "$best" ]; then best=$v; store=$d; fi
done
[ -n "$store" ] || fail 78 "no Apple Mail store with an Envelope Index under $mail"
probe "$store"
index="$store/MailData/Envelope Index"
if ! out=$(head -c 1 "$index" 2>&1 >/dev/null); then
  case $out in *"not permitted"*|*"ermission denied"*) fail 77 "$out" ;; *) fail 79 "$out" ;; esac
fi
case $mode in
  check) exit 0 ;;
  query)
    uri="file:$(printf '%s' "$index" | sed 's/%/%25/g; s/ /%20/g; s/?/%3F/g; s/#/%23/g')?mode=ro"
    exec sqlite3 -readonly -json -cmd '.timeout 5000' "$uri" "$1" ;;
  emlx)
    for d in "$store/$1"/*/; do
      for n in "$3.emlx" "$3.partial.emlx"; do
        f="${d}Data/$2/Messages/$n"
        if [ -f "$f" ]; then exec cat "$f"; fi
      done
    done
    exit 3 ;;
  *) fail 2 "unknown mode $mode" ;;
esac
"#;

/// Another fleet Mac whose Mail.app holds sign-in mail, read over ssh
/// (`ssh -o BatchMode=yes <host> /bin/sh -s`, [`REMOTE_SCRIPT`] on stdin):
/// the Envelope Index is opened there read-only and in place, and only the
/// query's rows and the chosen `.emlx` come back. The ssh session needs
/// Full Disk Access on that Mac (System Settings > General > Sharing >
/// Remote Login: "Allow full disk access for remote users").
pub struct RemoteMailHost {
    name: String,
    /// The command that runs `/bin/sh -s` on the host, before its arguments.
    command: Vec<String>,
    /// Whether the arguments pass through a remote shell (ssh joins them),
    /// so they are quoted.
    remote_shell: bool,
    /// The longest one call may take.
    pub timeout: Duration,
}

impl std::fmt::Debug for RemoteMailHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteMailHost")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// What a [`RemoteMailHost`] call answered.
struct RemoteAnswer {
    status: Option<i32>,
    stdout: Zeroizing<Vec<u8>>,
    stderr: String,
}

impl RemoteMailHost {
    /// The Mac `host`, reached by `ssh` (an alias of the user's ssh
    /// configuration, or `user@host`).
    pub fn ssh(host: &str) -> Result<Self, AppleMailError> {
        let valid = !host.is_empty()
            && !host.starts_with('-')
            && host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._@".contains(&b));
        if !valid {
            return Err(AppleMailError::Unreachable {
                host: host.to_string(),
                detail: "not a host name".to_string(),
            });
        }
        Ok(Self {
            name: host.to_string(),
            command: vec![
                "ssh".to_string(),
                "-o".to_string(),
                "BatchMode=yes".to_string(),
                "-o".to_string(),
                "ConnectTimeout=10".to_string(),
                host.to_string(),
                "/bin/sh".to_string(),
                "-s".to_string(),
                "--".to_string(),
            ],
            remote_shell: true,
            timeout: Duration::from_secs(60),
        })
    }

    /// A host reached by running `command` (which must run `/bin/sh -s`
    /// with the following arguments) without a remote shell: the tests run
    /// [`REMOTE_SCRIPT`] here, over a store under a test `HOME`.
    pub fn with_command(name: &str, command: Vec<String>) -> Self {
        Self {
            name: name.to_string(),
            command,
            remote_shell: false,
            timeout: Duration::from_secs(60),
        }
    }

    async fn call(&self, args: &[&str]) -> Result<RemoteAnswer, AppleMailError> {
        use tokio::io::AsyncWriteExt as _;
        let unreachable = |detail: String| AppleMailError::Unreachable {
            host: self.name.clone(),
            detail,
        };
        let (program, fixed) = self
            .command
            .split_first()
            .ok_or_else(|| unreachable("no command".to_string()))?;
        let mut command = tokio::process::Command::new(program);
        command.args(fixed);
        for arg in args {
            if self.remote_shell {
                command.arg(sh_quote(arg));
            } else {
                command.arg(arg);
            }
        }
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| unreachable(e.to_string()))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(REMOTE_SCRIPT.as_bytes())
                .await
                .map_err(|e| unreachable(e.to_string()))?;
        }
        let output = tokio::time::timeout(self.timeout, child.wait_with_output())
            .await
            .map_err(|_| unreachable(format!("no answer within {:?}", self.timeout)))?
            .map_err(|e| unreachable(e.to_string()))?;
        Ok(RemoteAnswer {
            status: output.status.code(),
            stdout: Zeroizing::new(output.stdout),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        })
    }

    /// The store error of a failed call (module documentation).
    fn store_error(&self, answer: &RemoteAnswer) -> AppleMailError {
        let path = format!("{}:~/Library/Mail", self.name);
        match answer.status {
            Some(77) => AppleMailError::NoFullDiskAccess {
                path,
                detail: answer.stderr.clone(),
            },
            Some(78) => AppleMailError::NoStore(path),
            // ssh's own failures (connection, authentication).
            Some(255) | None => AppleMailError::Unreachable {
                host: self.name.clone(),
                detail: answer.stderr.clone(),
            },
            Some(code) => {
                AppleMailError::Index(format!("{} answered {code}: {}", self.name, answer.stderr))
            }
        }
    }
}

/// `text` quoted for a POSIX shell.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `text` as an SQL string literal.
fn sql_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The candidate query of [`AppleMailStore::candidates`] with its values
/// inlined, for the remote `sqlite3` (which takes no bound parameters).
/// Every value is an integer, or a literal of text without control
/// characters (`None` otherwise).
fn candidate_sql(query: &CandidateQuery<'_>) -> Option<String> {
    let clean = |text: &str| !text.chars().any(char::is_control);
    if !clean(query.recipient) || !query.sender_domains.iter().all(|d| clean(d)) {
        return None;
    }
    let senders: Vec<String> = query
        .sender_domains
        .iter()
        .map(|domain| {
            format!(
                "s.address LIKE {} ESCAPE '\\'",
                sql_literal(&format!("%@{}", like_escape(domain)))
            )
        })
        .collect();
    if senders.is_empty() {
        return None;
    }
    Some(format!(
        "SELECT m.ROWID AS rowid, m.date_received AS received, mb.url AS url \
         FROM messages m \
         JOIN addresses s ON s.ROWID = m.sender \
         JOIN mailboxes mb ON mb.ROWID = m.mailbox \
         WHERE m.date_received >= {since} \
           AND m.deleted = 0 \
           AND ({senders}) \
           AND EXISTS (SELECT 1 FROM recipients r \
                       JOIN addresses a ON a.ROWID = r.address \
                       WHERE r.message = m.ROWID AND r.type = 0 AND a.address = {recipient}) \
         ORDER BY m.date_received DESC, m.ROWID DESC \
         LIMIT {limit}",
        since = query.since.timestamp(),
        senders = senders.join(" OR "),
        recipient = sql_literal(query.recipient),
        limit = MAX_CANDIDATES,
    ))
}

#[derive(serde::Deserialize)]
struct RemoteRow {
    rowid: i64,
    received: Option<i64>,
    url: String,
}

#[async_trait::async_trait]
impl MailHost for RemoteMailHost {
    fn name(&self) -> &str {
        &self.name
    }

    async fn check_readable(&self) -> Result<(), AppleMailError> {
        let answer = self.call(&["check"]).await?;
        match answer.status {
            Some(0) => Ok(()),
            _ => Err(self.store_error(&answer)),
        }
    }

    async fn candidates(
        &self,
        query: &CandidateQuery<'_>,
    ) -> Result<Vec<IndexedMessage>, AppleMailError> {
        let sql = candidate_sql(query)
            .ok_or_else(|| AppleMailError::Index("the query holds a control character".into()))?;
        let answer = self.call(&["query", &sql]).await?;
        if answer.status != Some(0) {
            return Err(self.store_error(&answer));
        }
        // `sqlite3 -json` prints nothing for no rows.
        let text = String::from_utf8_lossy(&answer.stdout);
        let rows: Vec<RemoteRow> = if text.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(text.trim()).map_err(|e| {
                AppleMailError::Index(format!("{}: unreadable rows: {e}", self.name))
            })?
        };
        let mut found: Vec<IndexedMessage> = rows
            .into_iter()
            .filter_map(|row| {
                let received_at = Utc.timestamp_opt(row.received?, 0).single()?;
                Some(IndexedMessage {
                    rowid: row.rowid,
                    received_at,
                    mailbox_url: row.url,
                })
            })
            .collect();
        found.truncate(MAX_CANDIDATES);
        Ok(found)
    }

    async fn read_message(
        &self,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, AppleMailError> {
        let Some(relative) = mailbox_relative_dir(&message.mailbox_url) else {
            return Ok(None);
        };
        let (Some(relative), Some(shard)) = (
            relative.to_str(),
            shard_path(message.rowid).to_str().map(str::to_string),
        ) else {
            return Ok(None);
        };
        let rowid = message.rowid.to_string();
        let answer = self.call(&["emlx", relative, &shard, &rowid]).await?;
        match answer.status {
            Some(0) => {
                if answer.stdout.len() as u64 > MAX_EMLX_BYTES {
                    return Ok(None);
                }
                Ok(emlx_message(&answer.stdout).map(|raw| Zeroizing::new(raw.to_vec())))
            }
            Some(3) => Ok(None),
            _ => Err(self.store_error(&answer)),
        }
    }

    async fn check_for_new_mail(&self) -> Result<(), String> {
        let answer = self.call(&["osascript", NUDGE_SCRIPT]).await.map_err(|e| e.to_string())?;
        match answer.status {
            Some(0) => Ok(()),
            _ => Err(format!("{}: {}", self.name, answer.stderr)),
        }
    }

    async fn message_source(
        &self,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let Some(script) = source_script(message.rowid, &message.mailbox_url) else {
            return Ok(None);
        };
        let answer = self.call(&["osascript", &script]).await.map_err(|e| e.to_string())?;
        match answer.status {
            Some(0) => Ok(script_answer(&answer.stdout)),
            _ => Err(format!("{}: {}", self.name, answer.stderr)),
        }
    }
}

#[derive(Default)]
struct InboxState {
    pending: Option<PendingLinkRequest>,
    /// The hosts readable when the login opened (indices into the inbox's
    /// hosts).
    live_hosts: Vec<usize>,
    /// Matches already indexed when the login opened, by (host, row id).
    baseline: HashSet<(usize, i64)>,
    /// Messages decided (accepted or refused) in this process.
    decided: HashSet<(usize, i64)>,
    /// Messages whose source was already asked of Mail.
    asked: HashSet<(usize, i64)>,
    /// Messages reported as indexed without a body.
    reported_bodyless: HashSet<(usize, i64)>,
    /// Hosts whose failed read was already reported in this login.
    reported_failures: HashSet<usize>,
    last_nudge: Option<Instant>,
    /// The host the taken mail came from.
    taken_from: Option<String>,
}

/// Whether a pending login notes the matches already indexed when it opens
/// as its baseline (never its mail).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Baseline {
    /// Note them: a login opened now, before its mail is requested.
    Note,
    /// Do not: a window that starts at an explicit, earlier request time.
    Skip,
}

/// A [`LoginMailChannel`] over the Mail stores of one or more Macs for one
/// account (module documentation).
pub struct AppleMailLoginLinkInbox {
    account: String,
    recipient: Zeroizing<String>,
    hosts: Vec<Arc<dyn MailHost>>,
    authenticator: InboundMailAuthenticator,
    profiles: LoginSenderProfiles,
    state: tokio::sync::Mutex<InboxState>,
}

impl std::fmt::Debug for AppleMailLoginLinkInbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppleMailLoginLinkInbox")
            .field("account", &self.account)
            .field(
                "hosts",
                &self.hosts.iter().map(|h| h.name().to_string()).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl AppleMailLoginLinkInbox {
    /// The inbox of `account`, whose sign-in mail is addressed to
    /// `recipient`, polling every host of `hosts` for each login.
    pub fn new(
        account: impl Into<String>,
        recipient: &str,
        hosts: Vec<Arc<dyn MailHost>>,
        authenticator: InboundMailAuthenticator,
    ) -> Self {
        Self {
            account: account.into(),
            recipient: Zeroizing::new(recipient.trim().to_ascii_lowercase()),
            hosts,
            authenticator,
            profiles: LoginSenderProfiles::built_in(),
            state: tokio::sync::Mutex::new(InboxState::default()),
        }
    }

    fn query<'a>(&'a self, request: &'a PendingLinkRequest) -> CandidateQuery<'a> {
        CandidateQuery {
            sender_domains: &request.allowed_sender_domains,
            recipient: &self.recipient,
            since: request.issued_at - chrono::Duration::seconds(ARRIVAL_CLOCK_SKEW_SECS),
        }
    }

    /// Ask every live host's Mail for new mail when [`NUDGE_INTERVAL`] has
    /// passed. A failure is not the read's: Mail may simply be busy.
    async fn nudge(&self, state: &mut InboxState) {
        if state.last_nudge.is_some_and(|at| at.elapsed() < NUDGE_INTERVAL) {
            return;
        }
        state.last_nudge = Some(Instant::now());
        for &index in &state.live_hosts {
            if let Err(error) = self.hosts[index].check_for_new_mail().await {
                tracing::debug!(
                    account = %self.account,
                    host = self.hosts[index].name(),
                    %error,
                    "Mail did not check for new mail"
                );
            }
        }
    }

    /// The raw message of `message` on host `index`: from its `.emlx`, else
    /// once from that host's Mail.
    async fn raw_message(
        &self,
        state: &mut InboxState,
        index: usize,
        message: &IndexedMessage,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, AppleMailError> {
        let host = &self.hosts[index];
        if let Some(raw) = host.read_message(message).await? {
            return Ok(Some(raw));
        }
        let key = (index, message.rowid);
        if state.asked.insert(key) {
            match host.message_source(message).await {
                Ok(Some(raw)) => return Ok(Some(raw)),
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(account = %self.account, host = host.name(), %error,
                        "Mail did not give a source");
                }
            }
        }
        if state.reported_bodyless.insert(key) {
            tracing::warn!(
                account = %self.account,
                host = host.name(),
                "a matching sign-in mail is indexed by Apple Mail but its body is not downloaded \
                 (Mail does not download Gmail's Spam folder): mark Claude's sign-in mail as not \
                 spam, or let Mail download it"
            );
        }
        Ok(None)
    }

    /// Authenticate and accept one raw message for `request`.
    async fn decide(
        &self,
        raw: &[u8],
        message: &IndexedMessage,
        request: &PendingLinkRequest,
        now: DateTime<Utc>,
    ) -> Decision {
        let wire = to_crlf(raw);
        let authentication = match self.authenticator.authenticate(&wire).await {
            Ok(authentication) => authentication,
            Err(MailAuthError::TempError(_)) => return Decision::Retry,
            Err(_) => return Decision::Refused,
        };
        let authenticated = authentication.authenticated_domain().map(str::to_string);
        let Some(email) = parse_inbound_email(&wire, authenticated, message.received_at) else {
            return Decision::Refused;
        };
        match accept_for_request(request, &email, now) {
            Ok(resolved) => Decision::Accepted(resolved),
            Err(reason) => {
                tracing::debug!(
                    account = %self.account,
                    reason = reason.as_str(),
                    "an Apple Mail candidate was refused"
                );
                Decision::Refused
            }
        }
    }

    /// Open a pending login for mail received from `issued_at` (less the
    /// clock skew) until `expires_at` ([`LoginMailChannel::open`] opens one
    /// from now, noting the baseline; `apple-mail-check` one from the time
    /// the operator requested the mail, without a baseline, since the
    /// explicit start already excludes earlier mail).
    pub async fn open_window(
        &self,
        profile: &str,
        issued_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
        baseline_rule: Baseline,
    ) -> Result<PendingLogin, LoginMailChannelError> {
        if is_forwarding_confirmation_profile(profile) {
            return Err(LoginMailChannelError::Rejected(format!(
                "{profile} is a forwarding-confirmation profile; Apple Mail read opens login \
                 senders only"
            )));
        }
        let sender = self.profiles.get(profile).ok_or_else(|| {
            LoginMailChannelError::Rejected(format!("unknown sender profile {profile:?}"))
        })?;
        if self.recipient.is_empty() {
            return Err(LoginMailChannelError::Rejected(
                "Apple Mail read needs the account's address".to_string(),
            ));
        }
        if self.hosts.is_empty() {
            return Err(LoginMailChannelError::Rejected(
                "Apple Mail read has no mail host".to_string(),
            ));
        }
        let request = PendingLinkRequest {
            nonce: Uuid::now_v7(),
            account: self.account.clone(),
            allowed_sender_domains: sender.sender_domains.clone(),
            subject_contains: sender.subject_contains.clone(),
            recipient: Some(self.recipient.to_string()),
            issued_at,
            expires_at,
        };
        let mut live_hosts = Vec::new();
        let mut baseline = HashSet::new();
        let mut failures = Vec::new();
        for (index, host) in self.hosts.iter().enumerate() {
            let read = match host.check_readable().await {
                Ok(()) => host.candidates(&self.query(&request)).await,
                Err(error) => Err(error),
            };
            match read {
                Ok(found) => {
                    live_hosts.push(index);
                    if baseline_rule == Baseline::Note {
                        baseline.extend(found.into_iter().map(|m| (index, m.rowid)));
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        account = %self.account,
                        host = host.name(),
                        code = error.code(),
                        "an Apple Mail host cannot be read: {error}"
                    );
                    failures.push(format!("{}: {error}", host.name()));
                }
            }
        }
        if live_hosts.is_empty() {
            return Err(LoginMailChannelError::Rejected(failures.join("; ")));
        }
        let opened = PendingLogin {
            nonce: request.nonce,
            profile: profile.to_string(),
            sender_domains: request.allowed_sender_domains.clone(),
            expires_at: request.expires_at,
        };
        let mut state = self.state.lock().await;
        state.baseline = baseline;
        state.live_hosts = live_hosts;
        state.reported_failures.clear();
        state.pending = Some(request);
        state.last_nudge = None;
        state.taken_from = None;
        tracing::info!(
            account = %self.account,
            hosts = state.live_hosts.len(),
            baseline = state.baseline.len(),
            "Apple Mail pending login opened"
        );
        Ok(opened)
    }

    /// The host the last taken mail came from (reports).
    pub async fn taken_from(&self) -> Option<String> {
        self.state.lock().await.taken_from.clone()
    }

    /// One read of host `index` for `request`.
    async fn read_host(
        &self,
        state: &mut InboxState,
        index: usize,
        request: &PendingLinkRequest,
        now: DateTime<Utc>,
    ) -> Result<Option<ResolvedLink>, AppleMailError> {
        let candidates = self.hosts[index].candidates(&self.query(request)).await?;
        for message in candidates {
            let key = (index, message.rowid);
            if state.baseline.contains(&key) || state.decided.contains(&key) {
                continue;
            }
            let Some(raw) = self.raw_message(state, index, &message).await? else {
                continue;
            };
            match self.decide(&raw, &message, request, now).await {
                Decision::Accepted(resolved) => {
                    state.decided.insert(key);
                    return Ok(Some(resolved));
                }
                Decision::Refused => {
                    state.decided.insert(key);
                }
                Decision::Retry => {}
            }
        }
        Ok(None)
    }
}

enum Decision {
    Accepted(ResolvedLink),
    Refused,
    Retry,
}

#[async_trait::async_trait]
impl LoginMailChannel for AppleMailLoginLinkInbox {
    /// Open a pending login: prove each host readable and note its
    /// baseline. A host that cannot be read is reported by its named
    /// failure and left out of this login; the login is refused only when
    /// no host can be read.
    async fn open(
        &self,
        profile: &str,
        ttl: Option<Duration>,
    ) -> Result<PendingLogin, LoginMailChannelError> {
        let now = Utc::now();
        let ttl = ttl.unwrap_or(MAX_PENDING_TTL).min(MAX_PENDING_TTL);
        let expires_at =
            now + chrono::Duration::from_std(ttl).unwrap_or_else(|_| chrono::Duration::minutes(15));
        self.open_window(profile, now, expires_at, Baseline::Note).await
    }

    /// One read of every live host for the pending login `nonce`. A host
    /// whose read fails is skipped this time (reported once); the take
    /// fails only when every host failed.
    async fn take(&self, nonce: Uuid) -> Result<Option<ResolvedLink>, LoginMailChannelError> {
        let mut state = self.state.lock().await;
        let Some(request) = state.pending.clone().filter(|p| p.nonce == nonce) else {
            return Err(LoginMailChannelError::Gone {
                reason: "pending-login-gone".to_string(),
            });
        };
        let now = Utc::now();
        if now > request.expires_at {
            state.pending = None;
            return Err(LoginMailChannelError::Gone {
                reason: "pending-login-expired".to_string(),
            });
        }
        self.nudge(&mut state).await;
        let mut failures = Vec::new();
        for index in state.live_hosts.clone() {
            match self.read_host(&mut state, index, &request, now).await {
                Ok(Some(resolved)) => {
                    // Single use: the login and the message are spent.
                    state.pending = None;
                    state.taken_from = Some(self.hosts[index].name().to_string());
                    tracing::info!(
                        account = %self.account,
                        host = self.hosts[index].name(),
                        "Apple Mail sign-in mail taken"
                    );
                    return Ok(Some(resolved));
                }
                Ok(None) => {}
                Err(error) => {
                    if state.reported_failures.insert(index) {
                        tracing::warn!(
                            account = %self.account,
                            host = self.hosts[index].name(),
                            code = error.code(),
                            "an Apple Mail host read failed: {error}"
                        );
                    }
                    failures.push(format!("{}: {error}", self.hosts[index].name()));
                }
            }
        }
        if failures.len() == state.live_hosts.len() {
            // Every host failed: transient (the driver retries in its window).
            return Err(LoginMailChannelError::Unavailable(failures.join("; ")));
        }
        Ok(None)
    }

    async fn close(&self, nonce: Uuid) -> Result<bool, LoginMailChannelError> {
        let mut state = self.state.lock().await;
        let open = state.pending.as_ref().is_some_and(|p| p.nonce == nonce);
        if open {
            state.pending = None;
        }
        Ok(open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_reverse_the_thousands_digits() {
        assert_eq!(shard_path(455), PathBuf::new());
        assert_eq!(shard_path(763_155), PathBuf::from("3/6/7"));
        assert_eq!(shard_path(1_000), PathBuf::from("1"));
        assert_eq!(shard_path(12_345), PathBuf::from("2/1"));
    }

    #[test]
    fn emlx_holds_its_length_then_the_message() {
        let file = b"10  \nFrom: a\n\nb<?xml version=\"1.0\"?><plist/>";
        assert_eq!(emlx_message(file), Some(&b"From: a\n\nb"[..]));
        assert_eq!(emlx_message(b"999\nshort"), None);
        assert_eq!(emlx_message(b"x\nmessage"), None);
    }

    #[test]
    fn bare_line_feeds_become_crlf_once() {
        assert_eq!(&to_crlf(b"a\nb\r\nc\n")[..], b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn mailbox_urls_map_into_the_store_only() {
        let store = AppleMailStore::at("/m/V10");
        assert_eq!(
            store.mailbox_dir("imap://8C6D-AB/%5BGmail%5D/All%20Mail"),
            Some(PathBuf::from("/m/V10/8C6D-AB/[Gmail].mbox/All Mail.mbox"))
        );
        for bad in [
            "imap://8C6D/..%2F..",
            "imap://8C6D/%2E%2E",
            "imap://../INBOX",
            "imap://8C6D/a//b",
            "imap://8C6D/a%2Fb",
            "no-scheme",
        ] {
            assert_eq!(store.mailbox_dir(bad), None, "{bad}");
        }
    }

    #[test]
    fn like_patterns_escape_wildcards() {
        assert_eq!(like_escape("a_b%c.example"), "a\\_b\\%c.example");
    }
}
