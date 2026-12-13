// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Apple Mail login-mail source (Cloud Sessions CLD-M8;
//! `specs/Email-Login-Link-Forwarding.md` § "Apple Mail read (CLD-M8)").
//!
//! Real boundaries: the Envelope Index is a real SQLite database in WAL mode
//! with the columns Mail's schema has (sampled on m1-mini, Mail V10, macOS
//! 26.5), written by a second connection exactly as Mail writes it; the
//! `.emlx` files are real files in Mail's directory layout
//! (`<account>/[Gmail].mbox/All Mail.mbox/<store>/Data/<shard>/Messages/`),
//! with Mail's `LF` line ends; the mail is Claude's real sign-in mail shape
//! (the scrubbed fixture of `ah-credentials/tests/fixtures`) carrying a real
//! DKIM signature, verified by the production authenticator.
//!
//! Fakes, and why:
//! * **DNS** (`FixtureDns`): the DKIM key must be published somewhere a test
//!   controls; real DNS would make the test depend on the network and on a
//!   zone (`mail.anthropic.com`) nobody can publish a test key in.
//! * **ssh** (the remote-host tests): the remote script runs under a local
//!   `/bin/sh` with the test store's `HOME`, because no test can ssh into a
//!   Mac. The script, the system-style `sqlite3 -readonly` query of a
//!   `mode=ro` URI and the `.emlx` read are the production ones; only the
//!   connection is left out (`live_relogin_via_apple_mail` covers it).
//! * **Mail.app** (`ScriptedMailApp`, one test): Mail.app does not run on
//!   the Linux hosts the tests run on, and asking it for a message source
//!   needs a GUI session. The stub answers `message_source` with a message
//!   the test chose, which is what the channel would get from `osascript`;
//!   the live check (`live_relogin_via_apple_mail`, m1-mini) covers the real
//!   AppleScript.

#![cfg(unix)] // Mail's store, mode bits and `/bin/sh`.
#![allow(clippy::disallowed_methods)] // Test output, and the `sqlite3` probe.

#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator;
use ah_cli::credentials::email_forwarding_apple_mail::{
    AppleMailError, AppleMailLoginLinkInbox, AppleMailStore, LocalMailHost, MailApp, MailHost,
    NoMailApp, RemoteMailHost, shard_path,
};
use ah_credentials::{LoginMailChannel, LoginMailChannelError};
use chrono::{DateTime, Utc};
use inbound_email_support::{DKIM_SELECTOR, FixtureDns, TestLog, dkim_key_record, dkim_sign};
use zeroize::Zeroizing;

const ACCOUNT_UUID: &str = "8C6D6A2C-D232-4DAB-87B9-A7659474207B";
const STORE_UUID: &str = "F2FE1CB7-D050-44F4-845A-D689DCE543E7";
const ALL_MAIL: &str = "%5BGmail%5D/All%20Mail";
const SPAM: &str = "%5BGmail%5D/Spam";
const ACCOUNT_A: &str = "account-a@example.com";
const ACCOUNT_B: &str = "account-b@example.com";
const SENDER: &str = "mail.anthropic.com";

/// The HTML part of Claude's real sign-in mail (quoted-printable), from the
/// scrubbed fixture.
fn fixture_html_part() -> String {
    let fixture = include_str!(
        "../../ah-credentials/tests/fixtures/claude-sign-in-mail-2026-10-20.scrubbed.eml"
    );
    let (_, body) = fixture.split_once("\n\n").expect("a header section");
    body.to_string()
}

/// A Claude sign-in mail to `to` whose magic link carries `token`, DKIM-signed
/// for `mail.anthropic.com` over `from`, `to`, `subject`, `date` and
/// `message-id`, in wire form (`CRLF`).
fn sign_in_mail(to: &str, token: &str) -> String {
    let body = with_token(&fixture_html_part(), token);
    let raw = format!(
        "From: Anthropic <no-reply-test@{SENDER}>\r\n\
         To: {to}\r\n\
         Subject: Your secure link to Claude is here | 2026-12-10 02:00:00\r\n\
         Date: Thu, 10 Dec 2026 00:00:00 +0000\r\n\
         Message-ID: <{}@geopod-ismtpd-0>\r\n\
         Mime-Version: 1.0\r\n\
         Content-Type: text/html; charset=iso-8859-1\r\n\
         Content-Transfer-Encoding: quoted-printable\r\n\
         \r\n\
         {}",
        uuid::Uuid::new_v4().simple(),
        body.replace("\r\n", "\n").replace('\n', "\r\n")
    );
    dkim_sign(&raw, SENDER)
}

