// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Passive recording of provider limit headers (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 1: passive recording in the proxy"; milestone AL2 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every provider response the proxy relays, successful or not, carries the
//! account's limit state in its headers at no extra request cost. A response
//! that refused the credential (401 or 403) is not recorded
//! ([`response_refuses_credential`]; AL-INVALID-FIX). An
//! [`AccountLimitRecorder`] reads them with the shared header table
//! ([`ah_account_limits::parse_limit_headers`]), attributes the windows to the
//! account the proxy injected for that request, and hands them to an
//! [`AccountLimitSink`]:
//!
//! * **(a) [`DaemonDatabaseSink`]**: a direct write to the daemon database
//!   the session binding names (`SessionAccountBinding::database`), the same
//!   database `SessionAccountLedger` writes;
//! * **(b) [`IngestBufferSink`]** (milestone AL15): a bounded in-memory
//!   buffer flushed to the daemon's
//!   `POST /api/v1/account-limits/observations:batch` on its token-only
//!   session listener. A capture wrapper that runs inside a sandbox, where
//!   the daemon database is hidden, records this way (milestone AL2c);
//! * **(c)** (milestone AL17): the same buffer flushed to the Agent Harbor
//!   server's `POST /api/v1/account-limits/observations:batch` by the remote
//!   proxy (`serve-remote`), with its service token and the
//!   `account-limits:write` scope ([`IngestBufferSink::with_poster`] over
//!   [`crate::remote::ServerClient`]); the server stores the observations
//!   under the device `proxy:<service token id>`.
//!
//! The parse runs on the response path (it is a few map lookups); the write
//! is spawned off it. A sink failure is logged at debug level and never
//! changes the proxied request's status, body or outcome. The spawned writes
//! are tracked, so that a process about to exit can wait for them, for a
//! bounded time, with [`AccountLimitRecorder::drain`] (milestone AL2b: the
//! last response of a short `raw-tls-mitm-launch` session is otherwise lost
//! when the process exits right after its agent).
//!
//! **Bodies** (milestone AL8). When an agent's own usage call passes through
//! the MITM proxy (Claude Code's `/api/oauth/usage`, Codex's
//! `/backend-api/wham/usage`, Gemini CLI's `retrieveUserQuota`), the response
//! body is decoded and parsed in memory with the shared body parsers
//! ([`ah_account_limits::parse_usage_body`]), and the derived windows are
//! recorded with `source = proxy_body`
//! ([`AccountLimitRecorder::record_usage_body`]). The body itself is never
//! stored, logged or handed to the sink. Codex's body also carries the
//! account's banked rate-limit resets (`rate_limit_reset_credits`, milestone
//! AL27), recorded as the banked-reset row with no request of its own: the
//! recorder only reads what the agent asked for. It adds no request header
//! either, so it never opts an account in to Codex's Luna Reserve
//! (`x-openai-codex-luna-reserve`, `MAS-INV22`): a header of that name is the
//! agent's own and passes unchanged.
//!
//! Only the header table's and the body parsers' numbers, statuses and window
//! names are recorded; no authorization header, cookie, identifier or body
//! text reaches the sink.
//!
//! **Breakage** (milestone AL22). A recorder given a
//! [`BreakageSubmitter`] ([`AccountLimitRecorder::with_breakage`], only on
//! the host, never inside a sandbox) reports a usage body that drifted
//! (`proxy_body`; an optional member that drifted alone, AL27, is reported
//! the same way while the body's other windows are recorded) and a header
//! value the table read and rejected
//! (`proxy_header`) as breakage events, built from the parsers' drift
//! detail (identifiers and type names, never a value) and only while the
//! submitter says reporting is on ([`crate::breakage_outbox`]).

use std::borrow::Cow;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_account_limits::breakage::Breakage;
use ah_account_limits::{
    CredentialShape, HeaderDrift, LimitSource, ObservedAccount, UsageBodyError, UsageEndpoint,
    WindowObservation, WindowValues, account_id, limit_provider_for, parse_limit_headers,
    read_limit_headers, read_usage_reading,
};
use ah_domain_types::{AgentSoftware, account_label};
use ah_local_db::{AccountLimitStore, Database, PoolConfig};
use anyhow::Context as _;
use futures::future::BoxFuture;
use tokio_util::task::TaskTracker;
use tracing::debug;

use crate::breakage_outbox::BreakageSubmitter;
use crate::rate_limit_wait::SessionAccountBinding;

/// Where the observations of a proxy session go (spec § Rank 1, "Sink").
pub trait AccountLimitSink: Send + Sync + fmt::Debug {
    /// Store `observations`, all made by this proxy's device. An error is
    /// only logged by the caller.
    fn record(&self, observations: Vec<WindowObservation>) -> BoxFuture<'_, anyhow::Result<()>>;

    /// The latest window rows of `account_id` in the store this sink writes,
    /// for the wait-out's cached reset fallback (milestone AL9). A sink with
    /// no readable store (a buffered flush to another process) has none.
    fn latest_windows<'a>(
        &'a self,
        account_id: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Vec<WindowValues>>> {
        let _ = account_id;
        Box::pin(async { Ok(Vec::new()) })
    }

    /// The sink's buffer counters, for the admin surface
    /// (`crate::remote::observability`). Only a buffering sink
    /// ([`IngestBufferSink`]) has them.
    fn ingest_snapshot(&self) -> Option<IngestSnapshot> {
        None
    }

    /// The proxy host recorded a binding in its store (milestone EWS10): a
    /// sink that uploads the host's bindings ([`IngestBufferSink::with_binding_store`])
    /// sends the new record now, even with no observation to send beside it.
    /// Every other sink has nothing to do.
    fn bindings_recorded(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// The counters of an [`IngestBufferSink`], or of the remote proxy's
/// limit-observation outbox (`crate::remote::limit_outbox`), at one instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct IngestSnapshot {
    /// Observations waiting for the receiver.
    pub buffered: usize,
    /// The most observations the buffer holds.
    pub capacity: usize,
    /// Observations dropped because the buffer was full: the sum of
    /// [`Self::dropped_plain`] and [`Self::dropped_transition`].
    pub dropped: u64,
    /// Observations the receiver refused for good.
    pub rejected: u64,
    /// Of `dropped`, the plain readings: ones a newer reading of the same
    /// window instance would have replaced (`reason="full_plain"`). Sink (b)'s
    /// buffer does not tell its readings apart and counts every drop here.
    pub dropped_plain: u64,
    /// Of `dropped`, the readings the loss detector needs: an instance's
    /// first, its newest before a reset change, a limited flip
    /// (`reason="full_transition"`, AL17 sink (c), "Bound and drops").
    pub dropped_transition: u64,
}

/// Sink (a): a direct write to the daemon database the session binding
/// names. The database is opened, and migrated, on the first write; a
/// failed open is retried on the next response.
#[derive(Debug)]
pub struct DaemonDatabaseSink {
    path: PathBuf,
    org_id: String,
    database: tokio::sync::OnceCell<Database>,
    /// Why the file is refused on a hub, asked once ([`Self::refused_on_hub`]).
    hub: std::sync::OnceLock<Option<String>>,
}

impl DaemonDatabaseSink {
    /// A sink writing to the SQLite daemon database at `path`, under
    /// organization `org_id`.
    pub fn new(path: PathBuf, org_id: String) -> Self {
        Self {
            path,
            org_id,
            database: tokio::sync::OnceCell::new(),
            hub: std::sync::OnceLock::new(),
        }
    }

    async fn database(&self) -> anyhow::Result<&Database> {
        self.database
            .get_or_try_init(|| async {
                Database::open_sqlite_path(&self.path, &PoolConfig::default())
                    .await
                    .with_context(|| {
                        format!(
                            "open the daemon database {} for account limits",
                            self.path.display()
                        )
                    })
            })
            .await
    }
}

impl DaemonDatabaseSink {
    /// Why this sink must not open its file: a hub whose state is in
    /// PostgreSQL, or a marker it cannot use (FHA-M4;
    /// `specs/Auto-Daemonization.md` § "Work that runs once per host"). The
    /// sink then records nothing and reads no cached windows, says so once per
    /// process, and never fails or delays the proxy's request. Asked once.
    fn refused_on_hub(&self) -> Option<&str> {
        self.hub
            .get_or_init(|| {
                let why = ah_notification_routing::queue_location::writer_hub_reason(
                    &self.path,
                    |name| std::env::var(name).ok(),
                )?;
                static SAID: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    tracing::warn!(
                        "account limits: the launch gave no daemon ingest, and {why}; this \
                         session's limit observations are not recorded and its cached windows \
                         not read, rather than written to {} (an open issue: \
                         issues/2026-12-04-on-a-postgresql-hub-the-proxys-direct-account-limit-sink-and-cached-windows-reach-no-store.org)",
                        self.path.display()
                    );
                }
                Some(why)
            })
            .as_deref()
    }
}

impl AccountLimitSink for DaemonDatabaseSink {
    fn record(&self, observations: Vec<WindowObservation>) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move {
            if self.refused_on_hub().is_some() {
                return Ok(());
            }
            let database = self.database().await?;
            let store = AccountLimitStore::new(database.pool());
            for observation in &observations {
                store
                    .record_observation(&self.org_id, observation, None, unix_now_ms())
                    .await
                    .with_context(|| {
                        format!(
                            "record the {} window of {}",
                            observation.values.window_kind, observation.values.account_id
                        )
                    })?;
            }
            Ok(())
        })
    }

    fn latest_windows<'a>(
        &'a self,
        account_id: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Vec<WindowValues>>> {
        Box::pin(async move {
            if self.refused_on_hub().is_some() {
                return Ok(Vec::new());
            }
            let database = self.database().await?;
            let rows = AccountLimitStore::new(database.pool())
                .latest_windows(&self.org_id, Some(account_id))
                .await
                .with_context(|| format!("read the limit windows of {account_id}"))?;
            Ok(rows.into_iter().map(|row| row.values).collect())
        })
    }
}

