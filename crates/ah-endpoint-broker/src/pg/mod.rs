// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The PostgreSQL broker: a frontend/backend protocol v3 relay that sees
//! every statement before the server does.
//!
//! ## Startup
//!
//! The session connects with the URL it was given
//! (`postgres://127.0.0.1:<port>/<database>`) and its capability token as
//! the password (`PGPASSWORD=$AH_SESSION_TOKEN`). The broker answers
//! `SSLRequest` and `GSSENCRequest` with `N` (the hop is loopback), asks for
//! a cleartext password, and gives the token to the [`SessionGate`]. Only
//! then does it open its own upstream session ([`upstream::connect`]), with
//! the role and database of the endpoint's definition (the client's `user`
//! and `database` are ignored), and relay the server's parameter statuses.
//! A `CancelRequest` is not relayed: the broker hands out its own backend
//! key, so cancellation is not available through it.
//!
//! ## Statements
//!
//! Every `Query` and every `Parse` is classified ([`classify`]) and decided
//! ([`crate::policy::OperationPolicy`]) before anything of it is forwarded;
//! a `FunctionCall` (the fast-path interface, which calls a function by OID
//! and so cannot be classified) and every `COPY` sub-protocol message are
//! refused. A refused message is replaced by a `Sync` to the upstream, and
//! the broker's `ErrorResponse` is emitted when the `ReadyForQuery` that
//! answers that `Sync` comes back, so the refusal reaches the client exactly
//! where the server's own error would have, after the responses to
//! everything the client sent before it. In the extended protocol the broker
//! then discards the client's messages up to its `Sync`, as the server does
//! after an error.
//!
//! ## Results
//!
//! Every `DataRow` is charged to the session's ledger before it is read; a
//! row that does not fit ends the connection with a `FATAL` error, so the
//! session receives at most its budget. After each exchange the rows and
//! bytes it returned are recorded.

pub mod classify;
pub mod lexer;
pub mod scram;
pub mod upstream;
pub mod wire;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ah_config_types::data_sources::EndpointSource;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::budget::EndpointLedger;
use crate::gate::{AuditEvent, AuditKind, GateRefusal, SessionGate};
use crate::policy::{OperationPolicy, Verdict};
use crate::secret::Secret;
use wire::{
    CANCEL_REQUEST, GSSENC_REQUEST, Message, PROTOCOL_V3, SSL_REQUEST, WireError, authentication,
    cstr, error_response, read_header, read_message, read_startup, ready_for_query, write_message,
};

/// The largest message a session may send (a query, or `Bind` parameters).
const MAX_CLIENT_MESSAGE: usize = 16 * 1024 * 1024;
/// The largest non-row message accepted from the upstream.
const MAX_UPSTREAM_MESSAGE: usize = 16 * 1024 * 1024;
/// The longest a client may take to start up and authenticate.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Everything one endpoint's PostgreSQL broker shares across connections.
pub(crate) struct PgBroker {
    pub endpoint: Arc<EndpointSource>,
    pub secret: Secret,
    pub gate: Arc<dyn SessionGate>,
    pub policy: Arc<OperationPolicy>,
    pub ledger: Arc<EndpointLedger>,
    /// Whether the endpoint has joined the session's governing set.
    pub joined: Arc<AtomicBool>,
    pub tls: Option<Arc<rustls::ClientConfig>>,
}

/// What the relay does at the next upstream `ReadyForQuery`.
enum Pending {
    /// Relay it.
    Normal,
    /// Emit this error first, and the `ReadyForQuery` too when `emit_ready`
    /// (a refused simple query); otherwise drop it (the client's own `Sync`
    /// gets the next one).
    Refused { error: Message, emit_ready: bool },
}

type PendingQueue = Arc<tokio::sync::Mutex<VecDeque<Pending>>>;

impl PgBroker {
    fn source(&self) -> &str {
        &self.endpoint.source
    }

    fn event(&self, kind: AuditKind, admitted: bool, reason: &'static str) -> AuditEvent {
        AuditEvent::new(kind, self.source(), "postgres", admitted, reason)
    }