/// The fixture's quoted-printable HTML with the magic link's 32-character
/// token (`S`×32) replaced by `token`, across the soft line breaks (`=` at a
/// line end, RFC 2045 §6.7) quoted-printable may put inside it.
fn with_token(html_part: &str, token: &str) -> String {
    let start =
        html_part.find("magic-link#").expect("the fixture's magic link") + "magic-link#".len();
    let mut out = String::with_capacity(html_part.len());
    out.push_str(&html_part[..start]);
    let mut replacement = token.chars();
    let mut rest = &html_part[start..];
    let mut replaced = 0;
    while replaced < 32 {
        if let Some(after) = rest.strip_prefix("=\n") {
            out.push_str("=\n");
            rest = after;
            continue;
        }
        assert!(rest.starts_with('S'), "the fixture's token is S×32");
        out.push(replacement.next().expect("a 32-character token"));
        rest = &rest[1..];
        replaced += 1;
    }
    out.push_str(rest);
    out
}

/// The link [`sign_in_mail`] carries for `token` (the fixture's address part).
fn link_for(token: &str) -> String {
    format!("https://claude.ai/magic-link#{token}:YWNjb3VudC1hQGV4YW1wbGUuY29t")
}

/// A token of the fixture's length (32), distinct per `seed`.
fn token(seed: char) -> String {
    std::iter::repeat_n(seed, 32).collect()
}

/// A Mail store under a temporary home: `Library/Mail/V10` with an Envelope
/// Index in WAL mode, kept open by a writer that never checkpoints, so every
/// row it adds stays in the write-ahead log, as it does while Mail runs.
struct MailStore {
    _home: tempfile::TempDir,
    mail_dir: PathBuf,
    root: PathBuf,
    writer: rusqlite::Connection,
}

