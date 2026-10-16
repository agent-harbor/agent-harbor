// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// reason: this is an embedded test fixture; eprintln! is used to surface
// session-handling errors to the test harness's stderr when a session
// dies unexpectedly. Structured logging is not appropriate in a test
// fixture.
#![allow(clippy::disallowed_methods)]

//! Embedded fake-IMAP TCP listener for the Email-Channel M2 + M3 tests.
//!
//! ## M2 surface (LOGIN validation)
//!
//! Minimum IMAP4rev1 commands needed for the install handler's
//! credentials probe:
//!   - server greeting `* OK ready`
//!   - `<tag> LOGIN <user> <pass>` → `OK` for the expected pair,
//!     `NO` otherwise.
//!   - `<tag> LOGOUT` → `OK`.
//!
//! ## M3 surface (full poll loop + IDLE)
//!
//! The M3 `MailboxPollWorker` opens an IMAP connection and runs:
//!   - `<tag> CAPABILITY` — advertise IDLE.
//!   - `<tag> SELECT INBOX` — open the inbox.
//!   - `<tag> UID SEARCH UNSEEN` — list unread UIDs.
//!   - `<tag> UID FETCH <uid> BODY[]` — fetch the raw email body.
//!   - `<tag> UID STORE <uid> +FLAGS (\Seen)` — mark seen.
//!   - `<tag> IDLE` — long-poll for new messages.
//!     The connection waits on a notification; when the test injects a
//!     message via [`FakeImapState::inject_message`] the listener emits
//!     a `* N EXISTS` untagged response and the client sends `DONE` to
//!     end the IDLE cycle.
//!
//! All commands above are implemented; the listener keeps a shared
//! [`FakeImapState`] so multiple connections see the same inbox.
//!
//! The IDLE notification path is intentionally simple: we keep an
//! mpsc receiver per connected client; injections broadcast on it.
//!
//! ## Per-connection command log (Inbound Email M8)
//!
//! Every connection appends a [`FakeImapSessionLog`] to the shared state: how
//! many login commands (`LOGIN` or `AUTHENTICATE`) it received and which UIDs
//! it fetched and marked `\Seen`. Tests read it back with
//! [`FakeImapState::sessions`] to assert how many logins a client spends per
//! poll and on which connection it marked each message.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// Per-message state held by the fake server.
#[derive(Debug, Clone)]
struct FakeMessage {
    uid: u32,
    raw: Vec<u8>,
    seen: bool,
}

/// What one connection to a [`FakeImapServer`] did, in arrival order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FakeImapSessionLog {
    /// `LOGIN` and `AUTHENTICATE` commands received, successful or not.
    pub logins: usize,
    /// UIDs requested by `UID FETCH`.
    pub fetched: Vec<u32>,
    /// UIDs flagged `\Seen` by `UID STORE`.
    pub stored_seen: Vec<u32>,
}

/// Shared state across all connections to a [`FakeImapServer`].
#[derive(Debug, Default)]
pub struct FakeImapStateInner {
    messages: Vec<FakeMessage>,
    next_uid: u32,
    /// One entry per accepted connection, indexed by connection order.
    sessions: Vec<FakeImapSessionLog>,
}

/// External handle the test uses to inject messages and read inbox
/// state.  The inner mutex protects against concurrent access from the
/// IMAP listener tasks and the test's injection calls.
#[derive(Debug, Clone)]
pub struct FakeImapState {
    inner: Arc<Mutex<FakeImapStateInner>>,
    /// Broadcast notifier — every IDLE waiter awaits on this.
    notify: Arc<Notify>,
}

