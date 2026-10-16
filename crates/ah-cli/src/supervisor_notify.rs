// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **append-only endpoint** a sandboxed sub-session reaches its supervisor
//! through (`specs/Agent-Notification-Channel.md` § "A launched sub-session and
//! its supervisor", milestone M6's third deliverable).
//!
//! ## Why a socket, and why a sibling rather than the existing one
//!
//! A launched sub-session's recipient and the database holding its queue
//! travel as [`crate::session_progress::ENV_SUPERVISOR_SESSION_ID`] and
//! [`crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH`]. That pair
//! reaches a child that merely inherits an environment, and **not** a child the
//! local sandbox launches: `agent::start::build_sandbox_process_environment`
//! builds an untrusted agent's environment from a closed allowlist
//! (`SANDBOX_RUNTIME_PARENT_ENV_VARS` plus four prefixes) and neither name is
//! on it. Since `ah claude`, `ah codex` and `ah review` sandbox by default, the
//! pair alone left the default configuration exactly as silent as before the
//! pair existed
//! (`issues/2026-10-04-the-supervisor-channel-does-not-cross-the-sandbox-env-allowlist.md`).
//!
//! Widening that allowlist was the smaller change and is the wrong one twice
//! over. It hands an untrusted process a read-write handle to the supervisor's
//! whole ledger when what the channel needs is "append one event"; and in
//! `--mode static` the write to that path is default-denied
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1), so the no-op
//! would move rather than disappear. A socket is a capability rather than a
//! path, and `AH_TASK_MANAGER_SOCKET` already demonstrates that one crosses the
//! boundary: the Linux arm bind-mounts its directory into the sandbox.
//!
//! **A sibling endpoint rather than another verb on `AH_NOTIFICATION_SOCKET`**,
//! for three measured reasons rather than a preference:
//!
//!   1. *That socket does not actually survive the sandbox.* It is on the
//!      allowlist, so its **name** arrives — but the recorder allocates it
//!      under the OS temp directory (`agent_launchers::
//!      request_capture_notification_socket`) and the sandbox mounts a private
//!      `/tmp`, with only the sandbox's own mounts carried across. Measured
//!      from inside a default `ah claude` launch: `/tmp` is a fresh private
//!      `tmpfs` holding nothing but the sandbox's own DNS stub files, and the
//!      socket `AH_NOTIFICATION_SOCKET` names is not in it. Nothing
//!      bind-mounts its directory either — the Linux arm mounts the
//!      task-manager socket's and the request-capture output directory, and
//!      that is all. Recorded as
//!      `issues/2026-10-04-the-recorders-notification-socket-does-not-survive-the-sandbox.org`,
//!      because it is a defect in that socket rather than a fact about this
//!      one. An endpoint that works has to be
//!      allocated where the socket allocator puts control-plane endpoints
//!      (`XDG_RUNTIME_DIR`) *and* bind-mounted in, which is a new endpoint's
//!      work either way.
//!   2. *Its lifecycle is request capture's, not a session's.* The recorder
//!      creates it only when transparent request capture is wired up
//!      (`!no_monitoring`, a capture target, the wrapper prerequisites
//!      present); a sub-session that confirms something must be able to say so
//!      in a launch where none of that holds.
//!   3. *Its reader is the recorder,* which has no supervisor channel, no
//!      notification store and no business holding one. Here the reader must be
//!      a process that can still see the supervisor's database — which after
//!      `ah review`'s redirection and `INTERNAL_ENV_VARS`' scrubbing is a
//!      shrinking set.
//!
//! ## The capability, stated exactly
//!
//! One endpoint is bound per sandboxed launch, by the process that *built* that
//! sandbox (`ah agent start`), and it closes when that launch ends. Everything
//! it is scoped to is fixed at bind time and cannot be named in a request:
//!
//!   * the **recipient** is the supervising session the launch was given;
//!   * the **database** is the one the supervisor's monitor reads;
//!   * the **organization** is the launch's;
//!   * the **confirming session** is the session the substrate launched — a
//!     request may repeat it and may not change it;
//!   * the **workspace** the artifact is looked for in is the launch's own, and
//!     a request may narrow it to a descendant and no further.
//!
//! What a holder can do: append one `issue.confirmed`, or retract one, for an
//! artifact *this* process can see on disk; or send a parent-only message through
//! the host's existing cross-agent handler (see `supervisor_message`). The host
//! fixes that message's sender, recipient and upstream at bind time. What the
//! holder cannot do: read any event, address any other session through this
//! endpoint, choose an HTTP URL, reach any other database,
//! attribute a finding to another session, or point the existence check outside
//! the workspace. The substrate's own gate still decides —
//! [`verify_confirmation`] runs **here**, on this side of the boundary, so a
//! request is a claim and never an event.
//!
//! ## What still travels as a path, and when
//!
//! [`crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH`] is not retired,
//! because this endpoint is built out of it: it is how the host of the endpoint
//! learns which ledger to append to. What changed is who may read it. It is a
//! carrier **inside the substrate's own launch chain** — launcher → recorder →
//! `ah agent start` — and the sandbox allowlist keeps it from the untrusted
//! agent, which now gets [`ENV_SUPERVISOR_NOTIFY_SOCKET`] instead.
//!
//! The line that holds is **the Linux local sandbox's**, and stating it any
//! more narrowly was measured wrong twice, so it is stated exactly:
//!
//!   * An agent launched **through the Linux local sandbox** never sees the
//!     path. That arm is the only one that builds the child's environment from
//!     an allowlist, and neither name is on it.
//!   * An agent launched **any other way on Linux** inherits it, and that is
//!     not a widening: such an agent is unsandboxed, so it can read the
//!     supervisor's database by name whatever this channel does. It is *not*
//!     true that no host for an endpoint survives there — `--with-desktop`,
//!     transparent request capture, `cursor-cli`'s piped exec, Codex's
//!     supervised exec and the ACP direct-socket path all spawn and wait, so
//!     `ah agent start` outlives the agent in each. Binding an endpoint there
//!     too would be an improvement; it is not a correction.
//!   * An agent launched through the **macOS or Windows** sandbox inherits it
//!     **while sandboxed**, which is the real gap. Neither arm filters the
//!     environment (macOS `execv`s with this process's `environ`, Windows
//!     hands the job object `std::env::vars()`), and
//!     `agent::start::bind_supervisor_notify_endpoint` is
//!     `#[cfg(target_os = "linux")]`, so there is no endpoint to hand over
//!     instead. Recorded as
//!     `issues/2026-10-04-a-sandboxed-agent-outside-linux-is-handed-the-supervisors-ledger.org`
//!     rather than described as intended.
//!
//! **The two routes are not both live for one producer**, which needed a fix
//! rather than only a claim. `ah agent issue` prefers an endpoint and never
//! falls back from one, so an endpoint inherited from an *enclosing* launch
//! does not merely go unused — it refuses the confirmation for naming a session
//! it is not scoped to, in a configuration where the database route would have
//! worked. The sandbox arm's own `retain` covers only itself, so
//! [`ENV_SUPERVISOR_NOTIFY_SOCKET`] is a member of
//! `agent::start::INTERNAL_ENV_VARS`: every arm scrubs an inherited endpoint,
//! and the one arm that binds one re-adds it afterwards.
//!
//! `ah agent issue` names the route that served each event in its own output,
//! so a reader diagnosing a silent channel can tell which was tried.