impl MailStore {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("temp home");
        let mail_dir = home.path().join("Library/Mail");
        let root = mail_dir.join("V10");
        std::fs::create_dir_all(root.join("MailData")).expect("store dirs");
        let writer =
            rusqlite::Connection::open(root.join("MailData/Envelope Index")).expect("index");
        // These PRAGMAs answer with a row, so they are read, not batched.
        let mode: String = writer
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .expect("WAL mode");
        assert_eq!(mode, "wal", "Mail's index is in WAL mode");
        let _: i64 = writer
            .query_row("PRAGMA wal_autocheckpoint = 0", [], |r| r.get(0))
            .expect("no automatic checkpoint");
        writer
            .execute_batch(
                "CREATE TABLE addresses (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
                     address TEXT COLLATE NOCASE NOT NULL, comment TEXT COLLATE BINARY NOT NULL,
                     UNIQUE(address, comment) ON CONFLICT ABORT);
                 CREATE TABLE subjects (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
                     subject TEXT COLLATE RTRIM NOT NULL, UNIQUE(subject) ON CONFLICT ABORT);
                 CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
                     url TEXT COLLATE BINARY NOT NULL, total_count INTEGER NOT NULL DEFAULT 0,
                     UNIQUE(url) ON CONFLICT ABORT);
                 CREATE TABLE messages (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
                     message_id INTEGER NOT NULL DEFAULT 0, global_message_id INTEGER NOT NULL,
                     sender INTEGER, subject INTEGER NOT NULL, date_sent INTEGER,
                     date_received INTEGER, mailbox INTEGER NOT NULL,
                     deleted INTEGER NOT NULL DEFAULT 0, size INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY, message INTEGER NOT NULL,
                     address INTEGER NOT NULL, type INTEGER, position INTEGER,
                     UNIQUE(message, type, position) ON CONFLICT ABORT);",
            )
            .expect("schema");
        // Mail's index already holds older mail when a login starts.
        let _: (i64, i64, i64) = writer
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .expect("checkpoint");
        Self {
            _home: home,
            mail_dir,
            root,
            writer,
        }
    }

    fn address(&self, address: &str) -> i64 {
        self.writer
            .execute(
                "INSERT OR IGNORE INTO addresses (address, comment) VALUES (?1, '')",
                [address],
            )
            .expect("address");
        self.writer
            .query_row(
                "SELECT ROWID FROM addresses WHERE address = ?1",
                [address],
                |r| r.get(0),
            )
            .expect("address id")
    }

    fn mailbox(&self, path: &str) -> i64 {
        let url = format!("imap://{ACCOUNT_UUID}/{path}");
        self.writer
            .execute("INSERT OR IGNORE INTO mailboxes (url) VALUES (?1)", [&url])
            .expect("mailbox");
        self.writer
            .query_row("SELECT ROWID FROM mailboxes WHERE url = ?1", [&url], |r| {
                r.get(0)
            })
            .expect("mailbox id")
    }

    /// Index message `rowid` (from Claude's sign-in sender, `To:`
    /// `index_to`, received `received`) in mailbox `path`, and, when
    /// `raw` is given, write its `.emlx` with Mail's `LF` line ends.
    fn deliver(
        &self,
        rowid: i64,
        path: &str,
        index_to: &str,
        received: DateTime<Utc>,
        raw: Option<&str>,
    ) {
        let sender = self.address(&format!("no-reply-test@{SENDER}"));
        let to = self.address(index_to);
        let mailbox = self.mailbox(path);
        self.writer
            .execute(
                "INSERT OR IGNORE INTO subjects (subject) VALUES ('Your secure link to Claude is here')",
                [],
            )
            .expect("subject");
        self.writer
            .execute(
                "INSERT INTO messages (ROWID, global_message_id, sender, subject, date_received, \
                 mailbox) VALUES (?1, ?1, ?2, 1, ?3, ?4)",
                rusqlite::params![rowid, sender, received.timestamp(), mailbox],
            )
            .expect("message");
        self.writer
            .execute(
                "INSERT INTO recipients (message, address, type, position) VALUES (?1, ?2, 0, 0)",
                rusqlite::params![rowid, to],
            )
            .expect("recipient");
        if let Some(raw) = raw {
            let dir = self.message_dir(path, rowid);
            std::fs::create_dir_all(&dir).expect("message dir");
            let message = raw.replace("\r\n", "\n");
            let emlx = format!(
                "{}\n{message}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict/></plist>\n",
                message.len()
            );
            std::fs::write(dir.join(format!("{rowid}.emlx")), emlx).expect("emlx");
        }
    }

    fn message_dir(&self, path: &str, rowid: i64) -> PathBuf {
        let mut dir = self.root.join(ACCOUNT_UUID);
        for segment in path.split('/') {
            dir.push(format!(
                "{}.mbox",
                urlencoding::decode(segment).expect("decode")
            ));
        }
        dir.join(STORE_UUID).join("Data").join(shard_path(rowid)).join("Messages")
    }

    /// This store as the local host, asking Mail through `mail_app`.
    fn local_host(&self, mail_app: Arc<dyn MailApp>) -> Arc<dyn MailHost> {
        let store = AppleMailStore::discover(&self.mail_dir).expect("the store is found");
        Arc::new(LocalMailHost::new(store, mail_app))
    }

    /// This store as a remote host: the production remote script, run by a
    /// local `/bin/sh` whose `HOME` is this store's home (what ssh runs on
    /// the Mac, minus the connection).
    fn remote_host(&self, name: &str) -> Arc<dyn MailHost> {
        Arc::new(RemoteMailHost::with_command(
            name,
            vec![
                "env".to_string(),
                format!("HOME={}", self._home.path().display()),
                "/bin/sh".to_string(),
                "-s".to_string(),
                "--".to_string(),
            ],
        ))
    }

    fn inbox(&self, recipient: &str, mail_app: Arc<dyn MailApp>) -> AppleMailLoginLinkInbox {
        inbox_over(recipient, vec![self.local_host(mail_app)])
    }

    fn wal_path(&self) -> PathBuf {
        self.root.join("MailData/Envelope Index-wal")
    }
}