    /// Serve one client connection to the end.
    pub(crate) async fn serve(self: Arc<Self>, client: TcpStream) {
        let _ = client.set_nodelay(true);
        let (mut client_read, mut client_write) = client.into_split();
        let started = tokio::time::timeout(
            STARTUP_TIMEOUT,
            self.start(&mut client_read, &mut client_write),
        )
        .await;
        let upstream = match started {
            Ok(Ok(Some(upstream))) => upstream,
            Ok(Ok(None)) => return,
            Ok(Err(error)) => {
                tracing::debug!(source = %self.source(), %error, "endpoint broker: a connection ended during startup");
                return;
            }
            Err(_) => {
                tracing::debug!(source = %self.source(), "endpoint broker: startup timed out");
                return;
            }
        };
        let (upstream_read, upstream_write) = tokio::io::split(upstream.io);
        let pending: PendingQueue = Arc::default();
        let forward = self.clone().forward_client(client_read, upstream_write, pending.clone());
        let relay = self.clone().relay_upstream(upstream_read, client_write, pending);
        tokio::select! {
            result = forward => if let Err(error) = result {
                tracing::debug!(source = %self.source(), %error, "endpoint broker: client side ended");
            },
            result = relay => if let Err(error) = result {
                tracing::debug!(source = %self.source(), %error, "endpoint broker: upstream side ended");
            },
        }
    }