/// Sink (a) when a daemon answers (RA-M1b S3): the observations are posted to
/// the daemon ([`IngestBufferSink`], which the daemon commits and de-duplicates
/// per account and window), and the cached windows the proxy still reads
/// (`exhausted_window`, [`AccountLimitSink::latest_windows`]) come from the
/// daemon database through one read-only connection. The proxy then opens the
/// file for no write and runs no migration.
#[derive(Debug)]
pub struct DaemonIngestSink {
    ingest: IngestBufferSink,
    path: PathBuf,
    org_id: String,
    reader: tokio::sync::OnceCell<ah_local_db::AnyPool>,
}

impl DaemonIngestSink {
    /// Post through `ingest`; read the windows of the database at `path`.
    pub fn new(ingest: IngestBufferSink, path: PathBuf, org_id: String) -> Self {
        Self {
            ingest,
            path,
            org_id,
            reader: tokio::sync::OnceCell::new(),
        }
    }

    /// The read-only pool of one connection, opened on the first read; a
    /// failed open is retried on the next.
    async fn reader(&self) -> anyhow::Result<&ah_local_db::AnyPool> {
        self.reader
            .get_or_try_init(|| async {
                ah_local_db::connection::open_sqlite_read_only_with_max(&self.path, 1)
                    .await
                    .with_context(|| {
                        format!("open the daemon database {} read-only", self.path.display())
                    })
            })
            .await
    }
}

impl AccountLimitSink for DaemonIngestSink {
    fn record(&self, observations: Vec<WindowObservation>) -> BoxFuture<'_, anyhow::Result<()>> {
        self.ingest.record(observations)
    }

    fn latest_windows<'a>(
        &'a self,
        account_id: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Vec<WindowValues>>> {
        Box::pin(async move {
            let pool = self.reader().await?;
            let rows = AccountLimitStore::new(pool)
                .latest_windows(&self.org_id, Some(account_id))
                .await
                .with_context(|| format!("read the limit windows of {account_id}"))?;
            Ok(rows.into_iter().map(|row| row.values).collect())
        })
    }

    fn ingest_snapshot(&self) -> Option<IngestSnapshot> {
        self.ingest.ingest_snapshot()
    }

    fn bindings_recorded(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        self.ingest.bindings_recorded()
    }
}

/// The most observations [`IngestBufferSink`] holds while its receiver does
/// not take them. A session's proxy produces a few observations per
/// response, so this is minutes of traffic with the receiver down; beyond it
/// the oldest are dropped and counted.
pub const INGEST_BUFFER_CAPACITY: usize = 2_000;

/// How long one flush to the session listener may take. The listener is on
/// loopback (or the slirp host address); a flush that takes longer is
/// retried with the next response, and a process about to exit bounds its
/// wait separately ([`AccountLimitRecorder::drain`]).
const INGEST_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// How often one flush renumbers its buffer after a `409 local_seq_conflict`
/// before it gives up until the next flush: once is enough against a
/// receiver that answers as specified (every new number is above its own).
pub(crate) const MAX_RENUMBERS_PER_FLUSH: usize = 2;

/// How the receiver of an ingest batch answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestAnswer {
    /// Committed (or already stored): the acknowledgement.
    Acked(ah_rest_api_contract::AccountLimitObservationsAck),
    /// `409 local_seq_conflict`: the receiver stores other observations of
    /// this sender's device under the batch's numbers (the sender restarted
    /// its numbering); nothing was stored. The sender renumbers above
    /// `resume_after_seq` and posts again.
    SequenceTaken {
        /// The receiver's highest `local_seq` of the device.
        resume_after_seq: i64,
    },
    /// Any other HTTP status the receiver answered with.
    Status(u16),
}

/// Where an [`IngestBufferSink`] posts its batches: the daemon's session
/// listener (sink (b)) or the Agent Harbor server (sink (c),
/// [`crate::remote::ServerClient`]). An `Err` is a transport failure (the
/// receiver unreachable or slow), retried with the next flush.
pub trait IngestPoster: Send + Sync + fmt::Debug {
    /// Post `batch` to `POST /api/v1/account-limits/observations:batch`.
    fn post<'a>(
        &'a self,
        batch: &'a ah_rest_api_contract::AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>>;
}

/// Read an ingest answer: the acknowledgement of a success, the conflict
/// body of a `409`, otherwise the status.
pub async fn read_ingest_answer(response: reqwest::Response) -> anyhow::Result<IngestAnswer> {
    let status = response.status();
    if status.is_success() {
        let ack: ah_rest_api_contract::AccountLimitObservationsAck =
            response.json().await.context("read the ingest acknowledgement")?;
        return Ok(IngestAnswer::Acked(ack));
    }
    if status == reqwest::StatusCode::CONFLICT {
        // Only the specified body asks for renumbering; any other 409 is a
        // refusal like the rest.
        if let Ok(conflict) =
            response.json::<ah_rest_api_contract::AccountLimitObservationsConflict>().await
        {
            if conflict.reason == ah_rest_api_contract::ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT {
                return Ok(IngestAnswer::SequenceTaken {
                    resume_after_seq: conflict.resume_after_seq,
                });
            }
        }
    }
    Ok(IngestAnswer::Status(status.as_u16()))
}

/// Sink (b)'s receiver: the daemon's session listener, authenticated with
/// the session's limit-ingest token. The token is never logged, and `Debug`
/// does not render it.
struct SessionListenerPoster {
    endpoint: String,
    token: String,
    client: reqwest::Client,
}

impl fmt::Debug for SessionListenerPoster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionListenerPoster")
            .field("endpoint", &self.endpoint)
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl IngestPoster for SessionListenerPoster {
    fn post<'a>(
        &'a self,
        batch: &'a ah_rest_api_contract::AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
        Box::pin(async move {
            let response = self
                .client
                .post(&self.endpoint)
                .header(
                    reqwest::header::AUTHORIZATION,
                    format!("AhSessionToken {}", self.token),
                )
                .json(batch)
                .send()
                .await
                // reqwest's error names the URL, never the header.
                .context("post limit observations to the session listener")?;
            read_ingest_answer(response).await
        })
    }
}

/// Sinks (b) and (c): a bounded buffer of this proxy's observations, flushed
/// to an ingest route (`specs/Account-Limits-Dashboard.md` § "Rank 1:
/// passive recording in the proxy", "Sink"; milestones AL15, AL2c and AL17):
/// the daemon's session listener with the session's token
/// ([`IngestBufferSink::new`]), or the Agent Harbor server with the remote
/// proxy's service token ([`IngestBufferSink::with_poster`] over
/// [`crate::remote::ServerClient`]).
///
/// [`AccountLimitSink::record`] appends to the buffer, numbering each
/// observation with this sink's own `local_seq`, then flushes everything
/// buffered in batches of at most 500, in order. The receiver acknowledges a
/// batch only after committing it, with the batch's last `local_seq`; only
/// then are those observations dropped from the buffer. A failed flush keeps
/// them for the next record. When the buffer is full the oldest observations
/// are dropped, and counted ([`IngestBufferSink::dropped`]).
///
/// The daemon takes the device from the session token and numbers the
/// observations in its own device's sequence, so for sink (b) these numbers
/// only drive the acknowledgements. The server keeps the numbers of a
/// service token's device (`proxy:<token id>`), which this sink restarts at 1
/// whenever its process starts; the server then answers
/// `409 local_seq_conflict` with its highest number, and the sink moves every
/// buffered observation above it, by one offset so their order is kept, and
/// numbers later ones after them (milestone AL17, the gap the AL16 review
/// recorded).
pub struct IngestBufferSink {
    poster: Arc<dyn IngestPoster>,
    capacity: usize,
    buffer: std::sync::Mutex<IngestBuffer>,
    /// One flush at a time, so batches reach the receiver in `local_seq`
    /// order.
    flushing: tokio::sync::Mutex<()>,
    dropped: std::sync::atomic::AtomicU64,
    /// Observations the receiver refused for good ([`Self::rejected`]).
    rejected: std::sync::atomic::AtomicU64,
    /// The proxy host's binding records still to upload (sink (c) only).
    bindings: Option<BindingOutbox>,
}

/// The binding records of the proxy host's store that the hub has not
/// acknowledged (milestone EWS10; `specs/Account-Limits-Dashboard.md` § "Push:
/// every collection point to the hub", "Bindings (EWS10 …)": "The proxy host
/// sends the records it wrote since the hub last acknowledged them").
///
/// The store file holds one record per account, the latest
/// (`ah_credentials::account_bindings::record_account_binding` replaces it),
/// so at most one per account is ever pending, and it is the newest. A record
/// is pending while its `at_ms` is later than the newest the hub acknowledged
/// for its account. The acknowledged times are kept in memory only: a
/// restarted proxy host sends every record of its store once more, which the
/// hub's newest-wins rule (an equal `at_ms` changes nothing) makes a no-op,
/// and persisting them would only save that one resend per account.
///
/// The file is read again only after [`AccountLimitSink::bindings_recorded`]
/// says it changed (and on the first flush), not on every flush: the sink
/// flushes on every response that carries limit headers, and only this
/// process writes the file.
#[derive(Debug)]
pub(crate) struct BindingOutbox {
    credentials_dir: PathBuf,
    state: std::sync::Mutex<BindingOutboxState>,
}

#[derive(Debug, Default)]
struct BindingOutboxState {
    /// Read the store file again before choosing what to send.
    stale: bool,
    /// The store file's records as last read, by account id.
    records: std::collections::BTreeMap<String, ah_account_limits::LatestBinding>,
    /// The newest `at_ms` the hub acknowledged (or refused for good) per
    /// account.
    acknowledged: std::collections::HashMap<String, i64>,
}