use std::path::{Path, PathBuf};

use ah_notification_routing::{
    ArtifactName, ConfirmationClaim, ConfirmationWorkspace, ConfirmedArtifact, verify_confirmation,
    verify_withdrawal,
};
use serde::{Deserialize, Serialize};

/// Environment variable naming the append-only endpoint a launched
/// sub-session publishes its confirmations through.
///
/// Deliberately **not** a member of
/// `agent::start::SANDBOX_RUNTIME_PARENT_ENV_VARS`: the sandbox arm re-adds it
/// explicitly with the endpoint *it* bound, the same way it re-adds
/// `AH_SESSION_ID`. An inherited value from an enclosing launch would name a
/// socket scoped to a different session, so being dropped by the allowlist and
/// replaced is the behaviour that is wanted rather than an accident.
pub const ENV_SUPERVISOR_NOTIFY_SOCKET: &str = "AH_SUPERVISOR_NOTIFY_SOCKET";

/// The wire version. A request that does not carry exactly this is refused
/// rather than interpreted, because the endpoint's whole value is that it
/// admits one bounded shape.
pub const PROTOCOL_VERSION: u32 = 1;

/// The most a request may be. A confirmation is a pointer — three short fields
/// — so anything larger is a mistake or an attempt to make the host of the
/// endpoint buffer for an untrusted peer.
pub const MAX_REQUEST_BYTES: u64 = 16 * 1024;

