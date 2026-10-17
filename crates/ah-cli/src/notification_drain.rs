// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **drain endpoint** a sandboxed agent's notification hook drains its
//! session's queue through (`specs/Agent-Notification-Channel.md` § "The drain
//! endpoint"; milestone M4).
//!
//! ## Why it exists
//!
//! `ah agent notification-hook` hands the agent the events its session has
//! not yet been given, at most [`MAX_EVENTS_PER_DELIVERY`] per run, through the
//! queue's persisted per-reader cursor
//! ([`AgentEventQueue::drain_for_reader`]). Advancing that cursor is a
//! **write** to the daemon database, and the hook runs inside the agent's
//! sandbox with the agent's privileges. In the static Linux posture every write
//! outside the workspace and `mount_rw` is denied
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1), so the drain
//! failed and every hook run answered `{}`: no hook delivery at all.
//!
//! Granting the agent write access to the database is not the fix. A database
//! path is a read-write handle to every session's ledger, so a sandboxed agent
//! holding one could drain, advance or rewrite another session's queue. This
//! endpoint is the narrow alternative, shaped like the supervisor channel's
//! append-only endpoint ([`crate::supervisor_notify`]): a Unix socket bound
//! **outside** the sandbox by the process that builds it, whose whole capability
//! is "drain *this* session's queue once".
//!
//! ## The capability, stated exactly
//!
//! Everything the endpoint acts on is fixed when it is bound
//! ([`NotificationDrainScope`]) and cannot be named in a request:
//!
//!   * the **session** is the one the launch was given;
//!   * the **organization** is the launch's, and the session is resolved within
//!     it, so a session id belonging to another organization drains nothing;
//!   * the **database** is the one the launcher resolved before it scrubbed
//!     `AH_HOME`/`AH_DAEMON_DB_PATH` from the agent;
//!   * the **reader** is the hook's ([`HOOK_READER`]) and the batch bound is
//!     [`MAX_EVENTS_PER_DELIVERY`].
//!
//! A request ([`DrainRequest`]) carries only the protocol version, and
//! `deny_unknown_fields` refuses any key that would try to name a session, an
//! organization, a database, a reader or a limit. What a holder can do: take the
//! next batch of its own session's events. What it cannot do: read another
//! session's queue, see an event twice, append, retract, rewind its cursor or
//! reach any other table.
//!
//! **At most once.** The drain runs on the trusted side through the same
//! transactional cursor the direct path uses, so a batch is marked delivered
//! when it is handed out. Answers are additionally serialized per endpoint, so
//! two tool calls running the hook in parallel split the queue between them
//! rather than contending on the database. The hook and this endpoint advance
//! the **same** cursor, so mixing the two routes cannot duplicate an event.
//!
//! **Bounded against its peer.** The peer is the untrusted agent, so a request
//! is limited to [`MAX_REQUEST_BYTES`], a connection that says nothing is
//! dropped after [`REQUEST_READ_DEADLINE`] (on its own task, so it never holds
//! the endpoint), at most
//! [`MAX_CONCURRENT_CONNECTIONS`](crate::line_endpoint::MAX_CONCURRENT_CONNECTIONS)
//! connections are held at once (further peers wait to be accepted, in
//! arrival order), and exactly one request is answered per connection. Those
//! bounds, the private directory and the serialized answers live in the
//! serving half shared with the supervisor endpoint ([`crate::line_endpoint`]).
//!
//! ## Hosted by the launcher that builds the sandbox
//!
//! The endpoint only helps if its host is **outside** the sandbox whose policy
//! denies the write, so it is bound by whichever process builds that sandbox
//! and outlives the agent in it:
//!
//!   * **`ah sandbox`** (the only launcher of the static posture: `ah sandbox
//!     --mode static -- ah agent start|codex|gemini …`, and the daemon's
//!     sandbox jobs, which re-enter it). When the workload runs as a known
//!     session it binds an endpoint for it ([`sandbox_drain_scope`]), carries
//!     the socket's directory in read-only, and hands it to the workload as
//!     [`ENV_NOTIFICATION_DRAIN_SOCKET`] / [`ENV_NOTIFICATION_DRAIN_SESSION_ID`].
//!     The nested `ah agent start` — itself inside the sandbox, where an
//!     endpoint of its own would be denied the same write — reuses it
//!     ([`inherited_endpoint`]) when it is scoped to its own session.
//!   * **`ah agent start`'s Linux local-sandbox arm**, when no enclosing
//!     launcher handed it one: it binds its own before installing the hook.
//!
//! Either way the socket path goes into the hook's install-time binding, the
//! directory is carried into the sandbox read-only, and the endpoint is
//! dropped — closing the socket and removing its directory — when its host's
//! launch returns. It is used in both the dynamic and the static posture: one
//! route keeps the hook's behaviour independent of the posture, and the hook
//! never writes the ledger from inside any sandbox.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_agents::notification_capability::{
    HOOK_READER, HookNotice, MAX_EVENTS_PER_DELIVERY, NoticeTrust,
};
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, AgentSessionRecords, NotificationEvent, NotificationStore,
    SqliteAgentSessionRecords, Trust,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The wire version. A request that does not carry exactly this is refused