impl BindingOutbox {
    pub(crate) fn new(credentials_dir: PathBuf) -> Self {
        Self {
            credentials_dir,
            state: std::sync::Mutex::new(BindingOutboxState {
                stale: true,
                ..BindingOutboxState::default()
            }),
        }
    }

    fn lock(&self) -> anyhow::Result<std::sync::MutexGuard<'_, BindingOutboxState>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("the account bindings outbox is poisoned"))
    }

    /// The store file changed: read it before the next batch.
    pub(crate) fn mark_stale(&self) -> anyhow::Result<()> {
        self.lock()?.stale = true;
        Ok(())
    }

    /// At most `limit` pending records, one per account, in account order,
    /// leaving out the accounts of `sent` (those this flush already sent).
    pub(crate) fn pending(
        &self,
        limit: usize,
        sent: &std::collections::HashSet<String>,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::AccountBindingUpload>> {
        let mut state = self.lock()?;
        if state.stale {
            state.stale = false;
            // A missing, unparsable or foreign file has no records
            // (`read_account_bindings`); the writer replaces it atomically, so
            // a read never sees half a write.
            state.records =
                ah_credentials::account_bindings::read_account_bindings(&self.credentials_dir)
                    .map(|file| file.accounts)
                    .unwrap_or_default();
        }
        Ok(state
            .records
            .iter()
            .filter(|(account_id, record)| {
                !sent.contains(*account_id)
                    && state.acknowledged.get(*account_id).is_none_or(|acked| record.at_ms > *acked)
            })
            .take(limit)
            .map(
                |(account_id, record)| ah_rest_api_contract::AccountBindingUpload {
                    account_id: account_id.clone(),
                    reason: record.reason.clone(),
                    reset_ordering_decided: record.reset_ordering_decided,
                    at_ms: record.at_ms,
                },
            )
            .collect())
    }

    /// Never send `sent` again: the hub stored them, or refused them for good.
    pub(crate) fn settle(
        &self,
        sent: &[ah_rest_api_contract::AccountBindingUpload],
    ) -> anyhow::Result<()> {
        let mut state = self.lock()?;
        for upload in sent {
            let acked = state.acknowledged.entry(upload.account_id.clone()).or_insert(upload.at_ms);
            *acked = (*acked).max(upload.at_ms);
        }
        Ok(())
    }
}

#[derive(Default)]
struct IngestBuffer {
    entries: std::collections::VecDeque<(i64, WindowObservation)>,
    next_seq: i64,
}

impl fmt::Debug for IngestBufferSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestBufferSink")
            .field("poster", &self.poster)
            .field("capacity", &self.capacity)
            .field("dropped", &self.dropped())
            .field("rejected", &self.rejected())
            .finish_non_exhaustive()
    }
}

impl IngestBufferSink {
    /// A sink posting to the session listener `session_url` (its `…/api/v1`
    /// base, as the daemon hands it out) with the session token `token`,
    /// buffering at most `capacity` observations.
    pub fn new(session_url: &str, token: String, capacity: usize) -> anyhow::Result<Self> {
        let base = reqwest::Url::parse(session_url.trim())
            .with_context(|| "the session listener URL does not parse".to_string())?;
        if !matches!(base.scheme(), "http" | "https") {
            anyhow::bail!("the session listener URL is not HTTP");
        }
        if token.trim().is_empty() {
            anyhow::bail!("the session token is empty");
        }
        let endpoint = format!(
            "{}{}",
            base.as_str().trim_end_matches('/'),
            ah_rest_api_contract::ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH
        );
        // The listener is a local daemon port: never route it through a proxy
        // the agent's environment names.
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(INGEST_FLUSH_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("build the ingest client")?;
        Ok(Self::with_poster(
            Arc::new(SessionListenerPoster {
                endpoint,
                token: token.trim().to_string(),
                client,
            }),
            capacity,
        ))
    }

    /// A sink posting through `poster`, buffering at most `capacity`
    /// observations.
    pub fn with_poster(poster: Arc<dyn IngestPoster>, capacity: usize) -> Self {
        Self {
            poster,
            capacity: capacity.max(1),
            buffer: std::sync::Mutex::new(IngestBuffer {
                entries: std::collections::VecDeque::new(),
                next_seq: 1,
            }),
            flushing: tokio::sync::Mutex::new(()),
            dropped: std::sync::atomic::AtomicU64::new(0),
            rejected: std::sync::atomic::AtomicU64::new(0),
            bindings: None,
        }
    }

    /// Also upload the proxy host's binding records, kept in the store
    /// `credentials_dir` (`ah_credentials::account_bindings`), with the
    /// batches (milestone EWS10, [`BindingOutbox`]). Only the remote proxy's
    /// sink (c) does: the hub refuses bindings from any other sender.
    pub fn with_binding_store(mut self, credentials_dir: PathBuf) -> Self {
        self.bindings = Some(BindingOutbox::new(credentials_dir));
        self
    }

    /// How many observations the buffer dropped because it was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many observations the receiver refused for good (a `4xx` other
    /// than `408` and `429`, and a `409` that is not a `local_seq` conflict)
    /// and the buffer therefore dropped.
    pub fn rejected(&self) -> u64 {
        self.rejected.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The buffer's counters now ([`IngestSnapshot`]).
    pub fn snapshot(&self) -> IngestSnapshot {
        IngestSnapshot {
            buffered: self.pending(),
            capacity: self.capacity,
            dropped: self.dropped(),
            rejected: self.rejected(),
            // Sink (b) does not classify its readings (LSM8-D14).
            dropped_plain: self.dropped(),
            dropped_transition: 0,
        }
    }

    /// How many observations wait for the receiver.
    pub fn pending(&self) -> usize {
        self.buffer.lock().map(|buffer| buffer.entries.len()).unwrap_or(0)
    }

    /// The `local_seq` of the oldest buffered observation and the next one
    /// this sink numbers (for tests and diagnostics).
    pub fn sequence(&self) -> (Option<i64>, i64) {
        self.buffer
            .lock()
            .map(|buffer| (buffer.entries.front().map(|(seq, _)| *seq), buffer.next_seq))
            .unwrap_or((None, 0))
    }

    fn lock_buffer(&self) -> anyhow::Result<std::sync::MutexGuard<'_, IngestBuffer>> {
        self.buffer
            .lock()
            .map_err(|_| anyhow::anyhow!("the account limits ingest buffer is poisoned"))
    }

    /// Append `observations`, dropping (and counting) the oldest beyond the
    /// capacity.
    fn push(&self, observations: Vec<WindowObservation>) -> anyhow::Result<()> {
        let mut buffer = self.lock_buffer()?;
        for observation in observations {
            let seq = buffer.next_seq;
            buffer.next_seq += 1;
            buffer.entries.push_back((seq, observation));
        }
        let mut dropped = 0u64;
        while buffer.entries.len() > self.capacity {
            buffer.entries.pop_front();
            dropped += 1;
        }
        drop(buffer);
        if dropped > 0 {
            let total = self
                .dropped
                .fetch_add(dropped, std::sync::atomic::Ordering::Relaxed)
                .saturating_add(dropped);
            debug!(
                dropped,
                total,
                capacity = self.capacity,
                "account limits: the ingest buffer is full; dropped the oldest observations"
            );
        }
        Ok(())
    }

    /// Move every buffered observation, and the next number, above
    /// `resume_after_seq` by one offset, so their order is kept and no two
    /// share a number. Returns how many moved.
    fn renumber_above(&self, resume_after_seq: i64) -> anyhow::Result<usize> {
        let mut buffer = self.lock_buffer()?;
        let Some(first) = buffer.entries.front().map(|(seq, _)| *seq) else {
            return Ok(0);
        };
        let offset = resume_after_seq.saturating_add(1).saturating_sub(first);
        if offset <= 0 {
            return Ok(0);
        }
        for (seq, _) in buffer.entries.iter_mut() {
            *seq = seq.saturating_add(offset);
        }
        buffer.next_seq = buffer.next_seq.saturating_add(offset);
        Ok(buffer.entries.len())
    }

    /// Post everything buffered, oldest first, in batches of at most 500.
    /// Stops at the first failure that may pass (the receiver unreachable or
    /// slow, a `5xx`, `408` or `429`), keeping the rest for the next flush. A
    /// `409 local_seq_conflict` renumbers the buffer above the receiver's
    /// sequence and posts again. A batch the receiver refuses for good (any
    /// other `4xx`: a malformed observation, an account the token may not
    /// write, a token whose launch has ended or that lacks the
    /// `account-limits:write` scope) is dropped and counted
    /// ([`Self::rejected`]), and the flush goes on: retried, it would be
    /// refused again, and at the head of the buffer it would hold back every
    /// later observation until the buffer overflowed. The refusal is still
    /// returned, after the rest is flushed, so the recorder logs it.
    ///
    /// With a binding store ([`Self::with_binding_store`], milestone EWS10)
    /// each batch also carries up to 500 of the host's unacknowledged binding
    /// records, and a batch goes with bindings alone when no observation is
    /// buffered. They are settled when the acknowledgement names `bindings`,
    /// or when the batch is refused for good (retried, it would be refused
    /// again and hold back the observations beside it). An acknowledgement
    /// that does not name them (a hub older than EWS10) keeps them for the
    /// next flush. One flush sends each account's record at most once, so a
    /// flush always ends: a record written meanwhile waits for the next one,
    /// which [`AccountLimitSink::bindings_recorded`] starts.
    pub async fn flush(&self) -> anyhow::Result<()> {
        let _flushing = self.flushing.lock().await;
        let mut refusal: Option<anyhow::Error> = None;
        let mut renumbered = 0;
        // The accounts whose bindings this flush has had an answer for.
        let mut bindings_sent = std::collections::HashSet::new();
        loop {
            let batch: Vec<(i64, WindowObservation)> = {
                let buffer = self.lock_buffer()?;
                buffer
                    .entries
                    .iter()
                    .take(ah_rest_api_contract::ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH)
                    .cloned()
                    .collect()
            };
            let bindings = match &self.bindings {
                Some(outbox) => outbox.pending(
                    ah_rest_api_contract::ACCOUNT_LIMIT_BINDINGS_MAX_BATCH,
                    &bindings_sent,
                )?,
                None => Vec::new(),
            };
            let last_seq = batch.last().map(|(seq, _)| *seq);
            if last_seq.is_none() && bindings.is_empty() {
                return refusal.map_or(Ok(()), Err);
            }
            let body = ah_rest_api_contract::AccountLimitObservationsBatch {
                sent_at_ms: unix_now_ms(),
                observations: batch
                    .iter()
                    .map(|(seq, observation)| observation_upload(*seq, observation))
                    .collect(),
                // These sinks keep no latest rows, so they refresh none (AL16).
                refreshed: Vec::new(),
                // A proxy reports windows only (milestone AL39): the hub refuses
                // a proxy's batch carrying facts, a roster or a device status.
                facts: Vec::new(),
                roster: None,
                device_status: None,
                // The proxy host's latest binding per account that the hub
                // has not acknowledged (milestone EWS10); empty for sink (b).
                bindings,
            };
            match self.poster.post(&body).await? {
                IngestAnswer::Acked(ack) => {
                    if let Some(last_seq) = last_seq {
                        if ack.acked_through_seq < last_seq {
                            anyhow::bail!(
                                "the receiver acknowledged {} of a batch through {last_seq}",
                                ack.acked_through_seq
                            );
                        }
                        self.remove_through(ack.acked_through_seq)?;
                    }
                    bindings_sent.extend(body.bindings.iter().map(|b| b.account_id.clone()));
                    if let Some(outbox) =
                        self.bindings.as_ref().filter(|_| !body.bindings.is_empty())
                    {
                        if ack
                            .accepted
                            .iter()
                            .any(|member| member == ah_rest_api_contract::batch_member::BINDINGS)
                        {
                            outbox.settle(&body.bindings)?;
                        } else {
                            debug!(
                                bindings = body.bindings.len(),
                                "account limits: the receiver did not acknowledge the bindings \
                                 (a hub older than EWS10); kept for the next flush"
                            );
                        }
                    }
                }
                IngestAnswer::SequenceTaken { resume_after_seq }
                    if renumbered < MAX_RENUMBERS_PER_FLUSH =>
                {
                    renumbered += 1;
                    let moved = self.renumber_above(resume_after_seq)?;
                    debug!(
                        resume_after_seq,
                        moved,
                        "account limits: the receiver holds other observations under this \
                         sink's numbers (a restarted proxy); renumbered the buffer above them"
                    );
                }
                IngestAnswer::SequenceTaken { .. } => {
                    anyhow::bail!(
                        "the receiver still refuses this sink's numbers after renumbering"
                    );
                }
                IngestAnswer::Status(status) if is_permanent_refusal(status) => {
                    bindings_sent.extend(body.bindings.iter().map(|b| b.account_id.clone()));
                    if let Some(outbox) = &self.bindings {
                        outbox.settle(&body.bindings)?;
                    }
                    let removed = match last_seq {
                        Some(last_seq) => self.remove_through(last_seq)?,
                        None => 0,
                    };
                    let total = self
                        .rejected
                        .fetch_add(removed, std::sync::atomic::Ordering::Relaxed)
                        .saturating_add(removed);
                    debug!(
                        status,
                        removed,
                        total,
                        "account limits: the receiver refused a batch for good; dropped it"
                    );
                    refusal = Some(anyhow::anyhow!(
                        "the receiver refused {removed} limit observations and {} bindings: \
                         HTTP {status}",
                        body.bindings.len()
                    ));
                }
                IngestAnswer::Status(status) => {
                    anyhow::bail!("the receiver refused the limit observations: HTTP {status}");
                }
            }
        }
    }

    /// Remove every buffered observation numbered `seq` or lower; returns
    /// how many were removed.
    fn remove_through(&self, seq: i64) -> anyhow::Result<u64> {
        let mut buffer = self.lock_buffer()?;
        let mut removed = 0u64;
        while buffer.entries.front().is_some_and(|(entry, _)| *entry <= seq) {
            buffer.entries.pop_front();
            removed += 1;
        }
        Ok(removed)
    }
}

/// Whether the receiver's `status` refuses a batch for good: a client error,
/// except `408 Request Timeout` and `429 Too Many Requests`, which say
/// "later" (RFC 9110 § 15.5.9, RFC 6585 § 4). A `409` reaches here only
/// without the `local_seq_conflict` body ([`read_ingest_answer`]).
pub(crate) fn is_permanent_refusal(status: u16) -> bool {
    (400..500).contains(&status) && status != 408 && status != 429
}

impl AccountLimitSink for IngestBufferSink {
    fn record(&self, observations: Vec<WindowObservation>) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move {
            self.push(observations)?;
            self.flush().await
        })
    }

    fn ingest_snapshot(&self) -> Option<IngestSnapshot> {
        Some(self.snapshot())
    }

    fn bindings_recorded(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move {
            let Some(outbox) = &self.bindings else {
                return Ok(());
            };
            outbox.mark_stale()?;
            self.flush().await
        })
    }
}