/// How long a peer that has connected has to send its request line.
///
/// A size bound alone does not bound a peer: a connection that sends *nothing*
/// is within every byte limit there is. Measured against this endpoint before
/// the deadline existed, one such peer held the channel for the rest of the
/// launch, and the holder of this endpoint is the untrusted agent. The bound is
/// generous because a local peer composes its request before it connects
/// ([`request`] writes immediately), so anything near it is a peer that is not
/// going to send one.
pub const REQUEST_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// Which of the two append-only operations a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorNotifyOp {
    /// Append (or coalesce) one `issue.confirmed`.
    Confirm,
    /// Retract a standing `issue.confirmed` whose artifact is gone.
    Withdraw,
}

/// The artifact a request points at, on the wire.
///
/// A separate type from [`ConfirmedArtifact`] on purpose: the names arrive as
/// strings from an untrusted peer and are re-validated through [`ArtifactName`]
/// on this side, so the endpoint never trusts a `ConfirmedArtifact` it did not
/// construct itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireArtifact {
    /// A file under the workspace's `issues/`.
    IssueFile {
        /// The issue's file name.
        file: String,
    },
    /// One `blocking_issues` entry of a structured reviewer report.
    BlockingIssue {
        /// The report's file name.
        report: String,
        /// 1-based index into the report's `blocking_issues` array.
        entry: usize,
    },
    /// The `:executive_summary:` of a milestones file.
    ExecutiveSummary {
        /// The milestones file's name.
        milestone: String,
    },
}

impl WireArtifact {
    /// The wire form of an artifact the CLI already resolved.
    #[must_use]
    pub fn of(artifact: &ConfirmedArtifact) -> Self {
        match artifact {
            ConfirmedArtifact::IssueFile { file } => Self::IssueFile {
                file: file.as_str().to_string(),
            },
            ConfirmedArtifact::BlockingIssue { report, entry } => Self::BlockingIssue {
                report: report.as_str().to_string(),
                entry: *entry,
            },
            ConfirmedArtifact::ExecutiveSummary { milestone } => Self::ExecutiveSummary {
                milestone: milestone.as_str().to_string(),
            },
        }
    }

    /// Re-validate the name and build the substrate's own artifact identity.
    ///
    /// # Errors
    ///
    /// Returns the validation message when the name is not a name over
    /// `[A-Za-z0-9._-]` with the extension its kind requires.
    pub fn resolve(&self) -> Result<ConfirmedArtifact, String> {
        match self {
            Self::IssueFile { file } => Ok(ConfirmedArtifact::IssueFile {
                file: ArtifactName::issue(file.clone()).map_err(|error| error.to_string())?,
            }),
            Self::BlockingIssue { report, entry } => Ok(ConfirmedArtifact::BlockingIssue {
                report: ArtifactName::report(report.clone()).map_err(|error| error.to_string())?,
                entry: *entry,
            }),
            Self::ExecutiveSummary { milestone } => Ok(ConfirmedArtifact::ExecutiveSummary {
                milestone: ArtifactName::milestone(milestone.clone())
                    .map_err(|error| error.to_string())?,
            }),
        }
    }
}

/// One request: a claim, never an event.
///
/// `deny_unknown_fields` is load-bearing rather than tidy. The fields a holder
/// of this endpoint may *not* set — the recipient session, the database, the
/// organization — are absent by construction, and refusing an unknown key is
/// what keeps a future addition from being silently accepted by an older host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupervisorNotifyRequest {
    /// Must equal [`PROTOCOL_VERSION`].
    pub protocol: u32,
    /// Which operation.
    pub op: SupervisorNotifyOp,
    /// What the claim points at. A nested object rather than a flattened one,
    /// because `serde`'s `deny_unknown_fields` — the field that keeps a holder
    /// from naming its own queue — does not apply through `flatten`.
    pub artifact: WireArtifact,
    /// The session the caller says confirmed it.
    ///
    /// Admitted **only** when it equals the session the substrate launched, so
    /// a confirmation cannot be attributed to anyone else. Absent means "the
    /// session the substrate launched", which is what the default resolves to
    /// anyway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirming_session: Option<String>,
    /// The repository root the caller looked in.
    ///
    /// Admitted only when it is the launch's own workspace or a descendant of
    /// it. Absent means the launch's own workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<PathBuf>,
    /// The directory structured reviewer reports are archived in, under the
    /// same containment rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_dir: Option<PathBuf>,
}