/// rather than interpreted.
pub const PROTOCOL_VERSION: u32 = 1;

/// The most a request may be. A request is one small JSON object, so anything
/// larger is a mistake or an attempt to make the trusted side buffer for an
/// untrusted peer.
pub const MAX_REQUEST_BYTES: u64 = 4 * 1024;

/// The most an answer may be, as read by the hook. Eight events with their
/// summaries fit in a small fraction of this; the bound keeps a confused
/// endpoint from making the hook buffer without limit.
pub const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// How long a peer that has connected has to send its request line. The hook
/// writes its request immediately after connecting, so anything near this is
/// a peer that is not going to send one.
pub const REQUEST_READ_DEADLINE: Duration = Duration::from_secs(10);

/// The longest the hook waits for the endpoint, end to end. The hook runs in
/// the agent's tool loop and must never stall a tool call on a wedged
/// endpoint; past this bound it delivers nothing and the events wait.
pub const CLIENT_DEADLINE: Duration = Duration::from_secs(10);

/// One request: "the next batch, please". Nothing in it can choose a queue.
///
/// `deny_unknown_fields` is load-bearing: the fields a holder of this endpoint
/// may *not* set — session, organization, database, reader, limit — are absent
/// by construction, and refusing an unknown key keeps a future addition from
/// being silently accepted by an older endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrainRequest {
    /// Must equal [`PROTOCOL_VERSION`].
    pub protocol: u32,
}

impl DrainRequest {
    /// The request this build speaks.
    #[must_use]
    pub fn current() -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
        }
    }
}

/// What the endpoint answers. One JSON object, one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum DrainResponse {
    /// The batch handed to this request; it is already marked delivered.
    Drained {
        /// The session the endpoint is scoped to, for the hook's own log.
        session_id: String,
        /// The events, oldest first, at most [`MAX_EVENTS_PER_DELIVERY`].
        notices: Vec<HookNotice>,
        /// How many further events wait for the next drain.
        remaining: usize,
    },
    /// The request was not served, and why. Nothing was drained.
    Refused {
        /// The substrate's reason, for the hook's log.
        reason: String,
    },
}

/// What one drain of a session's queue found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueDrain {
    /// The database file does not exist, so there is no queue to drain.
    NoDatabase,
    /// No session of that id exists in the organization.
    NoSuchSession,
    /// The batch handed over (possibly empty), already marked delivered.
    Drained {
        /// The session's id, as its record spells it.
        session_id: String,
        /// The events, oldest first.
        notices: Vec<HookNotice>,
        /// How many further events wait for the next drain.
        remaining: usize,
    },
}