/// `observation` as one element of an ingest batch, numbered `local_seq`.
/// The device is not sent: the daemon takes it from the token.
pub fn observation_upload(
    local_seq: i64,
    observation: &WindowObservation,
) -> ah_rest_api_contract::AccountLimitObservationUpload {
    let values = &observation.values;
    ah_rest_api_contract::AccountLimitObservationUpload {
        observation_id: values.observation_id.as_str().to_string(),
        local_seq,
        account_id: values.account_id.clone(),
        agent: values.agent.clone(),
        limit_provider: values.limit_provider.as_str().to_string(),
        window_kind: values.window_kind.as_str().to_string(),
        scope: values.scope.clone(),
        label: values.label.clone(),
        used_percent: values.used_percent,
        used: values.used,
        limit_value: values.limit_value,
        unit: values.unit.clone(),
        status: values.status.as_str().to_string(),
        reset_at_ms: values.reset_at_ms,
        window_seconds: values.window_seconds,
        observed_at_raw_ms: observation.observed_at_raw_ms,
        reset_basis: observation.reset_basis.as_str().to_string(),
        source: values.source.as_str().to_string(),
        source_detail: values.source_detail.clone(),
    }
}

/// Records the limit headers of one proxy session's (or one MITM capture
/// process's) responses.
///
/// Clones share one set of outstanding writes, so [`Self::drain`] on any
/// clone waits for the writes every clone spawned.
#[derive(Debug, Clone)]
pub struct AccountLimitRecorder {
    sink: Arc<dyn AccountLimitSink>,
    agent: AgentSoftware,
    device_id: String,
    /// Where drifted bodies and rejected header values are reported
    /// (milestone AL22); `None` reports nothing, as for every recorder
    /// inside a sandbox (sink (b)).
    breakage: Option<Arc<dyn BreakageSubmitter>>,
    /// The writes [`Self::spawn_record`] spawned that have not finished.
    pending: TaskTracker,
}

impl AccountLimitRecorder {
    /// A recorder for the accounts of `agent`, observed by device
    /// `device_id`, writing to `sink`.
    pub fn new(sink: Arc<dyn AccountLimitSink>, agent: AgentSoftware, device_id: String) -> Self {
        Self {
            sink,
            agent,
            device_id,
            breakage: None,
            pending: TaskTracker::new(),
        }
    }

    /// Report this recorder's breakage through `submitter` (milestone AL22,
    /// [`crate::breakage_outbox`]): a usage body that drifted and a header
    /// value the table read and rejected, each as a breakage event, built
    /// only while the submitter says reporting is on. Only an unsandboxed
    /// recorder is given one.
    #[must_use]
    pub fn with_breakage(mut self, submitter: Arc<dyn BreakageSubmitter>) -> Self {
        self.breakage = Some(submitter);
        self
    }

    /// Whether this recorder reports breakage at all.
    pub fn reports_breakage(&self) -> bool {
        self.breakage.is_some()
    }

    /// Hand `breakages`, observed through `source` at `now_ms`, to the
    /// submitter: nothing when there is none or reporting is off (no event
    /// is built then). An event that cannot be built is logged at debug
    /// level by its surface alone.
    fn report_breakage(
        &self,
        breakages: impl IntoIterator<Item = Breakage>,
        source: LimitSource,
        now_ms: i64,
    ) {
        let Some(submitter) = &self.breakage else {
            return;
        };
        if !submitter.enabled() {
            return;
        }
        for breakage in breakages {
            match breakage.event(source, None) {
                Ok(event) => {
                    submitter.submit(&event, now_ms);
                }
                Err(error) => debug!(
                    %error,
                    surface = breakage.surface(),
                    "account limits: no breakage event for a passive drift"
                ),
            }
        }
    }

    /// Wait, at most `bound`, for every write this recorder (or a clone of
    /// it) has spawned so far, and for any spawned while waiting. `true` when
    /// none is left; `false` when the bound ran out first. The writes still
    /// running are then left to the runtime, and are lost if the process
    /// exits.
    ///
    /// A process about to exit calls this once its connections are drained
    /// (`raw-tls-mitm-launch`, milestone AL2b): the writes are spawned off the
    /// response path, so without it the observations of the last responses
    /// die with the runtime. The bound keeps a slow or locked database from
    /// holding the exit: the caller's own outcome never waits longer than
    /// `bound` for the recorder. Recording after a drain still works, and a
    /// later drain waits for those writes too.
    pub async fn drain(&self, bound: Duration) -> bool {
        // `close` only lets `wait` finish once the tracker is empty; it does
        // not refuse later spawns, which keep being tracked.
        self.pending.close();
        let drained = tokio::time::timeout(bound, self.pending.wait()).await.is_ok();
        if !drained {
            debug!(
                pending = self.pending.len(),
                bound_ms = u64::try_from(bound.as_millis()).unwrap_or(u64::MAX),
                "account limits: writes were still running when the drain bound ran out"
            );
        }
        drained
    }