/// What the endpoint answers. One JSON object, one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum SupervisorNotifyResponse {
    /// A parent-only message passed through the existing server policy.
    MessageDispatched {
        /// The server's correlated dispatch outcome.
        outcome: crate::agent::command::MessageOutcome,
    },
    /// One `issue.confirmed` was appended or coalesced.
    Published {
        /// The queue it went to.
        recipient_session: String,
        /// The event's id in that queue.
        event_id: u64,
        /// The event's one-line summary, so the caller can print what a reader
        /// will see rather than guessing at it.
        summary: String,
        /// The command the event names.
        follow_up: Option<String>,
    },
    /// A standing confirmation was retracted.
    Retracted {
        /// The queue it was in.
        recipient_session: String,
        /// The entry that was superseded.
        superseded_event_id: u64,
        /// The retraction that supersedes it.
        retraction_event_id: u64,
    },
    /// There was nothing standing to retract.
    NothingStanding {
        /// The queue that was looked in.
        recipient_session: String,
    },
    /// The claim was not admitted, and why.
    Refused {
        /// The substrate's reason, for the caller's own output.
        reason: String,
    },
}

/// The endpoint path this process was launched with, if any.
///
/// A blank value counts as absent, for the same reason a blank session id does:
/// it would name a socket nothing can open.
#[must_use]
pub fn endpoint_from_env() -> Option<PathBuf> {
    std::env::var(ENV_SUPERVISOR_NOTIFY_SOCKET)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Is `candidate` the launch's workspace or inside it?
///
/// Both sides are canonicalized, because the host and the sandbox reach the
/// same workspace through paths that may differ by a symlink, and a lexical
/// comparison would then refuse a legitimate root. A path that cannot be
/// canonicalized does not exist, so it cannot hold the artifact either and is
/// refused by the same rule.
#[must_use]
pub fn within_workspace(root: &Path, candidate: &Path) -> bool {
    let Ok(root) = root.canonicalize() else {
        return false;
    };
    let Ok(candidate) = candidate.canonicalize() else {
        return false;
    };
    candidate.starts_with(&root)
}

/// The workspace an endpoint bound for a launch in `working_dir` looks for
/// artifacts in: the nearest enclosing repository, else the working directory
/// itself.
///
/// The repository root rather than the working directory because `issues/` and
/// `milestones/` are repository-relative and an agent may be working in a
/// subdirectory; the working directory as the fallback because a launch outside
/// any repository still has a workspace, and widening to its parent would be
/// the opposite of what the containment rule is for.
///
/// Walked rather than shelled out to `git rev-parse`, matching
/// `agent::issue`'s own resolution, so a worktree whose `.git` is a file
/// resolves the same way and the lookup costs no process.
#[must_use]
pub fn workspace_root_for(working_dir: &Path) -> PathBuf {
    working_dir
        .ancestors()
        .find(|candidate| candidate.join(".git").exists())
        .map_or_else(|| working_dir.to_path_buf(), Path::to_path_buf)
}

/// Everything one endpoint is scoped to, fixed when it is bound.
#[derive(Debug, Clone)]
pub struct SupervisorNotifyScope {
    /// Upstream fixed by the launcher, never accepted from the sandbox peer.
    pub remote_server: Option<String>,
    /// The session whose queue receives the events.
    pub recipient_session: String,
    /// The database holding that queue — the supervisor's, resolved by the
    /// component whose view of it was still the supervisor's.
    pub database: PathBuf,
    /// The organization the launch runs inside.
    pub org_id: String,
    /// The session the substrate launched: the only session a confirmation
    /// through this endpoint can be attributed to.
    pub confirming_session: String,
    /// The workspace the artifact is looked for in.
    pub workspace_root: PathBuf,
}

impl SupervisorNotifyScope {
    /// Answer one request line.
    ///
    /// Infallible by design: every refusal is a response, because a holder of
    /// this endpoint must learn *why* its confirmation did not publish and the
    /// alternative is the silence this whole mechanism exists to remove.
    pub async fn answer(&self, line: &str) -> SupervisorNotifyResponse {
        let refuse = |reason: String| SupervisorNotifyResponse::Refused { reason };
        if let Ok(request) =
            serde_json::from_str::<crate::supervisor_message::ParentMessageRequest>(line.trim())
        {
            return self.answer_message(request).await;
        }

        let request: SupervisorNotifyRequest = match serde_json::from_str(line.trim()) {
            Ok(request) => request,
            Err(error) => {
                return refuse(format!(
                    "the supervisor notification endpoint admits one JSON object per line, in \
                     the shape it documents, and this was not one: {error}"
                ));
            }
        };
        if request.protocol != PROTOCOL_VERSION {
            return refuse(format!(
                "this endpoint speaks protocol {PROTOCOL_VERSION} and the request announced {}",
                request.protocol
            ));
        }
        let artifact = match request.artifact.resolve() {
            Ok(artifact) => artifact,
            Err(error) => return refuse(error),
        };
        if let Some(claimed) = request.confirming_session.as_deref() {
            if claimed.trim() != self.confirming_session {
                return refuse(format!(
                    "a confirmation through this endpoint is attributed to the session the \
                     substrate launched ({}), and the request named {claimed:?}: an endpoint \
                     scoped to one sub-session cannot report on behalf of another",
                    self.confirming_session,
                ));
            }
        }
        let repo_root = match request.repo_root.as_deref() {
            None => self.workspace_root.clone(),
            Some(requested) if within_workspace(&self.workspace_root, requested) => {
                requested.to_path_buf()
            }
            Some(requested) => {
                return refuse(format!(
                    "the artifact is looked for inside the workspace this launch was given \
                     ({}), and {} is not inside it",
                    self.workspace_root.display(),
                    requested.display(),
                ));
            }
        };
        let reports_dir = match request.reports_dir.as_deref() {
            None => None,
            Some(requested) if within_workspace(&self.workspace_root, requested) => {
                Some(requested.to_path_buf())
            }
            Some(requested) => {
                return refuse(format!(
                    "reviewer reports are read inside the workspace this launch was given \
                     ({}), and {} is not inside it",
                    self.workspace_root.display(),
                    requested.display(),
                ));
            }
        };
        let workspace = ConfirmationWorkspace {
            repo_root: &repo_root,
            reports_dir: reports_dir.as_deref(),
        };

        // THE GATE, on this side of the sandbox boundary. The peer's claim is
        // checked against a filesystem the peer does not choose, so an event is
        // composed only for an artifact the substrate itself can see.
        let Some(channel) = crate::session_progress::ProgressChannel::open(
            &self.database,
            &self.org_id,
            &self.recipient_session,
        )
        .await
        else {
            return refuse(format!(
                "the supervising session's notification store at {} could not be opened, so \
                 nothing was published",
                self.database.display(),
            ));
        };

        match request.op {
            SupervisorNotifyOp::Confirm => {
                let claim = ConfirmationClaim {
                    artifact,
                    confirming_session: self.confirming_session.clone(),
                };
                let confirmation = match verify_confirmation(&workspace, &claim) {
                    Ok(confirmation) => confirmation,
                    Err(refusal) => return refuse(refusal.to_string()),
                };
                match channel.publish_issue_confirmed(&confirmation).await {
                    Ok(event) => SupervisorNotifyResponse::Published {
                        recipient_session: self.recipient_session.clone(),
                        event_id: event.id,
                        summary: event.summary,
                        follow_up: event.follow_up,
                    },
                    Err(error) => refuse(format!("the event was not appended: {error:#}")),
                }
            }
            SupervisorNotifyOp::Withdraw => {
                let withdrawal = match verify_withdrawal(&workspace, &artifact) {
                    Ok(withdrawal) => withdrawal,
                    Err(refusal) => return refuse(refusal.to_string()),
                };
                match channel.withdraw_issue_confirmed(&withdrawal).await {
                    Ok(Some(retraction)) => SupervisorNotifyResponse::Retracted {
                        recipient_session: self.recipient_session.clone(),
                        superseded_event_id: retraction.superseded.id,
                        retraction_event_id: retraction.retraction.id,
                    },
                    Ok(None) => SupervisorNotifyResponse::NothingStanding {
                        recipient_session: self.recipient_session.clone(),
                    },
                    Err(error) => refuse(format!("the retraction was not appended: {error:#}")),
                }
            }
        }
    }
}

#[cfg(unix)]
mod listener {
    use super::{MAX_REQUEST_BYTES, SupervisorNotifyScope};

    use std::path::Path;

    use anyhow::{Context, Result};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tracing::{debug, warn};

    /// A bound, serving endpoint. Dropping it stops serving and removes the
    /// socket together with its private directory.
    ///
    /// The scoped path is held rather than a bare socket file because the
    /// sandbox bind-mounts the **directory**: a shared directory would expose
    /// every other endpoint in it to the launch.
    #[must_use = "dropping the endpoint closes the channel it was bound for"]
    pub struct SupervisorNotifyEndpoint {
        scoped: ah_core::task_manager_wire::ScopedSocketPath,
        serving: tokio::task::JoinHandle<()>,
    }

    impl SupervisorNotifyEndpoint {
        /// Bind an endpoint for `scope` and start serving it.
        ///
        /// # Errors
        ///
        /// Returns an error when the private directory cannot be allocated or
        /// the socket cannot be bound. A caller treats that as "no channel",
        /// not as a failed launch: the agent's work is not the notification.
        pub fn bind(scope: SupervisorNotifyScope) -> Result<Self> {
            let scoped = ah_core::task_manager_wire::ScopedSocketPath::new("sup-", "events.sock")
                .context("allocate the supervisor notification endpoint's directory")?;
            let listener = UnixListener::bind(scoped.path())
                .with_context(|| format!("bind {}", scoped.path().display()))?;
            debug!(
                component = "ah-cli",
                operation = "supervisor_notify",
                socket = %scoped.path().display(),
                recipient_session = %scope.recipient_session,
                confirming_session = %scope.confirming_session,
                database = %scope.database.display(),
                workspace_root = %scope.workspace_root.display(),
                "bound the append-only supervisor notification endpoint"
            );
            let serving = tokio::spawn(serve(listener, scope));
            Ok(Self { scoped, serving })
        }

        /// The path a holder connects to.
        #[must_use]
        pub fn socket_path(&self) -> &Path {
            self.scoped.path()
        }

        /// The private directory the sandbox has to bind-mount for the socket
        /// to be reachable inside it.
        #[must_use]
        pub fn socket_dir(&self) -> &Path {
            self.scoped.path().parent().unwrap_or_else(|| Path::new("/"))
        }
    }

    impl Drop for SupervisorNotifyEndpoint {
        fn drop(&mut self) {
            self.serving.abort();
        }
    }

    async fn serve(listener: UnixListener, scope: SupervisorNotifyScope) {
        // A peer is **read** on a task of its own and **answered** one at a
        // time. The two are separated deliberately, because they are bounded by
        // different things. Answering is serialized so the coalescing a
        // re-confirmation relies on is decided by the store rather than by a
        // race between two handlers — the load is one or two requests per
        // sub-session, so nothing is lost by it. Reading is not, because a peer
        // that connects and sends nothing is within every size bound there is,
        // and with the read on the accept loop it held the whole channel for
        // the rest of the launch: measured, and the holder of this endpoint is
        // the untrusted agent.
        let scope = std::sync::Arc::new(scope);
        let answering = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let scope = std::sync::Arc::clone(&scope);
                    let answering = std::sync::Arc::clone(&answering);
                    tokio::spawn(async move {
                        if let Err(error) = answer_one(stream, &scope, &answering).await {
                            warn!(
                                component = "ah-cli",
                                operation = "supervisor_notify",
                                "a supervisor notification request could not be served: {error:#}"
                            );
                        }
                    });
                }
                Err(error) => {
                    warn!(
                        component = "ah-cli",
                        operation = "supervisor_notify",
                        "the supervisor notification endpoint stopped accepting: {error:#}"
                    );
                    return;
                }
            }
        }
    }

    /// One request, one response, one connection.
    ///
    /// Bounded three ways, because an untrusted peer holds the other end: at
    /// most [`MAX_REQUEST_BYTES`] are read, at most [`REQUEST_READ_DEADLINE`]
    /// is spent waiting for them, and exactly **one** line is served however
    /// many arrive — a second request on one connection is not answered and
    /// cannot publish. `answering` serializes the answers alone; see
    /// [`serve`].
    async fn answer_one(
        stream: UnixStream,
        scope: &SupervisorNotifyScope,
        answering: &tokio::sync::Mutex<()>,
    ) -> Result<()> {
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader.take(MAX_REQUEST_BYTES));
        let mut line = String::new();
        match tokio::time::timeout(super::REQUEST_READ_DEADLINE, reader.read_line(&mut line)).await
        {
            Ok(read) => {
                read.context("read the request line")?;
            }
            Err(_) => {
                anyhow::bail!(
                    "a peer connected and sent no request within {:?}; the connection was \
                     dropped",
                    super::REQUEST_READ_DEADLINE
                );
            }
        }
        let response = {
            let _serialized = answering.lock().await;
            scope.answer(&line).await
        };
        let mut encoded = serde_json::to_string(&response).context("encode the response")?;
        encoded.push('\n');
        writer.write_all(encoded.as_bytes()).await.context("write the response")?;
        writer.flush().await.context("flush the response")?;
        Ok(())
    }
}

