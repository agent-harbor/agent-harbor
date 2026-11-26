// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session account ledger's writes through the daemon (RA-M1b S3b).
//!
//! While a daemon runs it owns `daemon.sqlite`. The proxy's
//! [`crate::rate_limit_wait::SessionAccountLedger`] sends its five operations
//! (switch the session's account, record a wait, record its end, park, read the
//! governing set) to the daemon's control socket as a `SessionWrite` request
//! whose payload is a [`LedgerRequest`]; the daemon performs it with
//! [`perform`] on its own pool and answers a [`LedgerReply`]. The daemon
//! recognises a ledger payload by its `ledger_version` field.
//!
//! [`LedgerRoute::call`] answers [`Unavailable`] when no daemon runs, when its
//! control socket cannot be dialled, when it predates the request, or when it
//! declines it (another database, another version); the ledger then opens the
//! file itself, as it did before this module existed. A refusal by the
//! daemon's steering gate is not among them (see
//! `issues/2026-11-26-a-sandboxed-peer-the-control-socket-gate-refuses-writes-the-queue-and-session-registry-itself.org`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::{
    AccountLineageReason, DataSourceGovernance, DisjointDataSourcePolicy, RateLimitWaitOutcome,
    SessionAccountEvent,
};
use ah_local_db::{Database, TenantContext, TenantId};
use serde::{Deserialize, Serialize};

/// The protocol version of [`LedgerRequest`].
pub const LEDGER_PROTOCOL_VERSION: u32 = 1;

/// How long the proxy waits for the daemon to perform one ledger write. The
/// write is not retried from the proxy after this: it would wait on the same
/// lock.
pub const LEDGER_CALL_DEADLINE: Duration = Duration::from_secs(20);

/// Whether `payload` is a [`LedgerRequest`] rather than a registry write: the
/// daemon's dispatch.
#[must_use]
pub fn is_ledger_payload(payload: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(payload)
        .ok()
        .is_some_and(|value| value.get("ledger_version").is_some())
}

/// One operation of a session account ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LedgerOp {
    /// Does nothing: whether the daemon performs ledger writes.
    Hello,
    RecordSwitch {
        to_account: String,
        provider: Option<String>,
        reason: AccountLineageReason,
        at_ms: u64,
    },
    GoverningDataSources,
    RecordWaiting {
        wait: SessionAccountEvent,
        at_ms: u64,
    },
    RecordWaitCompleted {
        account: String,
        outcome: RateLimitWaitOutcome,
        at_ms: u64,
    },
    Park {
        wait: SessionAccountEvent,
        at_ms: u64,
    },
}

/// A ledger operation of one session, as the daemon receives it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerRequest {
    /// [`LEDGER_PROTOCOL_VERSION`]; also what tells a ledger payload from a
    /// registry one.
    pub ledger_version: u32,
    /// The database the proxy means. The daemon performs the write only on the
    /// file it owns.
    pub database: PathBuf,
    pub session_id: String,
    pub org_id: Option<String>,
    pub op: LedgerOp,
}

/// What the daemon answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LedgerReply {
    Done,
    /// [`LedgerOp::RecordSwitch`]: the account the session was on.
    Previous(Option<String>),
    /// [`LedgerOp::GoverningDataSources`].
    Sources(Vec<DataSourceGovernance>),
    /// [`LedgerOp::Park`].
    Parked(bool),
    /// The session row refused the switch (`disjoint-data-source-policy`).
    PolicyRefused(DisjointDataSourcePolicy),
    /// The operation failed, or the control socket's gate refused it; the text
    /// of the error. The same shape as the registry reply's `Failed`, so a gate
    /// refusal of either is read as one answer: not performed, and not to be
    /// written directly.
    Failed {
        message: String,
    },
    /// The daemon will not perform this: another database or protocol
    /// version. The proxy writes the file itself.
    Unsupported(String),
}