    /// The recorder of a `/prepare-session` session: sink (a) when the
    /// binding names the daemon database and this device, and the launcher
    /// named the agent. `None` otherwise (nothing is recorded; spec: "Until
    /// AL15 lands, a proxy with no database records nothing").
    pub fn for_session(
        binding: Option<&SessionAccountBinding>,
        agent: Option<AgentSoftware>,
    ) -> Option<Self> {
        let binding = binding?;
        let (Some(database), Some(device_id), Some(agent)) =
            (&binding.database, &binding.device_id, agent)
        else {
            debug!(
                has_database = binding.database.is_some(),
                has_device_id = binding.device_id.is_some(),
                has_agent = agent.is_some(),
                "account limits: this proxy session records no limit headers"
            );
            return None;
        };
        let org_id = binding
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        Some(Self::new(
            Arc::new(DaemonDatabaseSink::new(database.clone(), org_id)),
            agent,
            device_id.clone(),
        ))
    }

    /// The account an observation of `account` names: `<agent>:<name>`,
    /// whether the proxy knows the account by its bare registry name
    /// (`work-a`) or by a qualified label (`claude:work-a`).
    pub fn observed_account(
        &self,
        account: &str,
        shape: Option<CredentialShape>,
    ) -> ObservedAccount {
        ObservedAccount {
            account_id: account_id(self.agent, account_label(account)),
            agent: self.agent.cli_arg().to_string(),
            limit_provider: limit_provider_for(self.agent, shape),
        }
    }

    /// The observations the limit headers of one response make, attributed
    /// to `account` (the account whose credential the request carried) and
    /// observed at `now_ms`. Pure: nothing is written.
    pub fn observations<I, N, V>(
        &self,
        account: &str,
        shape: Option<CredentialShape>,
        headers: I,
        now_ms: i64,
    ) -> Vec<WindowObservation>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let observed = self.observed_account(account, shape);
        parse_limit_headers(observed.limit_provider, headers, now_ms)
            .into_iter()
            .map(|window| window.into_observation(&observed, &self.device_id, now_ms))
            .collect()
    }

    /// Record the limit headers of one response for `account`. The headers
    /// are parsed here; the write is spawned on the current Tokio runtime
    /// and its failure logged at debug level, so the response path neither
    /// waits for nor sees the sink.
    pub fn record_response<I, N, V>(
        &self,
        account: &str,
        shape: Option<CredentialShape>,
        headers: I,
    ) where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let now_ms = unix_now_ms();
        let observed = self.observed_account(account, shape);
        let reading = read_limit_headers(observed.limit_provider, headers, now_ms);
        if !reading.drifts.is_empty() {
            self.report_breakage(
                reading.drifts.iter().map(HeaderDrift::breakage),
                LimitSource::ProxyHeader,
                now_ms,
            );
        }
        let observations = reading
            .windows
            .into_iter()
            .map(|window| window.into_observation(&observed, &self.device_id, now_ms))
            .collect();
        self.spawn_record(observations, "the limit headers of a proxied response");
    }

    /// The observations one usage-endpoint body makes, attributed to
    /// `account` and observed at `now_ms`, with `source = proxy_body`. Pure:
    /// nothing is written.
    ///
    /// `body` is the endpoint's decoded body. A body of another provider's
    /// endpoint than this recorder's agent uses (Anthropic's usage seen by a
    /// Codex session, say) is not this account's and makes no observation.
    pub fn usage_body_observations(
        &self,
        account: &str,
        endpoint: UsageEndpoint,
        body: &[u8],
        now_ms: i64,
    ) -> Result<Vec<WindowObservation>, UsageBodyError> {
        self.usage_body_reading(account, endpoint, body, now_ms)
            .map(|(observations, _)| observations)
    }

    /// [`Self::usage_body_observations`] with the drift of each optional
    /// member of the body that did not read (`ah_account_limits::UsageReading`;
    /// milestone AL27: a reshaped `rate_limit_reset_credits` drifts alone, and
    /// the body's other windows are still observed). Pure.
    pub fn usage_body_reading(
        &self,
        account: &str,
        endpoint: UsageEndpoint,
        body: &[u8],
        now_ms: i64,
    ) -> Result<(Vec<WindowObservation>, Vec<UsageBodyError>), UsageBodyError> {
        let observed = self.observed_account(account, None);
        if observed.limit_provider != endpoint.limit_provider() {
            debug!(
                endpoint = endpoint.path(),
                agent = %self.agent,
                "account limits: a usage call of another provider is not recorded"
            );
            return Ok((Vec::new(), Vec::new()));
        }
        let reading = read_usage_reading(endpoint, body, now_ms)?;
        let observations = reading
            .windows
            .into_iter()
            .map(|window| {
                window.into_observation(&observed, &self.device_id, now_ms, LimitSource::ProxyBody)
            })
            .collect();
        Ok((observations, reading.field_drifts))
    }

    /// Record the body of one successful `endpoint` response for `account`.
    /// `content_encoding` is the response's `Content-Encoding`, which the
    /// body still carries (the proxy relays it to the agent as received).
    ///
    /// The body is decoded and parsed here, in memory, and dropped; only the
    /// derived windows are written, spawned on the current Tokio runtime. An
    /// undecodable or drifted body records nothing and is logged at debug
    /// level by its endpoint alone, never by its content.
    pub fn record_usage_body(
        &self,
        account: &str,
        endpoint: UsageEndpoint,
        content_encoding: Option<&str>,
        body: &[u8],
    ) {
        let Some(decoded) = decode_usage_body(content_encoding, body) else {
            debug!(
                endpoint = endpoint.path(),
                content_encoding = content_encoding.unwrap_or("identity"),
                "account limits: a usage body could not be decoded and is not recorded"
            );
            return;
        };
        let now_ms = unix_now_ms();
        match self.usage_body_reading(account, endpoint, &decoded, now_ms) {
            Ok((observations, field_drifts)) => {
                self.spawn_record(observations, "the windows of an agent's usage call");
                if !field_drifts.is_empty() {
                    debug!(
                        endpoint = endpoint.path(),
                        drifts = field_drifts.len(),
                        "account limits: an optional member of an agent's usage call has an \
                         unknown shape; the other windows are recorded"
                    );
                    self.report_breakage(
                        field_drifts.iter().map(|error| Breakage::Drift {
                            surface: error.surface(),
                            detail: error.detail(),
                        }),
                        LimitSource::ProxyBody,
                        now_ms,
                    );
                }
            }
            Err(error) => {
                debug!(
                    %error,
                    endpoint = endpoint.path(),
                    "account limits: an agent's usage call has an unknown body shape"
                );
                self.report_breakage(
                    [Breakage::Drift {
                        surface: error.surface(),
                        detail: error.detail(),
                    }],
                    LimitSource::ProxyBody,
                    now_ms,
                );
            }
        }
    }

    /// Write `observations` off the response path; a failure is logged at
    /// debug level, naming `what` was being recorded.
    fn spawn_record(&self, observations: Vec<WindowObservation>, what: &'static str) {
        if observations.is_empty() {
            return;
        }
        let sink = Arc::clone(&self.sink);
        self.pending.spawn(async move {
            let count = observations.len();
            if let Err(error) = sink.record(observations).await {
                debug!(
                    error = %format!("{error:#}"),
                    observations = count,
                    "account limits: could not record {what}"
                );
            }
        });
    }
}

/// Whether an upstream response of HTTP `status` refused the credential it
/// carried (401 or 403). Its limit headers are not recorded: whatever they
/// say, no row may suggest that the provider accepted a refused credential,
/// because a `proxy_header` row newer than an `invalid` verdict is read as
/// proof that the credential works
/// (`ah_account_limits::signed_in_given_evidence`; AL-INVALID-FIX). Every
/// other status is recorded, a 429 included: the provider authenticated the
/// account to report its limits.
pub fn response_refuses_credential(status: u16) -> bool {
    status == 401 || status == 403
}

/// The read side of a proxy session's account limits store: the cached reset
/// fallback of the wait-out, when a limit response carries no reset time
/// (milestone AL9; `specs/Credentials-Management.md` § Extracting the Limit
/// Reset Timestamp, "Cached telemetry fallback").
///
/// It is kept apart from [`AccountLimitRecorder`] because reading attributes
/// nothing: it needs the daemon database and the agent, but not this
/// device's id, so a session that records nothing (no device id resolved)
/// still has its fallback.
#[derive(Debug, Clone)]
pub struct AccountLimitWindows {
    sink: Arc<dyn AccountLimitSink>,
    agent: AgentSoftware,
}

impl AccountLimitWindows {
    /// The windows of the accounts of `agent` in the store `sink` reads.
    pub fn new(sink: Arc<dyn AccountLimitSink>, agent: AgentSoftware) -> Self {
        Self { sink, agent }
    }

    /// The reader of a `/prepare-session` session: the daemon database the
    /// binding names, when the launcher named the agent. `None` otherwise
    /// (the session has no cached reset fallback).
    pub fn for_session(
        binding: Option<&SessionAccountBinding>,
        agent: Option<AgentSoftware>,
    ) -> Option<Self> {
        let binding = binding?;
        let (Some(database), Some(agent)) = (&binding.database, agent) else {
            return None;
        };
        let org_id = binding
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        Some(Self::new(
            Arc::new(DaemonDatabaseSink::new(database.clone(), org_id)),
            agent,
        ))
    }