/// Drain the next batch of `session_id`'s queue for the hook reader: resolve
/// the session within `org_id`, then take at most [`MAX_EVENTS_PER_DELIVERY`]
/// events through the persisted cursor, which is read and advanced in one write
/// transaction.
///
/// The one implementation of the drain, shared by the hook's direct route and
/// by the endpoint, so the two routes cannot disagree about scoping, the
/// cursor or the bound.
///
/// # Errors
///
/// Returns an error when the store cannot be opened, the session record
/// cannot be read, or the drain transaction fails (for example because the
/// database is read-only to the caller).
pub async fn drain_session_queue(
    database: &Path,
    org_id: &str,
    session_id: &str,
) -> Result<QueueDrain> {
    if !database.exists() {
        return Ok(QueueDrain::NoDatabase);
    }
    // `open_at_url` migrates idempotently, as the producers' path does
    // (`session_progress`): the drain writes its cursor, so it may be the first
    // writer on a database a pre-0004 binary created. The file exists (checked
    // above), so nothing is conjured.
    let store = NotificationStore::open_at_url(&format!("sqlite:{}", database.display()))
        .await
        .with_context(|| {
            format!(
                "could not open the notification store at {}",
                database.display()
            )
        })?;
    let records = SqliteAgentSessionRecords::new(store.pool().clone());
    let Some(target) = records
        .resolve_within_org(org_id, session_id)
        .await
        .context("could not resolve the session record")?
    else {
        return Ok(QueueDrain::NoSuchSession);
    };
    // A reader appends nothing; an empty allowlist makes that structural.
    let queue = AgentEventQueue::new(store.pool().clone(), AdmissionAllowlist::new());
    let drained = queue
        .drain_for_reader(
            &target.org_id,
            &target.session_id,
            HOOK_READER,
            MAX_EVENTS_PER_DELIVERY,
        )
        .await
        .context("could not drain the session's notification queue")?;
    Ok(QueueDrain::Drained {
        session_id: target.session_id,
        notices: drained.events.iter().map(notice_of).collect(),
        remaining: drained.remaining,
    })
}

/// The hook's projection of one queued event.
fn notice_of(event: &NotificationEvent) -> HookNotice {
    HookNotice {
        id: event.id,
        kind: event.kind.as_str().to_string(),
        severity: event.severity.as_str().to_string(),
        source: event.source.clone(),
        summary: event.summary.clone(),
        follow_up: event.follow_up.clone(),
        trust: match event.trust {
            Trust::Substrate => NoticeTrust::Substrate,
            Trust::External => NoticeTrust::External,
        },
        retracted: event.retracted,
        supersedes: event.supersedes,
    }
}

/// Everything one endpoint is scoped to, fixed when it is bound.
#[derive(Debug, Clone)]
pub struct NotificationDrainScope {
    /// The only session whose queue this endpoint drains.
    pub session_id: String,
    /// The organization the session is resolved within.
    pub org_id: String,
    /// The daemon database holding the session record and its queue.
    pub database: PathBuf,
}

impl NotificationDrainScope {
    /// Answer one request line.
    ///
    /// Infallible by design: every failure is a [`DrainResponse::Refused`],
    /// logged here on the trusted side, so the hook can log why it delivered
    /// nothing and still answer its agent with the no-op output.
    pub async fn answer(&self, line: &str) -> DrainResponse {
        let refuse = |reason: String| {
            tracing::warn!(
                component = "ah-cli",
                operation = "notification_drain",
                session_id = %self.session_id,
                "refused a notification drain request: {reason}"
            );
            DrainResponse::Refused { reason }
        };
        let request: DrainRequest = match serde_json::from_str(line.trim()) {
            Ok(request) => request,
            Err(error) => {
                return refuse(format!(
                    "the notification drain endpoint admits one JSON object per line, in the \
                     shape it documents, and this was not one: {error}"
                ));
            }
        };
        if request.protocol != PROTOCOL_VERSION {
            return refuse(format!(
                "this endpoint speaks protocol {PROTOCOL_VERSION} and the request announced {}",
                request.protocol
            ));
        }
        match drain_session_queue(&self.database, &self.org_id, &self.session_id).await {
            Ok(QueueDrain::Drained {
                session_id,
                notices,
                remaining,
            }) => {
                if !notices.is_empty() {
                    tracing::debug!(
                        component = "ah-cli",
                        operation = "notification_drain",
                        session_id = %session_id,
                        delivered = ?notices.iter().map(|notice| notice.id).collect::<Vec<_>>(),
                        remaining,
                        "drained a notification batch for the session's hook"
                    );
                }
                DrainResponse::Drained {
                    session_id,
                    notices,
                    remaining,
                }
            }
            Ok(QueueDrain::NoDatabase) => refuse(format!(
                "the session database at {} does not exist",
                self.database.display()
            )),
            Ok(QueueDrain::NoSuchSession) => refuse(format!(
                "the session this endpoint is bound to is not recorded in organization {}",
                self.org_id
            )),
            Err(error) => refuse(format!("the drain failed: {error:#}")),
        }
    }
}

