// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account handoff a recording producer numbers into its session's event
//! stream (FM2 Spec Changes records 20 and 22; `specs/Persistent-Agents.md`
//! § Seeding a session, "A seeded parent's history exposure").
//!
//! A session launched on this machine is recorded by a producer (the
//! recorder's daemon projection, the passthrough recorder's forwarder, the
//! Harbor ACP client) that numbers its events and sends them to the daemon,
//! which writes them into the session's `events.ahr` and uploads the same
//! numbered frames to a server. The account handoff is numbered here, in that
//! stream, at the refresh points of [`AccountHandoffRefresh`], so the
//! daemon's recording, the uploaded copy and a migration's flush all carry it
//! and the uploader's gapless numbering is untouched.
//!
//! The handoff is read from the session's row in this machine's daemon
//! database, where the launch, the proxy's account switches and data-source
//! reads record the affinity from their own processes. The database is
//! opened once per session, read-only, by a reader thread of its own; each
//! read is one point read of the row, which under SQLite's WAL journal does
//! not wait for a writer (<https://www.sqlite.org/wal.html>). It happens only
//! at a refresh point (a submitted input, a tool result, a turn's end, an
//! account-bearing lifecycle event), never per terminal byte. A producer that
//! numbers events synchronously waits for that read
//! ([`ProducerAccountHandoff::refresh_blocking`], bounded by
//! [`ROW_READ_TIMEOUT`]); an async one awaits it
//! ([`ProducerAccountHandoff::refresh`]).
//!
//! A failed read is logged with the session id, and the rule is applied to
//! the affinity last read: a handoff that has not been written yet is still
//! written, and a change made since the last successful read waits for the
//! next one, so a failed read can leave a stale handoff in the recording
//! until a later read succeeds. A session whose row the producer cannot read
//! at all (no daemon database, no row) gets no handoff, and record 22 then
//! refuses a seed from its recording and a migration of it.

use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::SessionAccountAffinity;
use ah_rest_api_contract::{
    AccountHandoffRefresh, AccountHandoffWrites, SessionEvent, SwitchOsAccountHandoff,
};
use tracing::{debug, warn};

/// How long a producer waits for one read of the session's row.
pub const ROW_READ_TIMEOUT: Duration = Duration::from_secs(2);

type RowRead = Result<Option<SessionAccountAffinity>, String>;

enum Reply {
    Blocking(std::sync::mpsc::SyncSender<RowRead>),
    Async(tokio::sync::oneshot::Sender<RowRead>),
}

/// The reader thread of one session's row: it opens the daemon database once,
/// read-only, and answers each request with one point read.
struct RowReader {
    requests: std::sync::mpsc::Sender<Reply>,
}

impl RowReader {
    fn spawn(
        session_id: String,
        daemon_db: PathBuf,
        registry: Option<std::sync::Arc<dyn crate::session_registry_reader::RegistryReader>>,
    ) -> std::io::Result<Self> {
        let (requests, received) = std::sync::mpsc::channel::<Reply>();
        std::thread::Builder::new()
            .name("ah-account-handoff-row".to_string())
            .spawn(move || {
                // A runtime of its own: the producer's may be single-threaded,
                // or it may be the caller that waits.
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => Some(runtime),
                    Err(error) => {
                        warn!(session_id, %error, "no runtime to read the session's row for its account handoff");
                        None
                    }
                };
                let mut pool: Option<ah_local_db::AnyPool> = None;
                while let Ok(reply) = received.recv() {
                    let read = match runtime.as_ref() {
                        Some(runtime) => runtime.block_on(read_row(
                            &mut pool,
                            &daemon_db,
                            registry.as_deref(),
                            &session_id,
                        )),
                        None => Err("no runtime to read the row".to_string()),
                    };
                    match reply {
                        Reply::Blocking(sender) => {
                            let _ = sender.send(read);
                        }
                        Reply::Async(sender) => {
                            let _ = sender.send(read);
                        }
                    }
                }
            })?;
        Ok(Self { requests })
    }

    fn read_blocking(&self) -> RowRead {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        self.requests
            .send(Reply::Blocking(sender))
            .map_err(|_| "the row reader stopped".to_string())?;
        receiver.recv_timeout(ROW_READ_TIMEOUT).map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => {
                format!("the read took longer than {ROW_READ_TIMEOUT:?}")
            }
            std::sync::mpsc::RecvTimeoutError::Disconnected => "the row reader stopped".to_string(),
        })?
    }

    async fn read(&self) -> RowRead {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.requests
            .send(Reply::Async(sender))
            .map_err(|_| "the row reader stopped".to_string())?;
        match tokio::time::timeout(ROW_READ_TIMEOUT, receiver).await {
            Ok(Ok(read)) => read,
            Ok(Err(_)) => Err("the row reader stopped".to_string()),
            Err(_) => Err(format!("the read took longer than {ROW_READ_TIMEOUT:?}")),
        }
    }
}