impl Default for FakeImapState {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeImapState {
    /// Construct an empty inbox.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeImapStateInner {
                messages: Vec::new(),
                next_uid: 1,
                sessions: Vec::new(),
            })),
            notify: Arc::new(Notify::new()),
        }
    }

    /// Inject an RFC 5322 message.  The next UID SEARCH UNSEEN call
    /// (or the next pending IDLE wake-up) will include this message.
    pub fn inject_message(&self, raw: &[u8]) -> u32 {
        let mut guard = self.inner.lock().expect("fake imap state mutex");
        let uid = guard.next_uid;
        guard.next_uid += 1;
        guard.messages.push(FakeMessage {
            uid,
            raw: raw.to_vec(),
            seen: false,
        });
        let exists = guard.messages.len();
        drop(guard);
        // Wake every IDLE waiter so they emit `* <n> EXISTS`.
        self.notify.notify_waiters();
        let _ = exists;
        uid
    }

    /// Snapshot of the inbox size.  Used by the matrix tests to assert
    /// the dispatcher saw everything.
    pub fn message_count(&self) -> usize {
        self.inner.lock().expect("fake imap state mutex").messages.len()
    }

    /// Return the UIDs of all unseen messages.
    fn list_unseen(&self) -> Vec<u32> {
        self.inner
            .lock()
            .expect("fake imap state mutex")
            .messages
            .iter()
            .filter(|m| !m.seen)
            .map(|m| m.uid)
            .collect()
    }

    /// Total `EXISTS` count (matches the IMAP `<n> EXISTS` semantics —
    /// regardless of \Seen state).
    fn exists_count(&self) -> usize {
        self.inner.lock().expect("fake imap state mutex").messages.len()
    }

    /// Test-only accessor: list every unseen UID.  Used by tests that
    /// implement a synthetic [`EmailApiClient`] backed by this state.
    pub fn test_only_list_unseen(&self) -> Vec<u32> {
        self.list_unseen()
    }

    /// Test-only accessor: raw bytes for the given UID.
    pub fn test_only_raw_by_uid(&self, uid: u32) -> Option<Vec<u8>> {
        self.raw_by_uid(uid)
    }

    /// Test-only accessor: mark a UID seen.
    pub fn test_only_mark_seen(&self, uid: u32) {
        self.mark_seen(uid)
    }

    /// Snapshot of every connection's command log, in connection order.
    pub fn sessions(&self) -> Vec<FakeImapSessionLog> {
        self.inner.lock().expect("fake imap state mutex").sessions.clone()
    }

    /// Register a new connection; returns its index into the session log.
    fn begin_session(&self) -> usize {
        let mut guard = self.inner.lock().expect("fake imap state mutex");
        guard.sessions.push(FakeImapSessionLog::default());
        guard.sessions.len() - 1
    }

    /// Update connection `index`'s command log.
    fn log_session(&self, index: usize, update: impl FnOnce(&mut FakeImapSessionLog)) {
        let mut guard = self.inner.lock().expect("fake imap state mutex");
        if let Some(log) = guard.sessions.get_mut(index) {
            update(log);
        }
    }

    /// Look up a message by UID and return its raw bytes.
    fn raw_by_uid(&self, uid: u32) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .expect("fake imap state mutex")
            .messages
            .iter()
            .find(|m| m.uid == uid)
            .map(|m| m.raw.clone())
    }

    /// Mark a UID seen.
    fn mark_seen(&self, uid: u32) {
        let mut guard = self.inner.lock().expect("fake imap state mutex");
        if let Some(m) = guard.messages.iter_mut().find(|m| m.uid == uid) {
            m.seen = true;
        }
    }
}

/// Fake IMAP server that accepts a single fixed `(username, password)`
/// pair and serves the full M3 poll surface (CAPABILITY, SELECT,
/// UID SEARCH UNSEEN, UID FETCH BODY[], UID STORE +FLAGS Seen, IDLE).
pub struct FakeImapServer {
    /// Address the server is listening on (`127.0.0.1:<port>`).
    pub addr: String,
    /// Port portion of `addr` for convenience.
    pub port: u16,
    /// Shared inbox state — clone-shared with the connections.  The
    /// test uses [`FakeImapState::inject_message`] to seed messages.
    pub state: FakeImapState,
    handle: Option<JoinHandle<()>>,
}

impl FakeImapServer {
    /// Start the listener on a random port and return immediately.
    pub async fn start(username: &str, password: &str) -> Self {
        let state = FakeImapState::new();
        Self::start_with_state(username, password, state).await
    }

    /// Start the listener with an externally-owned [`FakeImapState`].
    /// The state is `Clone`d into each connection task so concurrent
    /// reads/writes share the same mutex.
    pub async fn start_with_state(username: &str, password: &str, state: FakeImapState) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fake IMAP listener");
        let local = listener.local_addr().expect("local_addr");
        let port = local.port();
        let addr = format!("127.0.0.1:{port}");
        let creds = Arc::new((username.to_string(), password.to_string()));
        let state_for_loop = state.clone();