/// The drain endpoint's behaviour on the shared capability-endpoint server
/// ([`crate::line_endpoint`]), which owns the private directory, the size and
/// time bounds, the serialized answers and the one-request-per-connection
/// rule.
impl crate::line_endpoint::LineAnswerer for NotificationDrainScope {
    type Response = DrainResponse;

    fn answer<'a>(
        &'a self,
        line: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Self::Response> + Send + 'a>> {
        Box::pin(NotificationDrainScope::answer(self, line))
    }
}

/// A bound, serving drain endpoint. Dropping it stops serving and removes the
/// socket together with its private directory.
#[cfg(unix)]
#[must_use = "dropping the endpoint closes the drain channel it was bound for"]
pub struct NotificationDrainEndpoint {
    inner: crate::line_endpoint::LineEndpoint,
    session_id: String,
}

#[cfg(unix)]
impl NotificationDrainEndpoint {
    /// Bind an endpoint for `scope` and start serving it.
    ///
    /// # Errors
    ///
    /// Returns an error when the private directory cannot be allocated or the
    /// socket cannot be bound. A caller treats that as "no endpoint", not as a
    /// failed launch: the hook falls back to the database.
    pub fn bind(scope: NotificationDrainScope) -> Result<Self> {
        let session_id = scope.session_id.clone();
        let org_id = scope.org_id.clone();
        let database = scope.database.clone();
        let inner = crate::line_endpoint::LineEndpoint::bind(
            crate::line_endpoint::LineEndpointNames {
                operation: "notification_drain",
                directory_prefix: "drn-",
                socket_file: "drain.sock",
            },
            crate::line_endpoint::LineLimits {
                max_request_bytes: MAX_REQUEST_BYTES,
                read_deadline: REQUEST_READ_DEADLINE,
                max_connections: crate::line_endpoint::MAX_CONCURRENT_CONNECTIONS,
            },
            scope,
        )?;
        tracing::debug!(
            component = "ah-cli",
            operation = "notification_drain",
            socket = %inner.socket_path().display(),
            session_id = %session_id,
            org_id = %org_id,
            database = %database.display(),
            "bound the session-scoped notification drain endpoint"
        );
        Ok(Self { inner, session_id })
    }

    /// The path a holder connects to.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.inner.socket_path()
    }

    /// The private directory the sandbox has to carry for the socket to be
    /// reachable inside it.
    #[must_use]
    pub fn socket_dir(&self) -> &Path {
        self.inner.socket_dir()
    }

    /// The variables that hand this endpoint to a nested Agent Harbor launch
    /// ([`ENV_NOTIFICATION_DRAIN_SOCKET`], [`ENV_NOTIFICATION_DRAIN_SESSION_ID`]).
    #[must_use]
    pub fn handoff_environment(&self) -> [(&'static str, String); 2] {
        [
            (
                ENV_NOTIFICATION_DRAIN_SOCKET,
                self.socket_path().to_string_lossy().into_owned(),
            ),
            (ENV_NOTIFICATION_DRAIN_SESSION_ID, self.session_id.clone()),
        ]
    }
}

/// The socket of a drain endpoint an **enclosing launcher** bound outside the
/// sandbox this process runs in (`ah sandbox`; module docs, "Hosted by the
/// launcher that builds the sandbox"). Set together with
/// [`ENV_NOTIFICATION_DRAIN_SESSION_ID`]; `ah agent start` reuses the endpoint
/// for a session of that id instead of binding one it could not serve, and
/// scrubs both names from the agent.
pub const ENV_NOTIFICATION_DRAIN_SOCKET: &str = "AH_NOTIFICATION_DRAIN_SOCKET";

/// The environment form of `ah sandbox --session-id`: the session a sandbox's
/// workload is declared to run as. A name nothing exports ambiently, so its
/// presence is always a declaration — a sandbox job's request sets it, and
/// `ah sandbox --via-daemon --session-id` maps the flag into it. `ah sandbox`
/// removes it from the workload and exports the session as `AH_SESSION_ID`
/// instead.
pub const ENV_SANDBOX_SESSION_ID: &str = "AH_SANDBOX_SESSION_ID";

/// The session the endpoint in [`ENV_NOTIFICATION_DRAIN_SOCKET`] is scoped to.
/// A launch reuses the endpoint only for a session of exactly this id; for any
/// other the endpoint would drain the wrong queue, so it is ignored.
pub const ENV_NOTIFICATION_DRAIN_SESSION_ID: &str = "AH_NOTIFICATION_DRAIN_SESSION_ID";