/// One read of `session_id`'s affinity: through the daemon on a hub whose
/// state is in PostgreSQL (`registry`; `daemon.sqlite` holds no registry
/// there and is never opened), else from the file, opening it on the first.
async fn read_row(
    pool: &mut Option<ah_local_db::AnyPool>,
    daemon_db: &std::path::Path,
    registry: Option<&dyn crate::session_registry_reader::RegistryReader>,
    session_id: &str,
) -> RowRead {
    if let Some(registry) = registry {
        let value = registry
            .read(
                &ah_core::session_registry_wire::RegistryOp::AccountAffinity {
                    session_id: session_id.to_string(),
                },
            )
            .await?;
        return serde_json::from_value::<Option<SessionAccountAffinity>>(value)
            .map_err(|error| format!("the daemon's answer did not decode: {error}"));
    }
    if pool.is_none() {
        let opened = ah_local_db::connection::open_sqlite_read_only_with_max(daemon_db, 1)
            .await
            .map_err(|error| {
                format!(
                    "cannot open the daemon database {}: {error}",
                    daemon_db.display()
                )
            })?;
        *pool = Some(opened);
    }
    let Some(pool) = pool.as_ref() else {
        return Err("the daemon database is not open".to_string());
    };
    let tenant = ah_local_db::TenantContext::default();
    ah_local_db::SessionStore::new(pool, &tenant)
        .account_affinity(session_id)
        .await
        .map_err(|error| error.to_string())
}

/// A handoff decided for an event: numbered before or after it.
#[derive(Debug, Clone)]
pub struct PendingHandoff {
    /// Before the event ([`AccountHandoffRefresh::Before`]) or after it.
    pub before: bool,
    /// The `SessionAccountHandoff` event to number.
    pub event: SessionEvent,
    handoff: SwitchOsAccountHandoff,
}

impl PendingHandoff {
    /// `event` and the handoff `pending` decided for it, in the order they
    /// are numbered; each handoff comes paired with its [`PendingHandoff`],
    /// which the producer passes to [`ProducerAccountHandoff::numbered`] once
    /// the handoff is in the stream, and `event` with `None`.
    #[must_use]
    pub fn in_order(
        pending: Option<Self>,
        event: SessionEvent,
    ) -> Vec<(SessionEvent, Option<Self>)> {
        match pending {
            Some(pending) if pending.before => {
                vec![(pending.event.clone(), Some(pending)), (event, None)]
            }
            Some(pending) => vec![(event, None), (pending.event.clone(), Some(pending))],
            None => vec![(event, None)],
        }
    }
}

/// The account handoff of one session's producer: the rule
/// ([`AccountHandoffRefresh`], [`AccountHandoffWrites`]) over reads of the
/// session's row in the daemon database.
pub struct ProducerAccountHandoff {
    session_id: String,
    reader: Option<RowReader>,
    writes: AccountHandoffWrites,
    /// The affinity of the last successful read, which a failed read falls
    /// back on.
    last_read: Option<SessionAccountAffinity>,
}

impl std::fmt::Debug for ProducerAccountHandoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProducerAccountHandoff")
            .field("session_id", &self.session_id)
            .field("reads", &self.reader.is_some())
            .finish_non_exhaustive()
    }
}

impl ProducerAccountHandoff {
    /// The handoff of `session_id`, read from the daemon database at
    /// `daemon_db`. `None`, or a thread that cannot be started, gives a
    /// producer that writes no handoff (logged).
    #[must_use]
    pub fn for_daemon_database(session_id: &str, daemon_db: Option<PathBuf>) -> Self {
        // On a hub whose state is in PostgreSQL the row is the daemon's to
        // read (`specs/Auto-Daemonization.md` § "Work that runs once per
        // host", the registry's other readers).
        let registry = daemon_db
            .as_deref()
            .filter(|path| crate::session_registry_reader::registry_is_the_daemons(path))
            .map(|path| {
                std::sync::Arc::new(
                    crate::session_registry_reader::DaemonRegistryReader::for_database(
                        path,
                        ROW_READ_TIMEOUT,
                    ),
                )
                    as std::sync::Arc<dyn crate::session_registry_reader::RegistryReader>
            });
        Self::with_registry(session_id, daemon_db, registry)
    }