/// Perform `request` on `database`, which the caller has checked is the file
/// the daemon owns. The daemon's half.
pub async fn perform(request: &LedgerRequest, database: &Database) -> LedgerReply {
    use crate::rate_limit_wait::{SessionAccountLedger, is_data_source_policy_refusal};
    let tenant = match request.org_id.as_deref() {
        Some(org) => match TenantId::new(org) {
            Ok(org) => TenantContext::new(org),
            Err(error) => {
                return LedgerReply::Failed {
                    message: format!("invalid organization id {org:?}: {error}"),
                };
            }
        },
        None => TenantContext::default(),
    };
    let ledger =
        SessionAccountLedger::with_database(database.clone(), tenant, request.session_id.clone());
    let failed = |error: anyhow::Error| LedgerReply::Failed {
        message: format!("{error:#}"),
    };
    match &request.op {
        LedgerOp::Hello => LedgerReply::Done,
        LedgerOp::RecordSwitch {
            to_account,
            provider,
            reason,
            at_ms,
        } => match ledger
            .record_switch_directly(to_account, provider.as_deref(), *reason, *at_ms)
            .await
        {
            Ok(previous) => LedgerReply::Previous(previous),
            Err(error) if is_data_source_policy_refusal(&error) => {
                let policy = error.chain().find_map(|cause| {
                    match cause.downcast_ref::<ah_local_db::Error>() {
                        Some(ah_local_db::Error::DataSourcePolicy(policy)) => Some(policy.clone()),
                        _ => None,
                    }
                });
                match policy {
                    Some(policy) => LedgerReply::PolicyRefused(policy),
                    None => failed(error),
                }
            }
            Err(error) => failed(error),
        },
        LedgerOp::GoverningDataSources => match ledger.governing_data_sources_directly().await {
            Ok(sources) => LedgerReply::Sources(sources),
            Err(error) => failed(error),
        },
        LedgerOp::RecordWaiting { wait, at_ms } => {
            match ledger.record_waiting_directly(wait, *at_ms).await {
                Ok(()) => LedgerReply::Done,
                Err(error) => failed(error),
            }
        }
        LedgerOp::RecordWaitCompleted {
            account,
            outcome,
            at_ms,
        } => match ledger.record_wait_completed_directly(account, *outcome, *at_ms).await {
            Ok(()) => LedgerReply::Done,
            Err(error) => failed(error),
        },
        LedgerOp::Park { wait, at_ms } => match ledger.park_directly(wait, *at_ms).await {
            Ok(parked) => LedgerReply::Parked(parked),
            Err(error) => failed(error),
        },
    }
}

/// The daemon did not perform the write and the proxy should: the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable(pub String);

/// The route to the running daemon for one database.
#[derive(Debug, Clone)]
pub struct LedgerRoute {
    database: PathBuf,
    pid_file: PathBuf,
}

impl LedgerRoute {
    /// A route for `database` to the daemon this process resolves from its
    /// environment (`AH_DAEMON_PID_FILE`, then the default pid file).
    #[must_use]
    pub fn for_database(database: &Path) -> Self {
        Self::new(database, ah_server::paths::resolve_active_pid_file_path())
    }