/// The drain endpoint an enclosing launcher handed this process for
/// `session_id`, if any: its socket, when [`ENV_NOTIFICATION_DRAIN_SESSION_ID`]
/// names exactly `session_id` and the socket path is absolute. Reading
/// through `variable` keeps it testable without mutating the environment.
///
/// The pair is a hint, not an authority: the endpoint's scope is fixed on the
/// trusted side, so a forged pair can at most point a hook at an endpoint
/// that drains the session it was bound for.
pub fn inherited_endpoint(
    session_id: &str,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let non_empty = |name: &str| {
        variable(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let scoped_to = non_empty(ENV_NOTIFICATION_DRAIN_SESSION_ID)?;
    let socket = PathBuf::from(non_empty(ENV_NOTIFICATION_DRAIN_SOCKET)?);
    (scoped_to == session_id && socket.is_absolute()).then_some(socket)
}

/// The scope `ah sandbox` binds a drain endpoint for, if any (module docs,
/// "Hosted by the launcher that builds the sandbox").
///
/// The session is the one the sandboxed workload is **declared** to run as —
/// `ah sandbox --session-id` ([`ENV_SANDBOX_SESSION_ID`] for a sandbox job's
/// request) — and never an ambient `AH_SESSION_ID`. An agent session's
/// bootstrap exports `AH_SESSION_ID` into everything it runs, so an ambient
/// value names the *enclosing* agent: hosting an endpoint for it would hand
/// any sandboxed workload a capability to drain that agent's queue. Without a
/// declared session there is no endpoint. Where the organization and the
/// database come from depends on who could have written the launcher's
/// environment:
///
///   * **An interactive launch**: the caller's own environment, the same
///     authority it holds outside the sandbox anyway — `org_flag`, else
///     `default_org` (`AH_TENANT_ID` or the default tenant); `database_flag`,
///     else `default_database` (the daemon database).
///   * **A daemon sandbox job** (the job id variable is set, which the server
///     inserts after the request's own variables): the environment is the
///     REST caller's, so neither is ever read from it. Both come only from the
///     flags the server writes into the launcher's argv from the
///     authenticated job — the tenant and the daemon's own database — and
///     without them there is no endpoint. The session the request names is
///     then resolved within the authenticated tenant only.
pub fn sandbox_drain_scope(
    variable: impl Fn(&str) -> Option<String>,
    session_flag: Option<&str>,
    org_flag: Option<&str>,
    database_flag: Option<&Path>,
    default_org: impl FnOnce() -> String,
    default_database: impl FnOnce() -> Option<PathBuf>,
) -> Option<NotificationDrainScope> {
    let non_empty = |value: Option<String>| {
        value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
    };
    let session_id = non_empty(session_flag.map(str::to_string))?;
    let org_flag = non_empty(org_flag.map(str::to_string));
    let database_flag = database_flag.filter(|path| path.is_absolute()).map(Path::to_path_buf);
    let job = non_empty(variable(ah_rest_server::sandbox_jobs::JOB_ID_ENV)).is_some();
    let (org_id, database) = if job {
        (org_flag?, database_flag?)
    } else {
        (
            org_flag.unwrap_or_else(default_org),
            database_flag.or_else(default_database)?,
        )
    };
    Some(NotificationDrainScope {
        session_id,
        org_id,
        database,
    })
}

/// Why the hook could not get an answer from its endpoint.
#[derive(Debug, thiserror::Error)]
pub enum DrainClientError {
    /// Nothing is listening at the path (the launch that bound it is gone, or
    /// the path is not reachable from here). Nothing was drained, so the
    /// caller may take another route.
    #[error("could not reach the notification drain endpoint at {socket}: {source}")]
    Unreachable {
        /// The endpoint's path.
        socket: PathBuf,
        /// The connect error.
        source: std::io::Error,
    },
    /// The endpoint was reached but the exchange failed or timed out. The
    /// endpoint may have drained a batch, so the caller must not retry by
    /// another route in the same run.
    #[error("the notification drain endpoint at {socket} did not answer: {reason}")]
    Exchange {
        /// The endpoint's path.
        socket: PathBuf,
        /// What went wrong.
        reason: String,
    },
}

/// Ask the endpoint at `socket` for the next batch, bounded by
/// [`CLIENT_DEADLINE`].
///
/// # Errors
///
/// [`DrainClientError::Unreachable`] when the connect fails;
/// [`DrainClientError::Exchange`] for anything after a successful connect. A
/// [`DrainResponse::Refused`] is a response, not an error.
#[cfg(unix)]
pub async fn request_drain(socket: &Path) -> Result<DrainResponse, DrainClientError> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let exchange = |reason: String| DrainClientError::Exchange {
        socket: socket.to_path_buf(),
        reason,
    };
    let stream = match tokio::time::timeout(
        CLIENT_DEADLINE,
        tokio::net::UnixStream::connect(socket),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(source)) => {
            return Err(DrainClientError::Unreachable {
                socket: socket.to_path_buf(),
                source,
            });
        }
        Err(_) => {
            return Err(DrainClientError::Unreachable {
                socket: socket.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("connect did not complete within {CLIENT_DEADLINE:?}"),
                ),
            });
        }
    };
    let conversation = async {
        let (reader, mut writer) = stream.into_split();
        let mut encoded = serde_json::to_string(&DrainRequest::current())
            .map_err(|error| format!("encode the request: {error}"))?;
        encoded.push('\n');
        writer
            .write_all(encoded.as_bytes())
            .await
            .map_err(|error| format!("send the request: {error}"))?;
        writer
            .shutdown()
            .await
            .map_err(|error| format!("close the request half: {error}"))?;
        let mut line = String::new();
        BufReader::new(reader.take(MAX_RESPONSE_BYTES))
            .read_line(&mut line)
            .await
            .map_err(|error| format!("read the answer: {error}"))?;
        // The answer may carry event text, which is never logged; the parse
        // error names only the position and the expectation.
        serde_json::from_str::<DrainResponse>(line.trim()).map_err(|error| {
            format!(
                "the answer ({} bytes) was not one drain response: {error}",
                line.len()
            )
        })
    };
    match tokio::time::timeout(CLIENT_DEADLINE, conversation).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(reason)) => Err(exchange(reason)),
        Err(_) => Err(exchange(format!("no answer within {CLIENT_DEADLINE:?}"))),
    }
}