    /// The cached limit of `account` (a bare registry name or a qualified
    /// label): the window whose limit holds longest at `now_ms`, as the fault
    /// classifier reads it ([`ah_account_limits::latest_held_window`]). That is
    /// the window that is spent, never another window that merely resets
    /// sooner or later. `None` when no window is limited with a reset ahead,
    /// or the store cannot be read (logged at debug level).
    pub async fn exhausted_window(
        &self,
        account: &str,
        now_ms: i64,
    ) -> Option<ah_credentials::RateLimitInfo> {
        use ah_credentials::LimitSnapshotSource as _;
        let id = account_id(self.agent, account_label(account));
        let windows = match self.sink.latest_windows(&id).await {
            Ok(windows) => windows,
            Err(error) => {
                debug!(
                    error = %format!("{error:#}"),
                    "account limits: could not read the cached limit windows"
                );
                return None;
            }
        };
        ah_credentials::StoreLimitSnapshots::from_windows(windows).exhausted_window(&id, now_ms)
    }
}

/// The largest decoded usage body read (1 MiB). Usage bodies are a few
/// kilobytes; the bound keeps a hostile compressed body from expanding
/// without limit in the proxy's memory.
pub const MAX_USAGE_BODY_BYTES: usize = 1024 * 1024;

/// `body` decoded from its `Content-Encoding` through
/// [`crate::content_coding::decode_content_coding`] (identity, `gzip`,
/// `deflate`, `br`, `zstd`, or a stacked list of them). `None` for any other
/// coding, a corrupt body, or one larger than [`MAX_USAGE_BODY_BYTES`]
/// decoded.
pub fn decode_usage_body<'a>(
    content_encoding: Option<&str>,
    body: &'a [u8],
) -> Option<Cow<'a, [u8]>> {
    crate::content_coding::decode_content_coding(content_encoding, body, MAX_USAGE_BODY_BYTES)
}