#[cfg(unix)]
pub use listener::SupervisorNotifyEndpoint;

/// Send one request to the endpoint at `socket` and read its answer.
///
/// # Errors
///
/// Returns an error when the endpoint cannot be reached or does not answer with
/// one JSON object. A *refusal* is not an error here: it is a response, and the
/// caller decides what a refusal means for its own exit status.
#[cfg(unix)]
pub async fn request(
    socket: &Path,
    request: &impl Serialize,
) -> anyhow::Result<SupervisorNotifyResponse> {
    use anyhow::Context;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let stream = tokio::net::UnixStream::connect(socket).await.with_context(|| {
        format!(
            "could not reach the supervisor notification endpoint at {}",
            socket.display()
        )
    })?;
    let (reader, mut writer) = stream.into_split();
    let mut encoded = serde_json::to_string(request).context("encode the request")?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await.context("send the request")?;
    writer.flush().await.context("flush the request")?;
    writer.shutdown().await.context("close the request half")?;
    let mut line = String::new();
    BufReader::new(reader.take(MAX_REQUEST_BYTES))
        .read_line(&mut line)
        .await
        .context("read the endpoint's answer")?;
    serde_json::from_str(line.trim()).with_context(|| {
        format!(
            "the endpoint's answer was not one JSON object: {:?}",
            line.trim()
        )
    })
}