/// The non-Unix stand-in: nothing binds an endpoint there, so a bound path can
/// only be unreachable.
#[cfg(not(unix))]
pub async fn request_drain(socket: &Path) -> Result<DrainResponse, DrainClientError> {
    Err(DrainClientError::Unreachable {
        socket: socket.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this platform has no Unix sockets, so no drain endpoint can be bound or reached",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request names a protocol version and nothing else — and every key
    /// that could choose a queue is refused rather than ignored.
    ///
    /// Fails if the wire shape grows a field a holder of the endpoint could
    /// use to pick its own session, organization, database, reader or batch
    /// size, which is the one thing a session-scoped capability must not allow.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    fn the_wire_request_admits_no_field_that_chooses_a_queue() {
        let admitted: DrainRequest =
            serde_json::from_str(r#"{"protocol":1}"#).expect("the documented shape must parse");
        assert_eq!(admitted, DrainRequest::current());
        for forbidden in [
            r#"{"protocol":1,"session_id":"ses_other"}"#,
            r#"{"protocol":1,"session":"ses_other"}"#,
            r#"{"protocol":1,"org_id":"other"}"#,
            r#"{"protocol":1,"database":"/tmp/other.sqlite"}"#,
            r#"{"protocol":1,"reader":"monitor"}"#,
            r#"{"protocol":1,"max_events":1000}"#,
        ] {
            assert!(
                serde_json::from_str::<DrainRequest>(forbidden).is_err(),
                "a request must not be able to choose the queue it drains: {forbidden} parsed"
            );
        }
    }

    fn lookup<'a>(variables: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        }
    }

    /// `ah sandbox`'s scope: the workload's session, and an organization and
    /// database from the caller's own environment interactively — but for a
    /// daemon sandbox job, whose environment is the REST caller's request,
    /// only from the flags the server writes into the launcher's argv.
    ///
    /// Fails if a sandbox job's request variables (`AH_TENANT_ID`,
    /// `AH_DAEMON_DB_PATH`, read here through the defaults) can choose the
    /// organization or the database an endpoint drains, which would let a REST
    /// caller drain another tenant's session or point the endpoint at an
    /// arbitrary file; or if an ambient `AH_SESSION_ID` — the enclosing
    /// agent's — becomes the drained session without a declaration.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    fn a_sandbox_job_never_takes_its_drain_scope_from_the_request_environment() {
        let job = ah_rest_server::sandbox_jobs::JOB_ID_ENV;
        let request_org = || "org-from-request".to_string();
        let request_db = || Some(PathBuf::from("/request/chosen.sqlite"));

        // Interactive, with a declared session: the caller's own environment
        // is its own authority for the organization and the database.
        let interactive = sandbox_drain_scope(
            lookup(&[]),
            Some("ses-1"),
            None,
            None,
            request_org,
            request_db,
        )
        .expect("an interactive launch with a declared session binds an endpoint");
        assert_eq!(interactive.session_id, "ses-1");
        assert_eq!(interactive.org_id, "org-from-request");
        assert_eq!(
            interactive.database,
            PathBuf::from("/request/chosen.sqlite")
        );

        // An ambient `AH_SESSION_ID` (the enclosing agent's) is never a
        // declaration, interactively or in a job.
        for variables in [
            &[("AH_SESSION_ID", "ses-enclosing")][..],
            &[("AH_SESSION_ID", "ses-enclosing"), (job, "sbj_1")][..],
        ] {
            assert!(
                sandbox_drain_scope(
                    lookup(variables),
                    None,
                    Some("tenant-authenticated"),
                    Some(Path::new("/srv/ah/daemon.sqlite")),
                    request_org,
                    request_db,
                )
                .is_none(),
                "an ambient AH_SESSION_ID must not be handed into a sandbox as a drain \
                 capability: {variables:?}"
            );
        }

        // A job without the server's flags: no endpoint, never the env.
        assert!(
            sandbox_drain_scope(
                lookup(&[(job, "sbj_1")]),
                Some("ses-1"),
                None,
                None,
                request_org,
                request_db,
            )
            .is_none(),
            "a sandbox job must not fall back to its request environment for the scope"
        );

        // A job with the server's flags: exactly those.
        let scoped = sandbox_drain_scope(
            lookup(&[(job, "sbj_1")]),
            Some("ses-1"),
            Some("tenant-authenticated"),
            Some(Path::new("/srv/ah/daemon.sqlite")),
            request_org,
            request_db,
        )
        .expect("a job with the server's scope binds an endpoint");
        assert_eq!(scoped.org_id, "tenant-authenticated");
        assert_eq!(scoped.database, PathBuf::from("/srv/ah/daemon.sqlite"));
        assert!(
            sandbox_drain_scope(
                lookup(&[(job, "sbj_1")]),
                Some("ses-1"),
                Some("tenant-authenticated"),
                Some(Path::new("relative.sqlite")),
                request_org,
                request_db,
            )
            .is_none(),
            "a relative database is not a scope"
        );
    }

    /// A nested launch reuses a handed-down endpoint only for exactly the
    /// session it is scoped to, and only at an absolute path.
    ///
    /// Fails if `ah agent start` would bind its hook to an endpoint scoped to
    /// a different session — which would deliver that session's events into
    /// this agent.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    fn an_inherited_endpoint_is_reused_only_for_its_own_session() {
        let handed = [
            (
                ENV_NOTIFICATION_DRAIN_SOCKET,
                "/run/user/1/ah/drn-x/drain.sock",
            ),
            (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
        ];
        assert_eq!(
            inherited_endpoint("ses-1", lookup(&handed)),
            Some(PathBuf::from("/run/user/1/ah/drn-x/drain.sock"))
        );
        assert_eq!(inherited_endpoint("ses-2", lookup(&handed)), None);
        assert_eq!(
            inherited_endpoint(
                "ses-1",
                lookup(&[
                    (ENV_NOTIFICATION_DRAIN_SOCKET, "drain.sock"),
                    (ENV_NOTIFICATION_DRAIN_SESSION_ID, "ses-1"),
                ])
            ),
            None,
            "a relative socket path is not reused"
        );
        assert_eq!(
            inherited_endpoint(
                "ses-1",
                lookup(&[(ENV_NOTIFICATION_DRAIN_SOCKET, "/run/x/drain.sock")])
            ),
            None,
            "an endpoint that names no session is not reused"
        );
    }
}