pub(crate) fn unix_now_ms() -> i64 {
    i64::try_from(crate::rate_limit_wait::unix_now_ms()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FHA-M4: on a hub whose state is in PostgreSQL, the direct sink (a
    /// launch with no daemon ingest) records nothing and reads nothing, never
    /// fails the proxy's request, and never creates `daemon.sqlite`.
    #[tokio::test]
    async fn on_a_hub_the_direct_sink_writes_and_reads_no_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&path, "hub-test")
            .expect("the hub's marker");
        let sink =
            DaemonDatabaseSink::new(path.clone(), ah_local_db::DEFAULT_TENANT_ID.to_string());
        sink.record(Vec::new()).await.expect("never fails the request");
        assert!(
            sink.latest_windows("work-hub").await.expect("never fails").is_empty(),
            "no cached windows"
        );
        assert!(!path.exists(), "the sink made {}", path.display());
    }
    use ah_account_limits::{CredentialAuth, CredentialFamily, LimitProvider, WindowKind};

    /// Test-only sink: it records into memory so the pure attribution logic
    /// can be checked without a database. The database sink itself is
    /// exercised end to end in `tests/account_limits_recording.rs`.
    #[derive(Debug, Default)]
    struct MemorySink(std::sync::Mutex<Vec<WindowObservation>>);

    impl AccountLimitSink for MemorySink {
        fn record(
            &self,
            observations: Vec<WindowObservation>,
        ) -> BoxFuture<'_, anyhow::Result<()>> {
            self.0.lock().expect("sink lock").extend(observations);
            Box::pin(async { Ok(()) })
        }
    }

    fn recorder(agent: AgentSoftware) -> AccountLimitRecorder {
        AccountLimitRecorder::new(Arc::new(MemorySink::default()), agent, "device-a".into())
    }

    /// AL-INVALID-FIX: only an authentication refusal is left unrecorded;
    /// a 2xx and a 429 (the provider knew the account) are recorded.
    #[test]
    fn only_a_refused_credential_is_left_unrecorded() {
        for status in [401, 403] {
            assert!(response_refuses_credential(status), "{status}");
        }
        for status in [200, 201, 400, 404, 429, 500, 529] {
            assert!(!response_refuses_credential(status), "{status}");
        }
    }

    #[test]
    fn observations_name_the_qualified_account_and_its_provider() {
        let claude = recorder(AgentSoftware::Claude);
        let headers = [("anthropic-ratelimit-unified-5h-utilization", "0.5")];
        for label in ["work-a", "claude:work-a"] {
            let observations = claude.observations(label, None, headers, 1_000);
            assert_eq!(observations.len(), 1);
            let values = &observations[0].values;
            assert_eq!(values.account_id, "claude:work-a");
            assert_eq!(values.agent, "claude");
            assert_eq!(values.limit_provider, LimitProvider::Anthropic);
            assert_eq!(values.window_kind, WindowKind::Rolling5h);
            assert_eq!(values.device_id, "device-a");
        }

        // An API-key credential is read for API families only.
        let api_key = CredentialShape {
            family: CredentialFamily::Anthropic,
            auth: CredentialAuth::ApiKey,
        };
        let api = claude.observations(
            "work-b",
            Some(api_key),
            [
                ("anthropic-ratelimit-requests-remaining", "3"),
                ("x-codex-primary-used-percent", "10"),
            ],
            1_000,
        );
        assert_eq!(api.len(), 1);
        assert_eq!(api[0].values.limit_provider, LimitProvider::AnthropicApi);
        assert_eq!(api[0].values.window_kind, WindowKind::PerMinute);
    }

    /// An invented `/backend-api/wham/usage` body in the real shape.
    fn wham_usage_body() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "plan_type": "plus",
            "email": "work-a@example.com",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": {"used_percent": 40, "limit_window_seconds": 18000,
                                   "reset_after_seconds": 60, "reset_at": 1_793_000_000},
                "secondary_window": null
            }
        }))
        .expect("serialize")
    }

    #[test]
    fn usage_bodies_are_proxy_body_observations_of_the_agents_provider_only() {
        let codex = recorder(AgentSoftware::Codex);
        let observations = codex
            .usage_body_observations(
                "codex:work-a",
                UsageEndpoint::ChatgptWhamUsage,
                &wham_usage_body(),
                5_000,
            )
            .expect("the fixture parses");
        assert_eq!(observations.len(), 1);
        let values = &observations[0].values;
        assert_eq!(values.account_id, "codex:work-a");
        assert_eq!(values.limit_provider, LimitProvider::OpenAiChatgpt);
        assert_eq!(values.window_kind, WindowKind::Rolling5h);
        assert_eq!(values.used_percent, Some(40.0));
        assert_eq!(values.source, LimitSource::ProxyBody);
        assert_eq!(
            values.source_detail.as_deref(),
            Some("/backend-api/wham/usage")
        );
        assert_eq!(values.device_id, "device-a");
        assert_eq!(values.observed_at_ms, 5_000);
        assert!(!format!("{observations:?}").contains("example.com"));

        // Another provider's usage endpoint is not this agent's account.
        let claude = recorder(AgentSoftware::Claude);
        assert_eq!(
            claude.usage_body_observations(
                "work-a",
                UsageEndpoint::ChatgptWhamUsage,
                &wham_usage_body(),
                5_000
            ),
            Ok(Vec::new())
        );
        // A drifted body is an error naming the surface, not a window.
        assert_eq!(
            codex.usage_body_observations(
                "work-a",
                UsageEndpoint::ChatgptWhamUsage,
                b"{\"usage\": 1}",
                5_000
            ),
            Err(UsageBodyError::Drift {
                surface: UsageEndpoint::ChatgptWhamUsage.surface(),
                error: ah_account_limits::variants::VariantError::UnknownVariant {
                    matched: Vec::new()
                },
            })
        );
    }

    /// Account Limits Dashboard AL20 review: the proxy's matcher now knows
    /// DeepSeek's and Kimi's balance calls and Z.ai's quota call, but no
    /// agent's session attributes them to an account of those providers (the
    /// proxy presents none of their keys), so a session of any agent that
    /// makes one records nothing: neither a window of its own account nor a
    /// drift report, whatever the body (a well-formed one, or one no variant
    /// reads).
    #[test]
    fn al20_usage_bodies_are_unattributable_and_record_nothing() {
        use ah_cred_test_server::usage::{
            deepseek_balance_body, minimax_remains_body, moonshot_balance_body,
            zai_quota_limit_body,
        };
        // Milestone AL29 adds MiniMax's remains call under the same rule.
        let bodies = [
            (UsageEndpoint::DeepSeekBalance, deepseek_balance_body()),
            (UsageEndpoint::MoonshotBalance, moonshot_balance_body()),
            (UsageEndpoint::ZaiQuotaLimit, zai_quota_limit_body()),
            (UsageEndpoint::MinimaxRemains, minimax_remains_body()),
        ];
        for (endpoint, body) in &bodies {
            // Vacuity guard: the body is one the endpoint's parser reads.
            let bytes = serde_json::to_vec(body).expect("serialize");
            assert!(
                !endpoint
                    .parse(&bytes, 1_800_000_000_000)
                    .expect("the fixture parses")
                    .is_empty(),
                "{endpoint:?}"
            );
            for agent in AgentSoftware::all() {
                let recorder = recorder(*agent);
                for body in [bytes.as_slice(), b"{\"unrecognised\": true}".as_slice()] {
                    assert_eq!(
                        recorder.usage_body_observations(
                            "work-a",
                            *endpoint,
                            body,
                            1_800_000_000_000
                        ),
                        Ok(Vec::new()),
                        "{agent:?} {endpoint:?}"
                    );
                }
            }
        }
    }

    /// Account Limits Dashboard AL14 review: every `proxy_body` source the
    /// coverage table (`ah_account_limits::coverage`) lists for an agent is
    /// one this recorder attributes. The recorder knows the session's agent
    /// but not the stored credential's shape, so a body is recorded only
    /// when the agent's shapeless provider is the endpoint's; the table must
    /// not claim a body source the proxy drops (it did for OpenCode's
    /// Copilot login and OpenRouter key).
    #[test]
    fn coverage_proxy_body_sources_are_bodies_this_recorder_attributes() {
        use ah_account_limits::coverage::{CoverageSource, LimitSourceDecision, decide};
        use ah_account_limits::{CredentialAuth as Auth, CredentialKindFact};

        let mut shapes = vec![None];
        for family in CredentialFamily::ALL {
            for auth in Auth::ALL {
                shapes.push(Some(CredentialShape {
                    family: *family,
                    auth: *auth,
                }));
            }
        }
        let kinds = std::iter::once(None).chain(CredentialKindFact::ALL.iter().copied().map(Some));
        let kinds: Vec<_> = kinds.collect();
        let mut listed = 0;
        for agent in AgentSoftware::all() {
            let attributed = recorder(*agent).observed_account("work-a", None).limit_provider;
            for shape in &shapes {
                for kind in &kinds {
                    let Some(coverage) = decide(*agent, *shape, *kind) else {
                        continue;
                    };
                    let LimitSourceDecision::Sources(sources) = coverage.decision else {
                        continue;
                    };
                    for source in sources.iter().filter(|s| s.source == CoverageSource::ProxyBody) {
                        listed += 1;
                        let endpoint = UsageEndpoint::ALL
                            .iter()
                            .find(|endpoint| endpoint.surface() == source.surface)
                            .expect("a proxy_body source names a matched endpoint");
                        assert_eq!(
                            attributed,
                            endpoint.limit_provider(),
                            "{agent:?} {shape:?} {kind:?}: the table lists {} but the proxy \
                             attributes this agent's bodies to {attributed}",
                            source.surface
                        );
                    }
                }
            }
        }
        assert!(listed > 0, "the table lists some proxy_body source");
    }

    #[test]
    fn usage_bodies_decode_every_supported_content_encoding() {
        use std::io::Write as _;
        let body = wham_usage_body();
        let gzip = {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&body).expect("gzip");
            encoder.finish().expect("gzip")
        };
        let zlib = {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&body).expect("zlib");
            encoder.finish().expect("zlib")
        };
        let raw_deflate = {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&body).expect("deflate");
            encoder.finish().expect("deflate")
        };
        let brotli = {
            let mut encoded = Vec::new();
            {
                let mut encoder = brotli::CompressorWriter::new(&mut encoded, 4096, 5, 22);
                encoder.write_all(&body).expect("brotli");
            }
            encoded
        };
        let zstd = zstd::stream::encode_all(&body[..], 3).expect("zstd");
        for (coding, encoded) in [
            (None, body.clone()),
            (Some("identity"), body.clone()),
            (Some("gzip"), gzip.clone()),
            (Some(" X-GZIP "), gzip.clone()),
            (Some("deflate"), zlib),
            (Some("deflate"), raw_deflate),
            (Some("br"), brotli),
            (Some("zstd"), zstd),
        ] {
            assert_eq!(
                decode_usage_body(coding, &encoded).as_deref(),
                Some(&body[..]),
                "{coding:?}"
            );
        }
        // Unknown codings, a stacked list whose outer layer is missing, and
        // a corrupt body are not guessed at.
        assert_eq!(decode_usage_body(Some("compress"), &gzip), None);
        assert_eq!(decode_usage_body(Some("gzip, br"), &gzip), None);
        assert_eq!(decode_usage_body(Some("gzip"), b"not gzip"), None);
    }

    #[test]
    fn a_usage_body_that_expands_past_the_bound_is_refused() {
        use std::io::Write as _;
        let huge = vec![b' '; MAX_USAGE_BODY_BYTES + 1];
        assert_eq!(decode_usage_body(None, &huge), None);
        let bomb = {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            encoder.write_all(&huge).expect("gzip");
            encoder.finish().expect("gzip")
        };
        assert!(bomb.len() < 64 * 1024, "the compressed body is small");
        assert_eq!(decode_usage_body(Some("gzip"), &bomb), None);
        let at_bound = vec![b' '; MAX_USAGE_BODY_BYTES];
        assert_eq!(
            decode_usage_body(None, &at_bound).map(|body| body.len()),
            Some(MAX_USAGE_BODY_BYTES)
        );
        // A compressed body exactly at the bound decodes.
        let at_bound_gzip = {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            encoder.write_all(&at_bound).expect("gzip");
            encoder.finish().expect("gzip")
        };
        assert_eq!(
            decode_usage_body(Some("gzip"), &at_bound_gzip).map(|body| body.len()),
            Some(MAX_USAGE_BODY_BYTES)
        );
    }

    /// The bound is enforced while decoding, not after: a source that never
    /// ends is cut off one byte past the bound.
    #[test]
    fn the_decoded_bound_is_enforced_incrementally() {
        assert_eq!(
            crate::content_coding::read_bounded(std::io::repeat(b'{'), MAX_USAGE_BODY_BYTES),
            None
        );
        // A reader that counts what is drawn from it: the decoder stops long
        // before the end of a 64 MiB bomb.
        struct Counting<'a> {
            inner: &'a [u8],
            drawn: &'a std::cell::Cell<usize>,
        }
        impl std::io::Read for Counting<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.inner.read(buf)?;
                self.drawn.set(self.drawn.get() + n);
                Ok(n)
            }
        }
        let expanded = 64 * MAX_USAGE_BODY_BYTES;
        let bomb = {
            use std::io::Write as _;
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            let chunk = vec![0_u8; MAX_USAGE_BODY_BYTES];
            for _ in 0..64 {
                encoder.write_all(&chunk).expect("gzip");
            }
            encoder.finish().expect("gzip")
        };
        let drawn = std::cell::Cell::new(0);
        let reader = flate2::read::GzDecoder::new(Counting {
            inner: &bomb,
            drawn: &drawn,
        });
        assert_eq!(
            crate::content_coding::read_bounded(reader, MAX_USAGE_BODY_BYTES),
            None
        );
        assert!(
            drawn.get() < bomb.len() / 4,
            "read {} of {} compressed bytes ({expanded} decoded)",
            drawn.get(),
            bomb.len()
        );
    }

    /// Small `br` and `zstd` bodies that expand far beyond the bound record
    /// nothing, and a zstd frame declaring a window beyond RFC 8878's 8 MiB
    /// is refused before its window is allocated.
    #[test]
    fn brotli_and_zstd_bombs_are_refused() {
        use std::io::Write as _;
        let chunk = vec![0_u8; MAX_USAGE_BODY_BYTES];
        let brotli_bomb = {
            let mut encoded = Vec::new();
            {
                let mut encoder = brotli::CompressorWriter::new(&mut encoded, 4096, 1, 22);
                for _ in 0..32 {
                    encoder.write_all(&chunk).expect("brotli");
                }
            }
            encoded
        };
        assert!(brotli_bomb.len() < 64 * 1024, "{}", brotli_bomb.len());
        assert_eq!(decode_usage_body(Some("br"), &brotli_bomb), None);

        let zstd_bomb = {
            let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 1).expect("zstd");
            for _ in 0..32 {
                encoder.write_all(&chunk).expect("zstd");
            }
            encoder.finish().expect("zstd")
        };
        assert!(zstd_bomb.len() < 64 * 1024, "{}", zstd_bomb.len());
        assert_eq!(decode_usage_body(Some("zstd"), &zstd_bomb), None);

        // A tiny, valid body whose frame declares a 128 MiB window.
        let body = wham_usage_body();
        let wide_window = {
            let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).expect("zstd");
            encoder.include_contentsize(false).expect("zstd");
            encoder.window_log(27).expect("zstd");
            encoder.write_all(&body).expect("zstd");
            encoder.finish().expect("zstd")
        };
        assert_eq!(decode_usage_body(Some("zstd"), &wide_window), None);
        // The same body within the limit decodes.
        let narrow_window = {
            let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).expect("zstd");
            encoder.include_contentsize(false).expect("zstd");
            encoder.window_log(crate::content_coding::ZSTD_WINDOW_LOG_MAX).expect("zstd");
            encoder.write_all(&body).expect("zstd");
            encoder.finish().expect("zstd")
        };
        assert_eq!(
            decode_usage_body(Some("zstd"), &narrow_window).as_deref(),
            Some(&body[..])
        );
    }

    #[test]
    fn a_session_without_database_device_or_agent_records_nothing() {
        let complete = SessionAccountBinding {
            database: Some(PathBuf::from("/nonexistent/daemon.sqlite")),
            device_id: Some("device-a".into()),
            ..SessionAccountBinding::default()
        };
        assert!(
            AccountLimitRecorder::for_session(Some(&complete), Some(AgentSoftware::Claude))
                .is_some()
        );
        assert!(AccountLimitRecorder::for_session(Some(&complete), None).is_none());
        assert!(AccountLimitRecorder::for_session(None, Some(AgentSoftware::Claude)).is_none());
        for incomplete in [
            SessionAccountBinding {
                database: None,
                ..complete.clone()
            },
            SessionAccountBinding {
                device_id: None,
                ..complete.clone()
            },
        ] {
            assert!(
                AccountLimitRecorder::for_session(Some(&incomplete), Some(AgentSoftware::Codex))
                    .is_none()
            );
        }
    }

    /// A sink whose write takes `delay`, or never finishes (`None`), before
    /// it lands in memory: the slow or locked database a short session's
    /// last write meets. Test-only, like [`MemorySink`]: what is checked is
    /// whether the recorder waits for its spawned writes, not the database.
    #[derive(Debug)]
    struct SlowSink {
        delay: Option<Duration>,
        written: std::sync::Mutex<Vec<WindowObservation>>,
    }

    impl SlowSink {
        fn new(delay: Option<Duration>) -> Arc<Self> {
            Arc::new(Self {
                delay,
                written: std::sync::Mutex::default(),
            })
        }

        fn written(&self) -> usize {
            self.written.lock().expect("sink lock").len()
        }
    }

    impl AccountLimitSink for SlowSink {
        fn record(
            &self,
            observations: Vec<WindowObservation>,
        ) -> BoxFuture<'_, anyhow::Result<()>> {
            Box::pin(async move {
                match self.delay {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => futures::future::pending::<()>().await,
                }
                self.written.lock().expect("sink lock").extend(observations);
                Ok(())
            })
        }
    }

    const FIVE_HOUR_HEADER: [(&str, &str); 1] =
        [("anthropic-ratelimit-unified-5h-utilization", "0.5")];

    /// Milestone AL2b, the residual risk of a short session: a write spawned
    /// for the last response is lost when the runtime ends right after it
    /// (as `raw-tls-mitm-launch` ends right after its agent), and is kept
    /// when the process drains the recorder first. Both halves run the same
    /// slow write on a fresh runtime that is dropped when `block_on` returns.
    #[test]
    fn a_drain_keeps_the_last_write_that_an_exiting_runtime_would_lose() {
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a runtime")
        };
        let delay = Some(Duration::from_millis(200));

        // ---- without a drain: the write dies with the runtime ----
        let sink = SlowSink::new(delay);
        let recorder =
            AccountLimitRecorder::new(sink.clone(), AgentSoftware::Claude, "device-a".into());
        runtime().block_on(async {
            recorder.record_response("work-a", None, FIVE_HOUR_HEADER);
        });
        assert_eq!(
            sink.written(),
            0,
            "the spawned write did not survive the runtime"
        );

        // ---- with a drain: the write lands before the runtime ends ----
        let sink = SlowSink::new(delay);
        let recorder =
            AccountLimitRecorder::new(sink.clone(), AgentSoftware::Claude, "device-a".into());
        let drained = runtime().block_on(async {
            recorder.record_response("work-a", None, FIVE_HOUR_HEADER);
            // A clone's drain waits for the original's writes.
            recorder.clone().drain(Duration::from_secs(30)).await
        });
        assert!(drained, "the drain saw the write finish");
        assert_eq!(sink.written(), 1, "the last response's window was written");

        // ---- and recording after a drain is still tracked ----
        let drained = runtime().block_on(async {
            recorder.record_response("work-a", None, FIVE_HOUR_HEADER);
            recorder.drain(Duration::from_secs(30)).await
        });
        assert!(drained);
        assert_eq!(
            sink.written(),
            2,
            "a write after the first drain is waited for too"
        );
    }

    /// The drain never holds the caller longer than its bound: a write that
    /// never finishes (a database locked for good) leaves it after `bound`,
    /// reporting that writes were left.
    #[tokio::test]
    async fn a_drain_gives_up_on_a_write_that_never_finishes_after_its_bound() {
        let sink = SlowSink::new(None);
        let recorder =
            AccountLimitRecorder::new(sink.clone(), AgentSoftware::Claude, "device-a".into());
        recorder.record_response("work-a", None, FIVE_HOUR_HEADER);
        let started = std::time::Instant::now();
        let drained = recorder.drain(Duration::from_millis(150)).await;
        let waited = started.elapsed();
        assert!(!drained, "the write never finished");
        assert!(
            waited >= Duration::from_millis(150),
            "the drain waited its bound: {waited:?}"
        );
        assert!(
            waited < Duration::from_secs(5),
            "and not much longer: {waited:?}"
        );
        assert_eq!(sink.written(), 0);

        // A recorder with nothing outstanding drains at once.
        let idle = AccountLimitRecorder::new(
            Arc::new(MemorySink::default()),
            AgentSoftware::Claude,
            "device-a".into(),
        );
        assert!(idle.drain(Duration::from_millis(1)).await);
    }
}