fn inbox_over(recipient: &str, hosts: Vec<Arc<dyn MailHost>>) -> AppleMailLoginLinkInbox {
    AppleMailLoginLinkInbox::new(
        format!("acct-{recipient}"),
        recipient,
        hosts,
        authenticator(),
    )
}

fn authenticator() -> InboundMailAuthenticator {
    let dns = Arc::new(FixtureDns::default());
    dns.publish(
        &format!("{DKIM_SELECTOR}._domainkey.{SENDER}"),
        &dkim_key_record(),
    );
    InboundMailAuthenticator::new(dns)
}

async fn take(
    inbox: &AppleMailLoginLinkInbox,
    nonce: uuid::Uuid,
) -> Option<(Option<String>, Option<String>)> {
    inbox
        .take(nonce)
        .await
        .expect("a take succeeds")
        .map(|resolved| (resolved.url.clone(), resolved.code.clone()))
}

/// `envelope_index_rows_in_the_wal_are_seen`: a row Mail has written only
/// to the write-ahead log (not checkpointed into the database file) is
/// found, and its mail taken.
///
/// Anti-vacuity guard: an `immutable=1` open of the same file — what a
/// reader that ignores the WAL sees — does not have the row, and the WAL
/// file is not empty. Falsifying mutation: opening the index `immutable=1`
/// in `AppleMailStore::open_index` makes the take find nothing.
#[tokio::test]
async fn envelope_index_rows_in_the_wal_are_seen() {
    let mut log = TestLog::new("apple-mail-wal");
    let store = MailStore::new();
    let inbox = store.inbox(ACCOUNT_A, Arc::new(NoMailApp));
    let pending = inbox.open("claude", None).await.expect("open");

    let link = token('W');
    store.deliver(
        763_155,
        ALL_MAIL,
        ACCOUNT_A,
        Utc::now(),
        Some(&sign_in_mail(ACCOUNT_A, &link)),
    );

    // The guard: the row is in the WAL only.
    let wal_size = std::fs::metadata(store.wal_path()).map(|m| m.len()).unwrap_or(0);
    log.record(format!("WAL bytes: {wal_size}"));
    assert!(wal_size > 0, "the writer's rows are in the WAL");
    let immutable_uri = format!(
        "{}?immutable=1",
        url::Url::from_file_path(store.root.join("MailData/Envelope Index")).expect("uri")
    );
    let immutable = rusqlite::Connection::open_with_flags(
        immutable_uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("immutable open");
    let in_file: i64 = immutable
        .query_row(
            "SELECT count(*) FROM messages WHERE ROWID = 763155",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(in_file, 0, "the database file does not have the row yet");

    let taken = take(&inbox, pending.nonce).await;
    log.record(format!("taken: {}", taken.is_some()));
    assert_eq!(taken, Some((Some(link_for(&link)), None)));
    // Single use: the login is spent.
    assert!(matches!(
        inbox.take(pending.nonce).await,
        Err(LoginMailChannelError::Gone { .. })
    ));
}

/// `mail_to_another_account_is_ignored`: in the one mailbox every
/// account's sign-in mail reaches, a login of account A takes only mail
/// whose signed `To:` is A's.
///
/// Covers both layers: B's mail as Mail indexed it (the index pre-filter),
/// and B's mail under an index row that names A (as if Mail had indexed a
/// forwarded copy under A), which the signed `To:` still refuses. Negative
/// control: B's own login takes B's mail. Falsifying mutations: dropping the
/// `recipient` of the pending request, or the `r.type = 0 AND a.address`
/// clause together with the signed-`To:` check, makes A take B's link.
#[tokio::test]
async fn mail_to_another_account_is_ignored() {
    let mut log = TestLog::new("apple-mail-recipient");
    let store = MailStore::new();
    let inbox_a = store.inbox(ACCOUNT_A, Arc::new(NoMailApp));
    let inbox_b = store.inbox(ACCOUNT_B, Arc::new(NoMailApp));
    let pending_a = inbox_a.open("claude", None).await.expect("open A");
    let pending_b = inbox_b.open("claude", None).await.expect("open B");
    let now = Utc::now();

    let b_link = token('B');
    let b_mail = sign_in_mail(ACCOUNT_B, &b_link);
    store.deliver(1_001, ALL_MAIL, ACCOUNT_B, now, Some(&b_mail));
    // The same mail for B under an index row naming A.
    store.deliver(1_002, ALL_MAIL, ACCOUNT_A, now, Some(&b_mail));
    assert_eq!(
        take(&inbox_a, pending_a.nonce).await,
        None,
        "A takes none of B's mail"
    );

    let a_link = token('A');
    store.deliver(
        1_003,
        ALL_MAIL,
        ACCOUNT_A,
        now,
        Some(&sign_in_mail(ACCOUNT_A, &a_link)),
    );
    let taken_a = take(&inbox_a, pending_a.nonce).await;
    log.record(format!("A took its own: {}", taken_a.is_some()));
    assert_eq!(taken_a, Some((Some(link_for(&a_link)), None)));

    // Negative control: B's login takes B's mail.
    let taken_b = take(&inbox_b, pending_b.nonce).await;
    assert_eq!(taken_b, Some((Some(link_for(&b_link)), None)));
}

/// Mail indexed before the login opened is never its mail, even when it
/// is the account's and its link might still be valid.
#[tokio::test]
async fn mail_indexed_before_the_login_is_its_baseline() {
    let store = MailStore::new();
    let earlier = token('E');
    store.deliver(
        2_001,
        ALL_MAIL,
        ACCOUNT_A,
        Utc::now(),
        Some(&sign_in_mail(ACCOUNT_A, &earlier)),
    );
    let inbox = store.inbox(ACCOUNT_A, Arc::new(NoMailApp));
    let pending = inbox.open("claude", None).await.expect("open");
    assert_eq!(take(&inbox, pending.nonce).await, None);
}

/// Asks of Mail.app recorded, answered from a script (module header).
#[derive(Default)]
struct ScriptedMailApp {
    source: Mutex<Option<String>>,
    asked: Mutex<Vec<(i64, String)>>,
    nudges: Mutex<u32>,
}

#[async_trait::async_trait]
impl MailApp for ScriptedMailApp {
    async fn check_for_new_mail(&self) -> Result<(), String> {
        *self.nudges.lock().unwrap() += 1;
        Ok(())
    }

    async fn message_source(
        &self,
        rowid: i64,
        mailbox_url: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        self.asked.lock().unwrap().push((rowid, mailbox_url.to_string()));
        Ok(self
            .source
            .lock()
            .unwrap()
            .clone()
            .map(|s| Zeroizing::new(s.replace("\r\n", "\n").into_bytes())))
    }
}

/// A sign-in mail Mail indexed in Spam without downloading its body is
/// asked of Mail once, by its row id and mailbox, and taken from the source
/// Mail gives; the first take also asks Mail to check for new mail.
#[tokio::test]
async fn indexed_mail_without_a_body_is_asked_of_mail_once() {
    let store = MailStore::new();
    let app = Arc::new(ScriptedMailApp::default());
    let inbox = store.inbox(ACCOUNT_A, app.clone());
    let pending = inbox.open("claude", None).await.expect("open");

    store.deliver(765_588, SPAM, ACCOUNT_A, Utc::now(), None);
    assert_eq!(
        take(&inbox, pending.nonce).await,
        None,
        "Mail had nothing to give"
    );
    assert_eq!(take(&inbox, pending.nonce).await, None);
    assert_eq!(
        app.asked.lock().unwrap().clone(),
        vec![(765_588, format!("imap://{ACCOUNT_UUID}/{SPAM}"))],
        "asked once"
    );
    assert_eq!(*app.nudges.lock().unwrap(), 1, "one nudge per interval");

    let link = token('Q');
    *app.source.lock().unwrap() = Some(sign_in_mail(ACCOUNT_A, &link));
    store.deliver(765_589, SPAM, ACCOUNT_A, Utc::now(), None);
    assert_eq!(
        take(&inbox, pending.nonce).await,
        Some((Some(link_for(&link)), None))
    );
}

/// `missing_full_disk_access_is_a_named_failure`: a store the process may
/// not read is `full-disk-access-missing`, at discovery and when a login
/// opens, never "no mail".
///
/// On macOS the refusal is TCC's `EPERM`; here it is a real permission
/// refusal of the same directories (`chmod 000`), which the classifier
/// treats alike. Falsifying mutation: classifying `PermissionDenied` as
/// `NoStore` (or swallowing it as an empty result) fails both checks.
#[tokio::test]
async fn missing_full_disk_access_is_a_named_failure() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root reads a mode-000 directory");
        return;
    }
    let mut log = TestLog::new("apple-mail-fda");
    let store = MailStore::new();
    let inbox = store.inbox(ACCOUNT_A, Arc::new(NoMailApp));

    let lock = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    lock(&store.mail_dir, 0o000);
    let discovered = AppleMailStore::discover(&store.mail_dir);
    lock(&store.mail_dir, 0o755);
    let error = discovered.expect_err("refused");
    log.record(format!("discover: {error}"));
    assert_eq!(error.code(), "full-disk-access-missing");
    assert!(matches!(error, AppleMailError::NoFullDiskAccess { .. }));
    assert!(error.to_string().contains("Full Disk Access"));

    lock(&store.root, 0o000);
    let opened = inbox.open("claude", None).await;
    lock(&store.root, 0o755);
    match opened {
        Err(LoginMailChannelError::Rejected(message)) => {
            log.record(format!("open: {message}"));
            assert!(message.contains("full-disk-access-missing"), "{message}");
        }
        other => panic!("expected a named refusal, got {other:?}"),
    }
}