/// The non-Unix stand-in, so a caller does not need a `cfg` of its own.
///
/// There is no endpoint on a platform with no Unix sockets, and
/// [`endpoint_from_env`] answers `None` there because nothing binds one — so
/// this is unreachable in practice and says so rather than pretending.
#[cfg(not(unix))]
pub async fn request(
    socket: &Path,
    _request: &impl Serialize,
) -> anyhow::Result<SupervisorNotifyResponse> {
    anyhow::bail!(
        "{} named {} but this platform has no Unix sockets, so no endpoint can be bound or \
         reached",
        ENV_SUPERVISOR_NOTIFY_SOCKET,
        socket.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request names a kind, an artifact and nothing else — and an unknown
    /// key is refused rather than ignored.
    ///
    /// Fails if the wire shape grows a field a holder of the endpoint could use
    /// to choose its own recipient, database or organization, which is the one
    /// thing a capability-shaped channel must not allow. The positive arm is
    /// here so the refusal is read as "that key is not in the contract" rather
    /// than "nothing parses".
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    fn the_wire_request_admits_no_field_that_chooses_a_queue() {
        let admitted: SupervisorNotifyRequest = serde_json::from_str(
            r#"{"protocol":1,"op":"confirm","artifact":{"kind":"issue_file","file":"a.md"}}"#,
        )
        .expect("the documented shape must parse");
        assert_eq!(admitted.op, SupervisorNotifyOp::Confirm);
        assert_eq!(
            admitted.artifact,
            WireArtifact::IssueFile {
                file: "a.md".to_string()
            }
        );
        assert_eq!(admitted.confirming_session, None);

        for forbidden in [
            r#"{"protocol":1,"op":"confirm","artifact":{"kind":"issue_file","file":"a.md"},"recipient_session":"ses_other"}"#,
            r#"{"protocol":1,"op":"confirm","artifact":{"kind":"issue_file","file":"a.md"},"database":"/tmp/other.sqlite"}"#,
            r#"{"protocol":1,"op":"confirm","artifact":{"kind":"issue_file","file":"a.md"},"org_id":"other"}"#,
            r#"{"protocol":1,"op":"confirm","artifact":{"kind":"issue_file","file":"a.md","org_id":"other"}}"#,
        ] {
            let parsed: Result<SupervisorNotifyRequest, _> = serde_json::from_str(forbidden);
            assert!(
                parsed.is_err(),
                "a request must not be able to name the queue it goes to: {forbidden} parsed",
            );
        }
    }

    /// A name arriving over the wire is validated on this side.
    ///
    /// Fails if a peer can hand the host of the endpoint a path, a `..` or a
    /// name outside `[A-Za-z0-9._-]`: the artifact name is the one
    /// agent-influenced string in a `trust: substrate` event, and over a socket
    /// it arrives as an unvalidated string rather than through the CLI's own
    /// selector.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    fn a_wire_artifact_name_is_revalidated_by_the_endpoint() {
        assert!(
            WireArtifact::IssueFile {
                file: "2026-10-04-a-defect.md".to_string()
            }
            .resolve()
            .is_ok()
        );
        for rejected in [
            "../../etc/passwd.md",
            "issues/nested.md",
            "no-extension",
            "a\nb.md",
            ".hidden.md",
        ] {
            assert!(
                WireArtifact::IssueFile {
                    file: rejected.to_string()
                }
                .resolve()
                .is_err(),
                "{rejected:?} must not survive the endpoint's own validation",
            );
        }
    }

    /// The containment rule: the launch's workspace, a descendant of it, and
    /// nothing else.
    ///
    /// Fails if a request can point the existence check at a directory outside
    /// the workspace the launch was given, which would turn an append-only
    /// notification channel into a filesystem probe.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag security
    /// @tag unit
    #[test]
    fn a_request_may_narrow_the_workspace_and_may_not_leave_it() {
        let root = tempfile::tempdir().expect("tempdir");
        let inside = root.path().join("nested").join("deeper");
        std::fs::create_dir_all(&inside).expect("create the nested directory");
        let outside = tempfile::tempdir().expect("a second tempdir");

        assert!(within_workspace(root.path(), root.path()));
        assert!(within_workspace(root.path(), &inside));
        assert!(!within_workspace(root.path(), outside.path()));
        assert!(
            !within_workspace(root.path(), &root.path().join("absent")),
            "a path that does not exist cannot hold the artifact either",
        );
        assert!(
            !within_workspace(root.path(), Path::new("/etc")),
            "nor may a request reach the host's own configuration",
        );
    }

    /// The workspace an endpoint is scoped to is the launch's **repository**,
    /// not its working directory.
    ///
    /// Fails if the walk to the enclosing repository is dropped. `issues/` and
    /// `milestones/` are repository-relative, so an agent launched with
    /// `--cwd <subdirectory>` — which is an ordinary thing to do — would have
    /// every confirmation refused for an artifact that is really there, and the
    /// four end-to-end cells would not notice because their launches all sit at
    /// a repository root. The worktree arm is here because `.git` is a *file*
    /// in a worktree and a directory check would walk past it.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    fn the_workspace_an_endpoint_is_scoped_to_is_the_enclosing_repository() {
        let root = tempfile::tempdir().expect("tempdir");
        let repo = root.path().join("repo");
        let deep = repo.join("crates").join("ah-cli");
        std::fs::create_dir_all(&deep).expect("create the subdirectory");
        std::fs::create_dir_all(repo.join(".git")).expect("mark the repository");
        assert_eq!(
            workspace_root_for(&deep),
            repo,
            "an agent working in a subdirectory still confirms repository-relative artifacts",
        );
        assert_eq!(workspace_root_for(&repo), repo);

        // A worktree's `.git` is a file.
        let worktree = root.path().join("worktree");
        std::fs::create_dir_all(worktree.join("nested")).expect("create the worktree");
        std::fs::write(worktree.join(".git"), "gitdir: elsewhere\n").expect("mark the worktree");
        assert_eq!(workspace_root_for(&worktree.join("nested")), worktree);

        // Outside any repository the working directory is the workspace, and
        // widening to its parent would be the opposite of the containment rule.
        let bare = root.path().join("bare");
        std::fs::create_dir_all(&bare).expect("create the bare directory");
        assert_eq!(workspace_root_for(&bare), bare);
    }

    /// A blank endpoint variable is absent, not an empty path.
    ///
    /// Fails if an exported-but-empty variable makes `ah agent issue` try to
    /// connect to `""` and report a connection failure instead of taking the
    /// route that is actually available.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    fn a_blank_endpoint_variable_counts_as_absent() {
        // Serialized with the sibling environment tests in this crate by
        // nextest's per-test process model: each test binary thread shares the
        // process, so the guard restores the previous value on drop.
        let _guard = EnvGuard::set(ENV_SUPERVISOR_NOTIFY_SOCKET, "   ");
        assert_eq!(endpoint_from_env(), None);
        let _set = EnvGuard::set(ENV_SUPERVISOR_NOTIFY_SOCKET, "/run/user/1/x/events.sock");
        assert_eq!(
            endpoint_from_env(),
            Some(PathBuf::from("/run/user/1/x/events.sock"))
        );
    }

    struct EnvGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var(key).ok();
            unsafe { std::env::set_var(key, value) };
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }
}