/// Sink (b)'s buffer (milestone AL15) without a listener: the network legs
/// are `tests/account_limits_recording.rs`'s
/// `e2e_proxy_buffer_sink_flushes_to_session_listener`, against the real
/// daemon routes.
#[cfg(test)]
mod ingest_buffer_tests {
    use super::*;
    use ah_account_limits::{LimitProvider, ObservationId, ResetBasis, WindowKind, WindowStatus};

    fn observation(n: i64) -> WindowObservation {
        WindowObservation {
            values: WindowValues {
                account_id: "claude:work-fixture".into(),
                agent: "claude".into(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(n as f64),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(1_000_000 + n),
                window_seconds: None,
                observed_at_ms: 1_000 + n,
                source: LimitSource::ProxyHeader,
                source_detail: Some("anthropic-ratelimit-unified".into()),
                device_id: "device-fixture".into(),
                observation_id: ObservationId::derived(1_000 + n, &n.to_le_bytes()),
            },
            observed_at_raw_ms: 1_000 + n,
            reset_basis: ResetBasis::Absolute,
        }
    }

    /// A port nothing listens on: bound, then released.
    fn closed_port_url() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        format!("http://127.0.0.1:{port}/api/v1")
    }

    #[tokio::test]
    async fn a_full_buffer_drops_the_oldest_and_counts_them() {
        let sink =
            IngestBufferSink::new(&closed_port_url(), "invented-token".into(), 3).expect("sink");
        // The listener is down: every record keeps its observations.
        assert!(sink.record(vec![observation(1), observation(2)]).await.is_err());
        assert_eq!((sink.pending(), sink.dropped()), (2, 0));
        assert!(sink.record(vec![observation(3), observation(4), observation(5)]).await.is_err());
        assert_eq!((sink.pending(), sink.dropped()), (3, 2));
        let kept: Vec<f64> = sink
            .lock_buffer()
            .expect("buffer")
            .entries
            .iter()
            .filter_map(|(_, observation)| observation.values.used_percent)
            .collect();
        assert_eq!(kept, vec![3.0, 4.0, 5.0], "the newest survive, in order");
        let seqs: Vec<i64> = sink
            .lock_buffer()
            .expect("buffer")
            .entries
            .iter()
            .map(|(seq, _)| *seq)
            .collect();
        assert_eq!(seqs, vec![3, 4, 5], "numbering continues across drops");
    }

    /// A receiver that keeps the server's numbering rule for one device
    /// (milestone AL17): a batch whose first number it already holds is
    /// `409 local_seq_conflict` with its highest number; any other is
    /// stored and acknowledged. It stands in for the server here only to pin
    /// the sink's renumbering arithmetic; the real server's answer is
    /// exercised end to end by `tests/serve_remote.rs`
    /// (`e2e_remote_proxy_reports_limit_headers_to_server`).
    #[derive(Debug, Default)]
    struct NumberingReceiver {
        stored: std::sync::Mutex<Vec<i64>>,
    }

    impl IngestPoster for NumberingReceiver {
        fn post<'a>(
            &'a self,
            batch: &'a ah_rest_api_contract::AccountLimitObservationsBatch,
        ) -> BoxFuture<'a, anyhow::Result<IngestAnswer>> {
            Box::pin(async move {
                let mut stored = self.stored.lock().expect("receiver");
                let highest = stored.iter().copied().max().unwrap_or(0);
                let first = batch.observations.first().map(|upload| upload.local_seq);
                if first.is_some_and(|first| first <= highest) {
                    return Ok(IngestAnswer::SequenceTaken {
                        resume_after_seq: highest,
                    });
                }
                stored.extend(batch.observations.iter().map(|upload| upload.local_seq));
                Ok(IngestAnswer::Acked(
                    ah_rest_api_contract::AccountLimitObservationsAck {
                        acked_through_seq: batch
                            .observations
                            .last()
                            .map_or(0, |upload| upload.local_seq),
                        clock_skew_ms: 0,
                        accepted: Vec::new(),
                    },
                ))
            })
        }
    }

    #[tokio::test]
    async fn a_restarted_sink_renumbers_above_the_receivers_sequence() {
        let receiver = Arc::new(NumberingReceiver::default());
        receiver.stored.lock().expect("receiver").extend([1, 2, 3, 4, 5]);
        // A sink that starts from 1, as every new proxy process does.
        let sink = IngestBufferSink::with_poster(receiver.clone(), 10);
        sink.record(vec![observation(1), observation(2)])
            .await
            .expect("renumbered and stored");
        assert_eq!(
            *receiver.stored.lock().expect("receiver"),
            vec![1, 2, 3, 4, 5, 6, 7],
            "moved above the receiver's 5, in order"
        );
        assert_eq!(sink.pending(), 0);
        assert_eq!(sink.rejected(), 0, "a conflict is not a refusal");
        // Later observations are numbered after the moved ones.
        sink.record(vec![observation(3)]).await.expect("stored");
        assert_eq!(receiver.stored.lock().expect("receiver").last(), Some(&8));
        assert_eq!(sink.sequence(), (None, 9));
    }

    #[test]
    fn the_sink_refuses_unusable_coordinates_and_never_renders_its_token() {
        assert!(IngestBufferSink::new("not a url", "t".into(), 1).is_err());
        assert!(IngestBufferSink::new("file:///tmp/x", "t".into(), 1).is_err());
        assert!(IngestBufferSink::new("http://127.0.0.1:1/api/v1", "  ".into(), 1).is_err());
        let sink = IngestBufferSink::new(
            "http://127.0.0.1:1/api/v1/",
            "invented-secret-token".into(),
            1,
        )
        .expect("sink");
        let rendered = format!("{sink:?}");
        assert!(!rendered.contains("invented-secret-token"), "{rendered}");
        assert!(
            rendered.contains("http://127.0.0.1:1/api/v1/account-limits/observations:batch"),
            "{rendered}"
        );
    }

    #[test]
    fn an_upload_carries_the_window_and_never_the_device() {
        let upload = observation_upload(7, &observation(9));
        let json = serde_json::to_value(&upload).expect("json");
        assert_eq!(json["local_seq"], 7);
        assert_eq!(json["account_id"], "claude:work-fixture");
        assert_eq!(json["window_kind"], "rolling_5h");
        assert_eq!(json["reset_basis"], "absolute");
        assert!(json.get("device_id").is_none(), "{json}");
    }
}