        let handle = tokio::spawn(async move {
            loop {
                let (socket, _peer) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let creds = creds.clone();
                let state = state_for_loop.clone();
                tokio::spawn(async move {
                    if let Err(err) = serve_session(socket, creds, state).await {
                        eprintln!("fake-imap session error: {err}");
                    }
                });
            }
        });

        Self {
            addr,
            port,
            state,
            handle: Some(handle),
        }
    }
}

impl Drop for FakeImapServer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

async fn serve_session(
    socket: tokio::net::TcpStream,
    expected: Arc<(String, String)>,
    state: FakeImapState,
) -> std::io::Result<()> {
    let (read_half, mut write_half) = socket.into_split();
    let mut reader = BufReader::new(read_half);

    // Per-session SELECT/INBOX state.
    let mut inbox_selected = false;
    let session_index = state.begin_session();
    // Subscription map (tag -> state) for SELECT response.
    let _ = HashMap::<String, ()>::new();

    // Server greeting per RFC 9051 §7.1.1.
    write_half
        .write_all(b"* OK [CAPABILITY IMAP4rev1 IDLE LOGIN] ah-fake-imap ready\r\n")
        .await?;

    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            return Ok(());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        // Lines have the shape `<tag> <command> [args...]`.
        let mut parts = trimmed.splitn(3, ' ');
        let tag = parts.next().unwrap_or("").to_string();
        let command_raw = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").to_string();
        let command = command_raw.to_ascii_uppercase();
        if command == "LOGIN" || command == "AUTHENTICATE" {
            state.log_session(session_index, |log| log.logins += 1);
        }
        match command.as_str() {
            "CAPABILITY" => {
                write_half.write_all(b"* CAPABILITY IMAP4rev1 IDLE LOGIN\r\n").await?;
                let reply = format!("{tag} OK CAPABILITY completed\r\n");
                write_half.write_all(reply.as_bytes()).await?;
            }
            "LOGIN" => {
                let mut args = rest.split_whitespace();
                let user_raw = args.next().unwrap_or("").to_string();
                let pass_raw = args.next().unwrap_or("").to_string();
                let user = strip_quotes(&user_raw);
                let pass = strip_quotes(&pass_raw);
                if user == expected.0 && pass == expected.1 {
                    let reply = format!("{tag} OK LOGIN completed\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                } else {
                    let reply = format!("{tag} NO LOGIN failed: invalid credentials\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                }
            }
            "LOGOUT" => {
                write_half.write_all(b"* BYE ah-fake-imap signing off\r\n").await?;
                let reply = format!("{tag} OK LOGOUT completed\r\n");
                write_half.write_all(reply.as_bytes()).await?;
                return Ok(());
            }
            "NOOP" => {
                let reply = format!("{tag} OK NOOP completed\r\n");
                write_half.write_all(reply.as_bytes()).await?;
            }
            "SELECT" => {
                // Args: `INBOX`.  Reply with required SELECT untagged
                // responses + tagged OK.
                let exists = state.exists_count();
                let resp = format!(
                    "* {exists} EXISTS\r\n\
                     * 0 RECENT\r\n\
                     * OK [UIDVALIDITY 1] UIDs valid\r\n\
                     * OK [UIDNEXT {}] Predicted next UID\r\n\
                     * FLAGS (\\Seen \\Deleted)\r\n\
                     {tag} OK [READ-WRITE] SELECT completed\r\n",
                    exists + 1
                );
                write_half.write_all(resp.as_bytes()).await?;
                inbox_selected = true;
            }
            "UID" => {
                // Args are the UID subcommand + args.  Forms we handle:
                //   UID SEARCH UNSEEN
                //   UID FETCH <uid> BODY[]
                //   UID STORE <uid> +FLAGS (\Seen)
                if !inbox_selected {
                    let reply = format!("{tag} BAD No mailbox selected\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                    continue;
                }
                let upper = rest.to_ascii_uppercase();
                if upper.starts_with("SEARCH") {
                    // `SEARCH UNSEEN`.  Reply with the unseen UID list.
                    let uids = state.list_unseen();
                    let uid_list = uids.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(" ");
                    let untagged = format!("* SEARCH {uid_list}\r\n");
                    write_half.write_all(untagged.as_bytes()).await?;
                    let reply = format!("{tag} OK UID SEARCH completed\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                } else if upper.starts_with("FETCH") {
                    // `FETCH <uid> BODY[]`.
                    let mut args = rest.split_whitespace();
                    let _kw = args.next(); // "FETCH"
                    let uid_str = args.next().unwrap_or("");
                    let uid: u32 = uid_str.parse().unwrap_or(0);
                    state.log_session(session_index, |log| log.fetched.push(uid));
                    if let Some(raw) = state.raw_by_uid(uid) {
                        let header = format!("* 1 FETCH (UID {uid} BODY[] {{{}}}\r\n", raw.len());
                        write_half.write_all(header.as_bytes()).await?;
                        write_half.write_all(&raw).await?;
                        // Close the FETCH response and emit OK.
                        write_half.write_all(b")\r\n").await?;
                        let reply = format!("{tag} OK UID FETCH completed\r\n");
                        write_half.write_all(reply.as_bytes()).await?;
                    } else {
                        // No matching UID — just emit OK with empty list.
                        let reply = format!("{tag} OK UID FETCH completed\r\n");
                        write_half.write_all(reply.as_bytes()).await?;
                    }
                } else if upper.starts_with("STORE") {
                    // `STORE <uid> +FLAGS (\Seen)`.
                    let mut args = rest.split_whitespace();
                    let _kw = args.next(); // "STORE"
                    let uid_str = args.next().unwrap_or("");
                    let uid: u32 = uid_str.parse().unwrap_or(0);
                    if upper.contains("\\SEEN") {
                        // Logged before the flag is set, so a test that
                        // waits for the message to turn seen also finds the
                        // store in this connection's log.
                        state.log_session(session_index, |log| log.stored_seen.push(uid));
                        state.mark_seen(uid);
                    }
                    let reply = format!("{tag} OK UID STORE completed\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                } else {
                    let reply = format!("{tag} BAD unknown UID subcommand\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                }
            }
            "IDLE" => {
                if !inbox_selected {
                    let reply = format!("{tag} BAD No mailbox selected for IDLE\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                    continue;
                }
                // Send the continuation, then race the IDLE notify and
                // the `DONE` line from the client.  When the notify
                // fires we emit `* N EXISTS` and continue waiting (the
                // client may consume more notifications before sending
                // DONE).
                write_half.write_all(b"+ idling\r\n").await?;
                let notify = state.notify.clone();
                let state_inner = state.clone();

                // We'll switch to a manual line-read since we need to
                // race against the notify.  Take the BufReader's
                // internal stream out so we can read bytes manually.
                let mut buf = [0u8; 8];
                loop {
                    tokio::select! {
                        biased;
                        n = reader.read(&mut buf) => {
                            let n = n?;
                            if n == 0 {
                                return Ok(());
                            }
                            // Accumulate bytes until we see a complete
                            // `DONE\r\n`.  IMAP clients send exactly this
                            // token to end IDLE, so a tiny buffer + a
                            // case-insensitive contains check is enough.
                            let chunk = &buf[..n];
                            let s = String::from_utf8_lossy(chunk).to_ascii_uppercase();
                            if s.contains("DONE") {
                                let reply = format!("{tag} OK IDLE completed\r\n");
                                write_half.write_all(reply.as_bytes()).await?;
                                break;
                            }
                        }
                        _ = notify.notified() => {
                            // Send EXISTS for the new total count.
                            let exists = state_inner.exists_count();
                            let untagged = format!("* {exists} EXISTS\r\n");
                            write_half.write_all(untagged.as_bytes()).await?;
                        }
                    }
                }
            }
            other => {
                let reply = format!("{tag} BAD unknown command {other}\r\n");
                write_half.write_all(reply.as_bytes()).await?;
            }
        }
    }
}

fn strip_quotes(s: &str) -> &str {
    s.trim_start_matches('"').trim_end_matches('"')
}