    /// Startup and authentication; `Ok(None)` when the client went away or
    /// was refused (it has been told).
    async fn start<R, W>(
        &self,
        client_read: &mut R,
        client_write: &mut W,
    ) -> Result<Option<upstream::Upstream>, WireError>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let params = loop {
            let (code, body) = read_startup(client_read).await?;
            match code {
                SSL_REQUEST | GSSENC_REQUEST => {
                    client_write.write_all(b"N").await?;
                    client_write.flush().await?;
                }
                CANCEL_REQUEST => return Ok(None),
                PROTOCOL_V3 => break wire::parse_startup_params(&body)?,
                _ => {
                    write_message(
                        client_write,
                        &error_response(true, "0A000", "unsupported frontend protocol"),
                    )
                    .await?;
                    return Ok(None);
                }
            }
        };
        let refuse = |sqlstate: &str, message: &str| error_response(true, sqlstate, message);
        if params.iter().any(|(name, _)| name == "replication") {
            write_message(
                client_write,
                &refuse(
                    "28000",
                    "replication connections are not available through the broker",
                ),
            )
            .await?;
            return Ok(None);
        }
        if let Some((_, encoding)) = params.iter().find(|(name, _)| name == "client_encoding") {
            let normalized = encoding.to_ascii_lowercase().replace(['-', '_'], "");
            if !matches!(normalized.as_str(), "utf8" | "unicode") {
                write_message(
                    client_write,
                    &refuse("22023", "the broker accepts only client_encoding UTF8"),
                )
                .await?;
                return Ok(None);
            }
        }
        // The session authenticates with its capability token as password.
        write_message(client_write, &authentication(3, &[])).await?;
        let password = read_message(client_read, 16 * 1024).await?;
        if password.tag != b'p' {
            return Ok(None);
        }
        let token = cstr(&password.body).map(|(token, _)| token).unwrap_or(&[]);
        let token = std::str::from_utf8(token).unwrap_or("");
        if let Err(refusal) = self.gate.authenticate(token).await {
            let _ = self.gate.audit(&self.event(AuditKind::Connection, false, refusal.code)).await;
            write_message(client_write, &refuse("28000", &refusal.message)).await?;
            return Ok(None);
        }
        if let Err(refusal) =
            self.gate.audit(&self.event(AuditKind::Connection, true, "session-token")).await
        {
            write_message(
                client_write,
                &refuse(
                    "08004",
                    &format!("the connection could not be audited ({refusal})"),
                ),
            )
            .await?;
            return Ok(None);
        }
        let upstream = match upstream::connect(
            &self.endpoint,
            &self.secret,
            &params,
            self.tls.clone(),
        )
        .await
        {
            Ok(upstream) => upstream,
            Err(error) => {
                tracing::warn!(source = %self.source(), %error, "endpoint broker: the upstream session failed");
                write_message(client_write, &refuse("08001", &error.0)).await?;
                return Ok(None);
            }
        };
        let mut hello = authentication(0, &[]).encode();
        for parameter in &upstream.parameters {
            hello.extend_from_slice(&parameter.encode());
        }
        let mut key = [0u8; 8];
        let _ = getrandom::fill(&mut key);
        hello.extend_from_slice(&Message::new(b'K', key.to_vec()).encode());
        hello.extend_from_slice(&ready_for_query(b'I').encode());
        client_write.write_all(&hello).await?;
        client_write.flush().await?;
        Ok(Some(upstream))
    }

    /// Whether a `ParameterStatus` from the upstream reports a setting the
    /// broker relies on with another value: `standard_conforming_strings`
    /// or `client_encoding` (which the lexer assumes, [`classify`] rule 6),
    /// or, on a read-only endpoint, `default_transaction_read_only` (which
    /// servers since PostgreSQL 14 report). The classifier refuses every
    /// statement that changes them; this catches what it cannot see, such
    /// as a user-defined function that calls `set_config`.
    fn guard_violation(&self, message: &Message) -> Option<String> {
        let (name, value) = upstream::parameter_status(message)?;
        let expected = match name.as_str() {
            "standard_conforming_strings" => "on",
            "client_encoding" => "UTF8",
            "default_transaction_read_only" if self.endpoint.read_only => "on",
            _ => return None,
        };
        (!value.eq_ignore_ascii_case(expected)).then(|| format!("{name} = {value}"))
    }

    /// Decide one statement; `Err` carries the `ErrorResponse` to emit.
    async fn admit_sql(&self, sql: &[u8]) -> Result<(), Message> {
        let refusal = |sqlstate: &str, message: String| error_response(false, sqlstate, &message);
        let Ok(sql) = std::str::from_utf8(sql) else {
            let _ = self.gate.audit(&self.event(AuditKind::Operation, false, "unparsable")).await;
            return Err(refusal("22021", "the statement is not valid UTF-8".into()));
        };
        let classified = classify::classify(sql);
        let operation = &classified.operation;
        let verdict = if classified.empty {
            Verdict::Admit {
                reason: "empty",
                approval: None,
            }
        } else {
            self.policy.decide(operation, self.gate.as_ref()).await
        };
        let mut verdict = verdict;
        if verdict.is_admitted() && !classified.empty {
            if let Err(exhausted) = self.ledger.has_room(Instant::now()) {
                verdict = Verdict::Refuse {
                    reason: "budget-exhausted",
                    message: exhausted.message(),
                    approval: verdict.approval(),
                };
            }
        }
        if verdict.is_admitted() && !self.joined.load(Ordering::Acquire) {
            match self.gate.first_use().await {
                Ok(()) => self.joined.store(true, Ordering::Release),
                Err(GateRefusal { code, message }) => {
                    verdict = Verdict::Refuse {
                        reason: code,
                        message,
                        approval: verdict.approval(),
                    };
                }
            }
        }
        let mut event = self
            .event(
                AuditKind::Operation,
                verdict.is_admitted(),
                verdict.reason(),
            )
            .with_operation(&operation.shape, &operation.canonical);
        event.approval = verdict.approval().map(|outcome| outcome.as_str());
        let audited = self.gate.audit(&event).await;
        match verdict {
            Verdict::Admit { .. } => match audited {
                Ok(()) => Ok(()),
                Err(error) => Err(refusal(
                    "58000",
                    format!("the statement could not be audited, so it was not sent ({error})"),
                )),
            },
            Verdict::Refuse {
                reason, message, ..
            } => {
                let sqlstate = match reason {
                    "statement-may-write" | "read-write-transaction" => "25006",
                    "multiple-statements" | "unparsable" => "42601",
                    "budget-exhausted" => "53400",
                    _ => "42501",
                };
                Err(refusal(
                    sqlstate,
                    format!("Agent Harbor endpoint broker: {message}"),
                ))
            }
        }
    }

    /// The client-to-upstream half.
    async fn forward_client<R, W>(
        self: Arc<Self>,
        mut client: R,
        mut upstream: W,
        pending: PendingQueue,
    ) -> Result<(), WireError>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let sync = Message::new(b'S', Vec::new());
        // After a refused extended-protocol message, everything up to the
        // client's Sync is discarded, as the server would.
        let mut skipping = false;
        loop {
            let message = read_message(&mut client, MAX_CLIENT_MESSAGE).await?;
            match message.tag {
                b'Q' => {
                    let (sql, _) = cstr(&message.body)?;
                    match self.admit_sql(sql).await {
                        Ok(()) => {
                            pending.lock().await.push_back(Pending::Normal);
                            write_message(&mut upstream, &message).await?;
                        }
                        Err(error) => {
                            pending.lock().await.push_back(Pending::Refused {
                                error,
                                emit_ready: true,
                            });
                            write_message(&mut upstream, &sync).await?;
                        }
                    }
                }
                b'F' => {
                    // The fast-path interface calls a function by OID; the
                    // broker cannot tell which, so it never relays one.
                    let _ = self
                        .gate
                        .audit(&self.event(AuditKind::Operation, false, "function-call"))
                        .await;
                    pending.lock().await.push_back(Pending::Refused {
                        error: error_response(
                            false,
                            "42501",
                            "Agent Harbor endpoint broker: the fast-path function call interface \
                             is not available",
                        ),
                        emit_ready: true,
                    });
                    write_message(&mut upstream, &sync).await?;
                }
                b'P' if !skipping => {
                    let (_name, rest) = cstr(&message.body)?;
                    let (sql, _) = cstr(rest)?;
                    if let Err(error) = self.admit_sql(sql).await {
                        self.refuse_extended(&mut upstream, &pending, error).await?;
                        skipping = true;
                        continue;
                    }
                    write_message(&mut upstream, &message).await?;
                }
                b'E' if !skipping => {
                    // An Execute returns rows: refuse it once the budget is spent.
                    if let Err(exhausted) = self.ledger.has_room(Instant::now()) {
                        let _ = self
                            .gate
                            .audit(&self.event(AuditKind::Operation, false, "budget-exhausted"))
                            .await;
                        let error = error_response(
                            false,
                            "53400",
                            &format!("Agent Harbor endpoint broker: {}", exhausted.message()),
                        );
                        self.refuse_extended(&mut upstream, &pending, error).await?;
                        skipping = true;
                        continue;
                    }
                    write_message(&mut upstream, &message).await?;
                }
                b'B' | b'D' | b'C' | b'H' if !skipping => {
                    write_message(&mut upstream, &message).await?;
                }
                b'P' | b'E' | b'B' | b'D' | b'C' | b'H' => {}
                b'S' => {
                    skipping = false;
                    pending.lock().await.push_back(Pending::Normal);
                    write_message(&mut upstream, &message).await?;
                }
                b'X' => {
                    let _ = write_message(&mut upstream, &message).await;
                    return Ok(());
                }
                other => {
                    // `COPY` data (`d`, `c`, `f`) can only follow a COPY the
                    // broker never relays; anything else is a protocol error.
                    return Err(WireError::Protocol(format!(
                        "the client sent an unexpected {:?} message",
                        char::from(other)
                    )));
                }
            }
        }
    }

    async fn refuse_extended<W: AsyncWrite + Unpin>(
        &self,
        upstream: &mut W,
        pending: &PendingQueue,
        error: Message,
    ) -> Result<(), WireError> {
        pending.lock().await.push_back(Pending::Refused {
            error,
            emit_ready: false,
        });
        write_message(upstream, &Message::new(b'S', Vec::new())).await
    }

    /// The upstream-to-client half.
    async fn relay_upstream<R, W>(
        self: Arc<Self>,
        upstream: R,
        client: W,
        pending: PendingQueue,
    ) -> Result<(), WireError>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        // Rows are relayed in batches: a message is flushed to the client
        // only when nothing more from the upstream is already buffered, so a
        // large result does not cost a write per row and a response the
        // client is waiting for is never held back.
        let mut upstream = tokio::io::BufReader::with_capacity(64 * 1024, upstream);
        let mut client = tokio::io::BufWriter::with_capacity(64 * 1024, client);
        let mut rows: u64 = 0;
        let mut bytes: u64 = 0;
        loop {
            let (tag, len) = read_header(&mut upstream).await?;
            let wire_len = len as u64 + 5;
            match tag {
                _ if tag != b'D' && len > MAX_UPSTREAM_MESSAGE => {
                    return Err(WireError::Protocol("an oversized upstream message".into()));
                }
                // Charge a row before reading it: a row that does not fit is
                // never read, let alone relayed. An error, a notice or a
                // notification carries server text too (`SELECT
                // CAST(secret AS int)` returns the value in the error), so
                // its bytes count against the byte budget as well; else a
                // session could read without limit one error at a time.
                b'D' | b'E' | b'N' | b'A' => {
                    let row = u64::from(tag == b'D');
                    if let Err(exhausted) = self.ledger.try_charge(row, wire_len, Instant::now()) {
                        let mut event = self.event(AuditKind::Usage, false, "budget-exhausted");
                        event.rows = Some(rows);
                        event.bytes = Some(bytes);
                        let _ = self.gate.audit(&event).await;
                        let fatal = error_response(
                            true,
                            "53400",
                            &format!("Agent Harbor endpoint broker: {}", exhausted.message()),
                        );
                        let _ = write_message(&mut client, &fatal).await;
                        return Ok(());
                    }
                    rows += row;
                    bytes += wire_len;
                }
                b'G' | b'H' | b'W' => {
                    let fatal = error_response(
                        true,
                        "0A000",
                        "Agent Harbor endpoint broker: COPY is not available",
                    );
                    let _ = write_message(&mut client, &fatal).await;
                    return Err(WireError::Protocol("the upstream started COPY".into()));
                }
                _ => {}
            }
            let mut body = vec![0u8; len];
            upstream.read_exact(&mut body).await?;
            let message = Message::new(tag, body);
            if tag == b'S' {
                if let Some(changed) = self.guard_violation(&message) {
                    let fatal = error_response(
                        true,
                        "XX000",
                        &format!(
                            "Agent Harbor endpoint broker: the server reports {changed}, which \
                             the broker relies on; the connection is closed"
                        ),
                    );
                    let _ = write_message(&mut client, &fatal).await;
                    let _ = self
                        .gate
                        .audit(&self.event(AuditKind::Connection, false, "protected-setting"))
                        .await;
                    return Err(WireError::Protocol(format!(
                        "the upstream reports {changed}"
                    )));
                }
            }
            if tag == b'Z' {
                let next = pending.lock().await.pop_front();
                match next {
                    Some(Pending::Refused { error, emit_ready }) => {
                        let mut out = error.encode();
                        if emit_ready {
                            out.extend_from_slice(&message.encode());
                        }
                        client.write_all(&out).await?;
                        client.flush().await?;
                        continue;
                    }
                    Some(Pending::Normal) | None => {
                        if rows > 0 || bytes > 0 {
                            let mut event = self.event(AuditKind::Usage, true, "returned");
                            event.rows = Some(rows);
                            event.bytes = Some(bytes);
                            if let Err(error) = self.gate.audit(&event).await {
                                tracing::error!(source = %self.source(), %error, "endpoint broker: a usage record could not be written");
                            }
                            rows = 0;
                            bytes = 0;
                        }
                    }
                }
            }
            client.write_all(&message.encode()).await?;
            if upstream.buffer().is_empty() {
                client.flush().await?;
            }
        }
    }
}