    /// [`Self::for_daemon_database`] reading the row through `registry` when
    /// given (a hub's daemon, or a test's), else from the file.
    #[doc(hidden)]
    #[must_use]
    pub fn with_registry(
        session_id: &str,
        daemon_db: Option<PathBuf>,
        registry: Option<std::sync::Arc<dyn crate::session_registry_reader::RegistryReader>>,
    ) -> Self {
        let reader = match daemon_db {
            Some(path) => match RowReader::spawn(session_id.to_string(), path, registry) {
                Ok(reader) => Some(reader),
                Err(error) => {
                    warn!(session_id, %error, "cannot start the reader of the session's row; its recording carries no account handoff");
                    None
                }
            },
            None => {
                warn!(
                    session_id,
                    "no daemon database to read the session's row from; its recording carries no account handoff"
                );
                None
            }
        };
        Self {
            session_id: session_id.to_string(),
            reader,
            writes: AccountHandoffWrites::default(),
            last_read: None,
        }
    }

    /// [`Self::for_daemon_database`] at this process's daemon database
    /// (`AH_DAEMON_DB_PATH`, else `AH_HOME`, else the default location),
    /// resolved now, while the launch's environment still names it.
    #[must_use]
    pub fn from_environment(session_id: &str) -> Self {
        Self::for_daemon_database(
            session_id,
            ah_local_db::Database::default_daemon_path().ok(),
        )
    }

    /// A producer that writes no handoff (a test's stand-in).
    #[must_use]
    pub fn disabled(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            reader: None,
            writes: AccountHandoffWrites::default(),
            last_read: None,
        }
    }

    /// The handoff to number with `event`, waiting (at most
    /// [`ROW_READ_TIMEOUT`]) for the row when `event` is a refresh point. For
    /// a producer that numbers events synchronously.
    pub fn refresh_blocking(&mut self, event: &SessionEvent) -> Option<PendingHandoff> {
        let refresh = self.refresh_of(event)?;
        let read = self.reader.as_ref().map(RowReader::read_blocking);
        self.decide(refresh, read)
    }

    /// [`Self::refresh_blocking`] for an async producer.
    pub async fn refresh(&mut self, event: &SessionEvent) -> Option<PendingHandoff> {
        let refresh = self.refresh_of(event)?;
        let read = match self.reader.as_ref() {
            Some(reader) => Some(reader.read().await),
            None => None,
        };
        self.decide(refresh, read)
    }

    /// Note that `pending` was numbered into the stream (a producer that
    /// drops an event for backpressure does not call it, so the handoff is
    /// written again at the next refresh point).
    pub fn numbered(&self, pending: PendingHandoff) {
        self.writes.written(&self.session_id, pending.handoff);
    }

    fn refresh_of(&self, event: &SessionEvent) -> Option<AccountHandoffRefresh> {
        match AccountHandoffRefresh::of(event) {
            AccountHandoffRefresh::Forget => {
                self.writes.forget(&self.session_id);
                None
            }
            refresh if refresh.reads_the_row() => Some(refresh),
            _ => None,
        }
    }

    fn decide(
        &mut self,
        refresh: AccountHandoffRefresh,
        read: Option<RowRead>,
    ) -> Option<PendingHandoff> {
        let affinity = match read? {
            Ok(Some(affinity)) => {
                self.last_read = Some(affinity.clone());
                affinity
            }
            Ok(None) => {
                debug!(session_id = %self.session_id, "the daemon database has no row for the session; no account handoff");
                return None;
            }
            Err(error) => {
                warn!(session_id = %self.session_id, %error, "could not read the session's row for its account handoff; the affinity last read stands");
                self.last_read.clone()?
            }
        };
        let at_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        let (event, handoff) = self.writes.changed(&self.session_id, &affinity, at_ms)?;
        Some(PendingHandoff {
            before: refresh == AccountHandoffRefresh::Before,
            event,
            handoff,
        })
    }
}