/// The remote script's `sqlite3` must be on `PATH` (the dev shell has it;
/// macOS ships `/usr/bin/sqlite3`).
fn have_sqlite3() -> bool {
    std::process::Command::new("sqlite3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// One login polls every mail host: the sign-in mail is in the second
/// (remote) host's store only, and is found there through the production
/// remote script, from a WAL row, with its `.emlx` read there. Negative
/// control: the local host alone finds nothing.
#[tokio::test]
async fn one_login_polls_every_mail_host() {
    assert!(have_sqlite3(), "sqlite3 is on PATH in the dev shell");
    let mut log = TestLog::new("apple-mail-hosts");
    let here = MailStore::new();
    let m4 = MailStore::new();
    let local_only = inbox_over(ACCOUNT_A, vec![here.local_host(Arc::new(NoMailApp))]);
    let both = inbox_over(
        ACCOUNT_A,
        vec![here.local_host(Arc::new(NoMailApp)), m4.remote_host("m4")],
    );
    let pending_local = local_only.open("claude", None).await.expect("open local");
    let pending = both.open("claude", None).await.expect("open both");

    let link = token('R');
    m4.deliver(
        763_155,
        ALL_MAIL,
        ACCOUNT_A,
        Utc::now(),
        Some(&sign_in_mail(ACCOUNT_A, &link)),
    );
    assert!(
        std::fs::metadata(m4.wal_path()).map(|m| m.len()).unwrap_or(0) > 0,
        "in the WAL"
    );
    assert_eq!(take(&local_only, pending_local.nonce).await, None);
    let taken = take(&both, pending.nonce).await;
    log.record(format!("taken from the remote host: {}", taken.is_some()));
    assert_eq!(taken, Some((Some(link_for(&link)), None)));
}

/// A remote host's mail is scoped like the local one's: another account's
/// mail there is not taken, and mail indexed before the login is baseline.
#[tokio::test]
async fn a_remote_host_applies_the_recipient_and_the_baseline() {
    assert!(have_sqlite3(), "sqlite3 is on PATH in the dev shell");
    let m4 = MailStore::new();
    m4.deliver(
        3_001,
        ALL_MAIL,
        ACCOUNT_A,
        Utc::now(),
        Some(&sign_in_mail(ACCOUNT_A, &token('E'))),
    );
    let inbox = inbox_over(ACCOUNT_A, vec![m4.remote_host("m4")]);
    let pending = inbox.open("claude", None).await.expect("open");
    let b_mail = sign_in_mail(ACCOUNT_B, &token('B'));
    m4.deliver(3_002, ALL_MAIL, ACCOUNT_B, Utc::now(), Some(&b_mail));
    m4.deliver(3_003, ALL_MAIL, ACCOUNT_A, Utc::now(), Some(&b_mail));
    assert_eq!(take(&inbox, pending.nonce).await, None);
}

/// Full Disk Access is a named failure per host: a host whose store
/// refuses the read is left out of the login, which reads the others; when
/// no host can be read the login is refused, naming each host's failure.
#[tokio::test]
async fn a_host_without_full_disk_access_is_named_and_left_out() {
    assert!(have_sqlite3(), "sqlite3 is on PATH in the dev shell");
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root reads a mode-000 directory");
        return;
    }
    let mut log = TestLog::new("apple-mail-host-fda");
    let here = MailStore::new();
    let m4 = MailStore::new();
    let lock = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    lock(&m4.mail_dir, 0o000);
    let remote = m4.remote_host("m4");
    let checked = remote.check_readable().await;
    let inbox = inbox_over(
        ACCOUNT_A,
        vec![here.local_host(Arc::new(NoMailApp)), remote.clone()],
    );
    let opened = inbox.open("claude", None).await;
    let alone = inbox_over(ACCOUNT_A, vec![remote]).open("claude", None).await;
    lock(&m4.mail_dir, 0o755);

    let error = checked.expect_err("refused");
    log.record(format!("remote check: {error}"));
    assert_eq!(error.code(), "full-disk-access-missing");
    assert!(opened.is_ok(), "the readable host carries the login");
    match alone {
        Err(LoginMailChannelError::Rejected(message)) => {
            log.record(format!("alone: {message}"));
            assert!(message.starts_with("m4: "), "{message}");
            assert!(message.contains("full-disk-access-missing"), "{message}");
        }
        other => panic!("expected a named refusal, got {other:?}"),
    }
}

/// `apple-mail-check` (the mail-arrival check of the live verification):
/// mail already indexed after the request time is found (an explicit start,
/// no baseline), on the host that holds it, through every rule a sign-in
/// applies, and the report carries no link. Negative control: another
/// account's mail is not found. Falsifying mutation: noting a baseline in
/// the check (`Baseline::Note`) makes it miss the mail that arrived before
/// it started.
#[tokio::test]
async fn apple_mail_check_finds_the_mail_without_spending_it() {
    let mut log = TestLog::new("apple-mail-check");
    let store = MailStore::new();
    let requested_at = Utc::now() - chrono::Duration::seconds(30);
    let link = token('C');
    store.deliver(
        4_001,
        ALL_MAIL,
        ACCOUNT_A,
        Utc::now(),
        Some(&sign_in_mail(ACCOUNT_A, &link)),
    );
    let inbox = store.inbox(ACCOUNT_A, Arc::new(NoMailApp));
    let report = ah_cli::credentials::email_login::check_with_inbox(
        &inbox,
        vec!["local".to_string()],
        requested_at,
        std::time::Duration::from_secs(5),
    )
    .await
    .expect("the check runs");
    let json = serde_json::to_string(&report).expect("report");
    log.record(format!("report: {json}"));
    assert!(report.found && report.link_found);
    assert_eq!(report.host.as_deref(), Some("local"));
    assert_eq!(report.sender_domain.as_deref(), Some(SENDER));
    assert!(
        !json.contains("magic-link") && !json.contains(&link),
        "no link in the report"
    );

    let other = store.inbox(ACCOUNT_B, Arc::new(NoMailApp));
    let report = ah_cli::credentials::email_login::check_with_inbox(
        &other,
        vec!["local".to_string()],
        requested_at,
        std::time::Duration::from_secs(1),
    )
    .await
    .expect("the check runs");
    assert!(!report.found, "B has no mail");
}