    /// A route to the daemon named by `pid_file`.
    #[must_use]
    pub fn new(database: &Path, pid_file: PathBuf) -> Self {
        Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            pid_file,
        }
    }

    /// Send `op` of `session_id` to the daemon and return its reply. `Err`
    /// means the daemon did not perform it and the caller writes the file.
    pub async fn call(
        &self,
        session_id: &str,
        org_id: Option<&str>,
        op: LedgerOp,
    ) -> Result<LedgerReply, Unavailable> {
        let socket = match ah_server::pidfile::read_pid_file_opt(&self.pid_file) {
            Ok(Some(pid_file)) if ah_server::pidfile::is_pid_alive(pid_file.pid) => {
                pid_file.control_sock
            }
            Ok(_) => {
                return Err(Unavailable(format!(
                    "no daemon is running (pid file {})",
                    self.pid_file.display()
                )));
            }
            Err(error) => {
                return Err(Unavailable(format!(
                    "the daemon's pid file {} cannot be read: {error:#}",
                    self.pid_file.display()
                )));
            }
        };
        let payload = serde_json::to_vec(&LedgerRequest {
            ledger_version: LEDGER_PROTOCOL_VERSION,
            database: self.database.clone(),
            session_id: session_id.to_string(),
            org_id: org_id.map(str::to_owned),
            op,
        })
        .map_err(|error| Unavailable(format!("encode the ledger write: {error}")))?;
        let stream = ah_ipc::connect(&socket).await.map_err(|error| {
            Unavailable(format!(
                "the daemon's control socket {} cannot be dialled: {error}",
                socket.display()
            ))
        })?;
        let mut stream: ah_ipc::BoxedIpcStream = Box::new(stream);
        let exchange = ah_server::rpc::client::session_write_on_stream(&mut stream, payload);
        let answer = match tokio::time::timeout(LEDGER_CALL_DEADLINE, exchange).await {
            Ok(answer) => answer,
            Err(_elapsed) => {
                return Ok(LedgerReply::Failed {
                    message: format!(
                        "the daemon did not perform the ledger write within {}s: its database is \
                         locked by another writer or is slow; not retried from this process",
                        LEDGER_CALL_DEADLINE.as_secs()
                    ),
                });
            }
        };
        let value = answer.map_err(Unavailable)?;
        match serde_json::from_value::<LedgerReply>(value) {
            Ok(LedgerReply::Unsupported(reason)) => Err(Unavailable(reason)),
            Ok(reply) => Ok(reply),
            Err(error) => Err(Unavailable(format!("decode the daemon's reply: {error}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(database: &Path, op: LedgerOp) -> LedgerRequest {
        LedgerRequest {
            ledger_version: LEDGER_PROTOCOL_VERSION,
            database: database.to_path_buf(),
            session_id: "session-ledger-wire".to_string(),
            org_id: None,
            op,
        }
    }

    /// The daemon tells a ledger payload from a registry one by its version
    /// field, and every operation survives the wire.
    #[test]
    fn a_ledger_request_is_recognised_and_round_trips() {
        let waiting = SessionAccountEvent::SessionWaitingForRateLimitReset {
            account: "claude:work".to_string(),
            provider: Some("anthropic".to_string()),
            limit_window: Some("5h".to_string()),
            reset_at_ms: 1,
            wait_seconds: 60,
            mode: ah_domain_types::RateLimitWaitMode::ParkDormant,
        };
        for op in [
            LedgerOp::Hello,
            LedgerOp::GoverningDataSources,
            LedgerOp::RecordWaiting {
                wait: waiting.clone(),
                at_ms: 2,
            },
            LedgerOp::Park {
                wait: waiting,
                at_ms: 3,
            },
        ] {
            let bytes = serde_json::to_vec(&request(Path::new("/x/daemon.sqlite"), op))
                .expect("a request encodes");
            assert!(is_ledger_payload(&bytes));
            let decoded: LedgerRequest = serde_json::from_slice(&bytes).expect("decodes");
            assert_eq!(decoded.ledger_version, LEDGER_PROTOCOL_VERSION);
        }
        assert!(!is_ledger_payload(br#"{"version":1,"run_id":"r"}"#));
        assert!(!is_ledger_payload(b"not json"));
    }

    /// With no daemon the route says so, and the ledger writes the file.
    #[tokio::test]
    async fn a_route_without_a_daemon_is_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let route = LedgerRoute::new(
            &dir.path().join("daemon.sqlite"),
            dir.path().join("server.pid"),
        );
        let answer = route.call("s", None, LedgerOp::Hello).await;
        assert!(matches!(answer, Err(Unavailable(_))), "{answer:?}");
    }

    /// The daemon's half performs on a database it was given.
    #[tokio::test]
    async fn the_daemons_half_reads_and_declines_nothing_it_owns() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let database = Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .expect("a database");
        assert_eq!(
            perform(&request(&path, LedgerOp::Hello), &database).await,
            LedgerReply::Done
        );
        assert_eq!(
            perform(&request(&path, LedgerOp::GoverningDataSources), &database).await,
            LedgerReply::Sources(Vec::new()),
            "a session with no row has an empty governing set"
        );
    }
}
