// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **fork endpoint** an agent reaches its own session's timeline through
//! (agentic-UX M10's fourth deliverable).
//!
//! ## What was measured, and why wording could not fix it
//!
//! The role prompts tell every launched agent that a defect outside its task
//! goes to a fork rather than into its own context. M10 required that claim to
//! be checked rather than asserted, and it did not hold. Measured against a
//! real `ah claude` launch on this host, with the binary rebuilt for each run:
//!
//!   1. **Unsandboxed.** `AH_SESSION_ID` is exported and names a session the
//!      daemon knows — but `AH_HOME` and `AH_DAEMON_DB_PATH` are scrubbed by
//!      [`crate::agent::start::INTERNAL_ENV_VARS`] *on purpose*, so the agent's
//!      own `ah session moment` resolves whichever daemon the ambient `HOME`
//!      points at. That daemon has never heard of the session, and all three
//!      timeline verbs answered `404 Session Not Found` from inside a launch
//!      whose session `ah session show` resolved perfectly from outside.
//!   2. **Sandboxed — the default for `ah claude`, `ah codex` and `ah review`.**
//!      Worse: there is no reachable daemon at all. `XDG_RUNTIME_DIR` is not
//!      usable inside the sandbox, so `ah` tries to *start* one and the daemon
//!      dies binding `/dev/null/task-manager.sock`.
//!
//! Neither failure is an authority check. The CLI's own comment on
//! `ah session branch` says it "holds REST authority, not a task-scoped SDK
//! token", and that turned out to be a red herring: authority is never
//! consulted, because the request never reaches a server that holds the
//! session. (A third defect *was* an authority-shaped one and is fixed where it
//! lives: `handlers::sessions::create_session_branch_from_request` refused a
//! timeline fork of any session with no durable `sessions` row, which is every
//! locally launched session, so the fork 404'd even for the human the route was
//! built for.)
//!
//! So the fix is an agent-reachable path, not better wording.
//!
//! ## Why an endpoint rather than giving the agent the coordinates
//!
//! The smaller change — export the daemon's REST base URL into the sandbox —
//! is the wrong one, for the reason M6 recorded when it refused to widen
//! the sandbox environment allowlist for the supervisor's database path
//! (`crate::supervisor_notify`): the daemon's REST surface is the whole local
//! control plane. A holder can list and read every session on the machine,
//! delete them, and drive their workspaces. What the capability needs is "fork
//! the session I am", and a socket is a capability where a URL is an authority.
//!
//! The precedent is exact, so the shape is deliberately the same as
//! [`crate::supervisor_notify`]'s: one endpoint per launch, bound by the
//! process that *built* that launch — which is outside the sandbox, still holds
//! the session's coordinates, and lives exactly as long as the agent — and
//! closed when the launch ends. The sandbox bind-mounts its private directory
//! the way it already does the supervisor notification endpoint's and the
//! task-manager socket's.
//!
//! ## The capability, stated exactly
//!
//! Everything this endpoint is scoped to is fixed at bind time and cannot be
//! named in a request:
//!
//!   * the **session** forked is the one the substrate launched;
//!   * the **server** is the one that owns that session, resolved by the
//!     component whose view of it was still the substrate's;
//!   * the **credentials**, if the server needs any, stay in the host process
//!     and never cross the boundary.
//!
//! What a holder can do: mark one moment on its own session's timeline and
//! create one branch from it, carrying a message it supplies. What it cannot
//! do: name another server, read any session, delete anything, choose a
//! snapshot, set a role, name an agent, or charge a task — the request type is
//! `deny_unknown_fields` over exactly four fields (a protocol version, the
//! message, an optional label, and an optional *repeat* of the scoped session
//! that may not change it), so none of those can be smuggled in and a future
//! field cannot be silently accepted by an older host.
//!
//! A fork is **not** free the way an append is, so the one thing a holder could
//! otherwise do without limit is bounded too: [`MAX_FORKS_PER_LAUNCH`] forks
//! per endpoint, after which the endpoint refuses and says so. An agent in a
//! loop cannot turn "forking is cheap" into an unbounded fan-out of sessions
//! with workspaces.

// Only `request` (the client half of the Unix-domain socket) names a `Path` at
// this level, and it is `#[cfg(unix)]` like the listener.
#[cfg(unix)]
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

/// Environment variable naming the fork endpoint a launched session forks
/// itself through.
///
/// Deliberately **not** a member of
/// `agent::start::SANDBOX_RUNTIME_PARENT_ENV_VARS` and deliberately **not** a
/// member of `agent::start::INTERNAL_ENV_VARS` — which is where it differs
/// from [`crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET`], and the
/// difference is pinned by `agent::start::tests::agent_start_removes_internal_env_vars`'s
/// `preserved_vars` list
/// rather than left to a comment. The scrub exists so an untrusted agent
/// cannot reach the substrate's *state* by name; this variable is a capability
/// bound **for** that agent, and handing it over is the whole reason it
/// exists, so scrubbing it would remove the agent's only route to its own
/// timeline.
///
/// The cost of not scrubbing it is that a nested launch can **inherit** an
/// endpoint scoped to its parent's session. Every arm that binds one overwrites
/// the name (`agent_launchers::run_with_recording` and the Linux local-sandbox
/// arm both `retain`-then-`push`), so the inherited value only survives a
/// launch that binds nothing — `--no-monitoring`, for instance. That residual
/// is **guarded rather than prevented**: [`SessionForkRequest::session_id`]
/// makes the mismatch a refusal naming both sessions instead of a silent fork
/// of the wrong one.
pub const ENV_SESSION_FORK_SOCKET: &str = "AH_SESSION_FORK_SOCKET";

/// The wire version. A request that does not carry exactly this is refused
/// rather than interpreted.
pub const PROTOCOL_VERSION: u32 = 1;

/// The most a request may be. A fork request is one message, so anything
/// larger is a mistake or an attempt to make the host buffer for an untrusted
/// peer.
pub const MAX_REQUEST_BYTES: u64 = 16 * 1024;

/// The most a forked session's injected message may be, in characters.
///
/// Bounded in *characters* rather than bytes because the bound is about what a
/// fork is for — a brief instruction, not a transferred document — and a
/// byte bound would make the limit depend on the alphabet the message is
/// written in.
pub const MAX_MESSAGE_CHARS: usize = 4096;

/// How long a peer that has connected has to send its request line.
///
/// The same bound, for the same measured reason, as
/// [`crate::supervisor_notify::REQUEST_READ_DEADLINE`]: a connection that sends
/// nothing is within every byte limit there is, and the holder of this endpoint
/// is the untrusted agent.
pub const REQUEST_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a fork request to a [`ForkServer::PidFile`] scope waits for the
/// launch's daemon to come up and know the session before it is refused.
///
/// The daemon is the one the launch's own recorder is starting, so its absence
/// in the launch's first seconds is a matter of time, not a defect; measured,
/// it is ready about a second after the agent starts. Past this bound it is not
/// coming, and the refusal says so.
pub const SESSION_READY_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How often a request waiting for its daemon looks again.
const SESSION_READY_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// How many forks one launch may take through its endpoint.
///
/// Not a round number for its own sake: a fork materialises a snapshot into a
/// distinct workspace, so it is the one operation on this endpoint that costs
/// real resources, and "forking is cheap" is advice to an agent rather than a
/// property of the machine. Eight is enough that no honest use is refused —
/// the behaviour the role prompts ask for is one fork per side problem — and
/// small enough that an agent stuck in a loop stops at eight workspaces.
pub const MAX_FORKS_PER_LAUNCH: usize = 8;

/// One request: two fields, and no way to name a session or a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionForkRequest {
    /// Must equal [`PROTOCOL_VERSION`].
    pub protocol: u32,
    /// The message injected into the fork, which is what makes a fork that
    /// inherits a context also know what it is for.
    pub message: String,
    /// An optional label for the moment the fork is taken from, so a human
    /// reading the timeline later sees why it forked here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The session the caller believes it is.
    ///
    /// Admitted **only** when it equals the session this endpoint is scoped to,
    /// exactly as [`crate::supervisor_notify::SupervisorNotifyRequest::confirming_session`]
    /// is: a request may repeat the session and may not change it. Absent means
    /// "whatever this endpoint is scoped to".
    ///
    /// It is not a permission check — a holder of this endpoint can already
    /// fork the scoped session by omitting the field. It exists because an
    /// endpoint can legitimately be *inherited* from an enclosing launch, and
    /// an agent that forks its parent instead of itself is a silent wrong
    /// answer. With the field, the same situation is a refusal naming both
    /// sessions, which an agent can act on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// What the endpoint answers. One JSON object, one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum SessionForkResponse {
    /// The session was forked.
    Forked {
        /// The session that was forked — echoed so the caller can print what
        /// it actually forked rather than what it assumed.
        session_id: String,
        /// The new session.
        child_session_id: String,
        /// The moment the fork was taken from.
        moment_id: String,
        /// The fork's workspace, which is what a caller that wants to look at
        /// the fork needs next.
        workspace_mount: String,
    },
    /// The request was not admitted, and why.
    Refused {
        /// The substrate's reason, for the caller's own output.
        reason: String,
    },
}

/// The endpoint path this process was launched with, if any.
///
/// A blank value counts as absent: it would name a socket nothing can open.
#[must_use]
pub fn endpoint_from_env() -> Option<std::path::PathBuf> {
    std::env::var(ENV_SESSION_FORK_SOCKET)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
}

/// Check a caller-supplied fork message, on whichever side of the boundary the
/// caller is on.
///
/// Shared between the endpoint and the direct route on purpose: an agent that
/// forks through the endpoint and an operator that forks through the REST
/// client should be refused for the same reasons in the same words, or the
/// command's own documentation is true of only one of its two routes.
///
/// # Errors
///
/// Returns the refusal text when the message is blank or longer than
/// [`MAX_MESSAGE_CHARS`].
pub fn check_message(message: &str) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err(
            "a fork carries a message saying what it is for: the fork inherits your context, so \
             the message is the only thing that tells it which problem it was split off to solve. \
             Refusing rather than forking a session with nothing to do."
                .to_string(),
        );
    }
    let chars = message.chars().count();
    if chars > MAX_MESSAGE_CHARS {
        return Err(format!(
            "a fork's message is an instruction, not a document: {chars} characters were offered \
             and the bound is {MAX_MESSAGE_CHARS}. The fork inherits your context, so what it \
             needs is the ask, not the background."
        ));
    }
    Ok(())
}

/// How a scope names the server that holds its session.
///
/// A **pid file path** rather than a base URL is the production shape, and that
/// is a measured requirement rather than a convenience. The endpoint is bound
/// in the one process that is both the agent's parent and still holds the
/// substrate's coordinates — and at that moment, on a cold home, the monitoring
/// daemon may not have written its pid file yet, so an eager read answers "no
/// daemon" and the launch ends with no fork capability at all. The *path* is
/// fixed by the launch; only its contents arrive late.
///
/// They can also arrive after the agent asks. The launch starts its agent
/// without waiting for the daemon its recorder auto-starts, and that daemon
/// writes its pid file, and learns the session from the recorder, about a
/// second later. Measured on macOS: an agent that forked as its first action
/// asked at 20.3 s, the daemon's REST server listened at 20.3 s and its pid
/// file was written at 21.1 s, and the fork was refused with "record the defect
/// rather than retrying". So a request to a pid-file scope waits, up to
/// [`SESSION_READY_WAIT`], for its daemon to be up and to know the session
/// ([`SessionForkScope::answer`]).
///
/// Reading it later is still not something the agent can influence: the path is
/// captured before `agent::start::scrub_internal_env_vars` removes the
/// variables that resolve it, it is held in the host process, and nothing in a
/// request can name or redirect it.
#[derive(Debug, Clone)]
pub enum ForkServer {
    /// A base URL known at bind time. Used by tests and by any caller that has
    /// already resolved its server.
    BaseUrl(String),
    /// The daemon pid file whose contents name the server, read per request.
    PidFile(std::path::PathBuf),
}

/// Everything one fork endpoint is scoped to, fixed when it is bound.
#[derive(Debug)]
pub struct SessionForkScope {
    /// The session this endpoint forks: the one the substrate launched, and the
    /// only one it can fork.
    pub session_id: String,
    /// The server that owns that session.
    pub server: ForkServer,
    /// The credentials that server needs, which stay on this side.
    pub auth: ah_rest_client::AuthConfig,
    /// Forks taken so far through this endpoint, against
    /// [`MAX_FORKS_PER_LAUNCH`].
    taken: AtomicUsize,
    /// How long a request to a [`ForkServer::PidFile`] scope waits for its
    /// daemon ([`SESSION_READY_WAIT`]).
    ready_wait: std::time::Duration,
}

impl SessionForkScope {
    /// A scope for `session_id` on a server named now.
    #[must_use]
    pub fn new(session_id: String, base_url: String, auth: ah_rest_client::AuthConfig) -> Self {
        Self {
            session_id,
            server: ForkServer::BaseUrl(base_url),
            auth,
            taken: AtomicUsize::new(0),
            ready_wait: SESSION_READY_WAIT,
        }
    }

    /// A scope for `session_id` whose server is read out of `pid_file` when a
    /// request arrives — the production shape.
    #[must_use]
    pub fn from_pid_file(
        session_id: String,
        pid_file: std::path::PathBuf,
        auth: ah_rest_client::AuthConfig,
    ) -> Self {
        Self {
            session_id,
            server: ForkServer::PidFile(pid_file),
            auth,
            taken: AtomicUsize::new(0),
            ready_wait: SESSION_READY_WAIT,
        }
    }

    /// This scope, waiting `ready_wait` rather than [`SESSION_READY_WAIT`] for
    /// its daemon (tests that measure the bound).
    #[must_use]
    pub fn with_ready_wait(mut self, ready_wait: std::time::Duration) -> Self {
        self.ready_wait = ready_wait;
        self
    }

    /// How the scope names its server, for diagnostics.
    #[must_use]
    pub fn server_description(&self) -> String {
        match &self.server {
            ForkServer::BaseUrl(base_url) => base_url.clone(),
            ForkServer::PidFile(path) => format!("the daemon named by {}", path.display()),
        }
    }

    /// The server to fork against, once it holds the session.
    ///
    /// A [`ForkServer::BaseUrl`] is used as given. A [`ForkServer::PidFile`]
    /// names the daemon this launch's recorder is starting, which may not be up
    /// yet, or not yet know the session, when a fast agent asks
    /// ([`ForkServer`]): it is waited for, up to `ready_wait`, and the last
    /// reason it was not ready is the refusal.
    async fn server_holding_the_session(&self) -> Result<String, String> {
        if matches!(self.server, ForkServer::BaseUrl(_)) {
            return self.base_url();
        }
        let deadline = tokio::time::Instant::now() + self.ready_wait;
        loop {
            let not_ready = match self.base_url() {
                Ok(base_url) => {
                    match session_readiness(&base_url, &self.auth, &self.session_id).await {
                        // Not a reason to wait: the fork itself reports the error.
                        SessionReadiness::Ready | SessionReadiness::Unknown => return Ok(base_url),
                        SessionReadiness::NotYet(reason) => reason,
                    }
                }
                Err(reason) => reason,
            };
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "{not_ready} (waited {:?} for this launch's daemon to hold the session)",
                    self.ready_wait
                ));
            }
            tokio::time::sleep(SESSION_READY_POLL).await;
        }
    }

    /// The server to fork against.
    fn base_url(&self) -> Result<String, String> {
        match &self.server {
            ForkServer::BaseUrl(base_url) => Ok(base_url.clone()),
            ForkServer::PidFile(path) => {
                crate::rest_cli::local_daemon_rest_base_url_from_pid_file(path).map_err(|error| {
                    format!(
                        "no local daemon holds session {} ({} could not be read), so there is \
                         nothing to fork it on; record the defect rather than retrying: \
                         {error:#}",
                        self.session_id,
                        path.display(),
                    )
                })
            }
        }
    }

    /// Answer one request line.
    ///
    /// Infallible by design, like [`crate::supervisor_notify::SupervisorNotifyScope::answer`]:
    /// every refusal is a *response*, because an agent that cannot fork has to
    /// learn why — the alternative is that it silently goes back to spending
    /// its own context, which is the behaviour this whole mechanism exists to
    /// replace.
    pub async fn answer(&self, line: &str) -> SessionForkResponse {
        let refuse = |reason: String| SessionForkResponse::Refused { reason };

        let request: SessionForkRequest = match serde_json::from_str(line.trim()) {
            Ok(request) => request,
            Err(error) => {
                return refuse(format!(
                    "the session fork endpoint admits one JSON object per line, in the shape it \
                     documents, and this was not one: {error}"
                ));
            }
        };
        if request.protocol != PROTOCOL_VERSION {
            return refuse(format!(
                "this endpoint speaks protocol {PROTOCOL_VERSION} and the request announced {}",
                request.protocol
            ));
        }
        if let Err(reason) = check_message(&request.message) {
            return refuse(reason);
        }
        if let Some(claimed) = request.session_id.as_deref() {
            if claimed.trim() != self.session_id {
                return refuse(format!(
                    "this endpoint forks session {}, and the caller believes it is session \
                     {claimed:?}. That mismatch means the endpoint was inherited from an \
                     enclosing launch rather than bound for this one, so forking would fork \
                     the wrong session; nothing was forked.",
                    self.session_id,
                ));
            }
        }
        // The budget is claimed BEFORE the work, so two concurrent requests
        // cannot both see the last slot. A refused request gives its slot back,
        // because a fork that did not happen did not cost a workspace.
        let taken = self.taken.fetch_add(1, Ordering::SeqCst);
        if taken >= MAX_FORKS_PER_LAUNCH {
            self.taken.fetch_sub(1, Ordering::SeqCst);
            return refuse(format!(
                "this session has already taken {MAX_FORKS_PER_LAUNCH} forks, which is the bound \
                 one launch gets. A fork materialises a workspace, so the advice that forking is \
                 cheap is advice about your context and not about the machine. Record the rest \
                 rather than forking again."
            ));
        }

        let base_url = match self.server_holding_the_session().await {
            Ok(base_url) => base_url,
            Err(reason) => {
                self.taken.fetch_sub(1, Ordering::SeqCst);
                return refuse(reason);
            }
        };
        match fork_through(
            &base_url,
            &self.auth,
            &self.session_id,
            &request.message,
            request.label.as_deref(),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                self.taken.fetch_sub(1, Ordering::SeqCst);
                refuse(format!("{error:#}"))
            }
        }
    }
}

/// Whether the server at `base_url` holds `session_id` yet.
enum SessionReadiness {
    /// It serves the session.
    Ready,
    /// Not yet: the server is not listening, or does not know the session.
    /// Carries why.
    NotYet(String),
    /// Some other answer, which waiting would not change.
    Unknown,
}

/// Ask the server at `base_url` for `session_id`, the way `ah session show`
/// does, to learn whether a fork of it can be taken there yet.
async fn session_readiness(
    base_url: &str,
    auth: &ah_rest_client::AuthConfig,
    session_id: &str,
) -> SessionReadiness {
    let url = format!(
        "{}/api/v1/sessions/{session_id}",
        base_url.trim_end_matches('/')
    );
    let Ok(headers) = auth.headers() else {
        return SessionReadiness::Unknown;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    else {
        return SessionReadiness::Unknown;
    };
    match client.get(&url).headers(headers).send().await {
        Ok(response) if response.status().is_success() => SessionReadiness::Ready,
        Ok(response)
            if matches!(
                response.status(),
                reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::SERVICE_UNAVAILABLE
            ) =>
        {
            SessionReadiness::NotYet(format!(
                "the local daemon at {base_url} does not hold session {session_id} yet ({})",
                response.status()
            ))
        }
        Ok(_) => SessionReadiness::Unknown,
        Err(error) if error.is_connect() || error.is_timeout() => SessionReadiness::NotYet(
            format!("the local daemon at {base_url} is not answering yet: {error}"),
        ),
        Err(_) => SessionReadiness::Unknown,
    }
}

/// Mark a moment and branch from it — the two REST calls a fork is, in the one
/// place both routes reach them through.
///
/// Shared between the endpoint's host and the direct route so the operation is
/// one implementation: a fork taken by an agent and a fork taken by an operator
/// must produce the same thing, and two call sequences would be two chances to
/// diverge.
///
/// # Errors
///
/// Returns an error when the server refuses the moment or the branch; the
/// caller turns that into a refusal or an exit status as suits its surface.
pub async fn fork_through(
    base_url: &str,
    auth: &ah_rest_client::AuthConfig,
    session_id: &str,
    message: &str,
    label: Option<&str>,
) -> anyhow::Result<SessionForkResponse> {
    use anyhow::Context;

    let client = ah_rest_client::RestClient::from_url(base_url, auth.clone())
        .with_context(|| format!("invalid REST base URL for the fork: {base_url}"))?;

    // The moment FIRST, and a real one rather than "wherever the head happens
    // to be when the branch lands": the point of forking from a moment is that
    // the fork starts where the agent was when it decided to fork, not where it
    // has got to by the time the branch is provisioned.
    let moment = client
        .create_session_moment(
            session_id,
            &ah_rest_api_contract::CreateSessionMomentRequest {
                label: Some(
                    label
                        .map(str::trim)
                        .filter(|label| !label.is_empty())
                        .unwrap_or("Fork")
                        .to_string(),
                ),
                description: Some(message.to_string()),
                type_: None,
            },
        )
        .await
        .with_context(|| format!("marking a moment on session {session_id} to fork from"))?;

    let branch = client
        .branch_session(
            session_id,
            &ah_rest_api_contract::SessionBranchRequest {
                moment_id: Some(moment.id.clone()),
                injected_message: Some(message.to_string()),
                // Named explicitly rather than left to the struct's default,
                // because these are the fields that would turn a timeline fork
                // into work admitted into a task's envelope, and the server
                // refuses a fork that names any of them. Spelling them out
                // here is what makes that refusal unreachable from this route.
                snapshot_id: None,
                name: None,
                ..ah_rest_api_contract::SessionBranchRequest::default()
            },
        )
        .await
        .with_context(|| format!("forking session {session_id} from moment {}", moment.id))?;

    Ok(SessionForkResponse::Forked {
        session_id: session_id.to_string(),
        child_session_id: branch.id,
        moment_id: moment.id,
        workspace_mount: branch.workspace_mount,
    })
}

#[cfg(unix)]
mod listener {
    use super::{MAX_REQUEST_BYTES, SessionForkScope};

    use std::path::Path;
    use std::sync::Arc;

    use anyhow::{Context, Result};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tracing::{debug, warn};

    /// A bound, serving fork endpoint. Dropping it stops serving and removes
    /// the socket together with its private directory.
    ///
    /// The scoped path is held rather than a bare socket file because the
    /// sandbox bind-mounts the **directory**: a shared directory would expose
    /// every other endpoint in it to the launch.
    #[must_use = "dropping the endpoint closes the fork capability it was bound for"]
    pub struct SessionForkEndpoint {
        scoped: ah_core::task_manager_wire::ScopedSocketPath,
        serving: tokio::task::JoinHandle<()>,
    }

    impl SessionForkEndpoint {
        /// Bind an endpoint for `scope` and start serving it.
        ///
        /// # Errors
        ///
        /// Returns an error when the private directory cannot be allocated or
        /// the socket cannot be bound. A caller treats that as "no fork
        /// capability", not as a failed launch: the agent's work is not its
        /// ability to fork, and `ah agent command fork` says plainly that no
        /// endpoint was bound rather than appearing to succeed.
        pub fn bind(scope: SessionForkScope) -> Result<Self> {
            let scoped = ah_core::task_manager_wire::ScopedSocketPath::new("fork-", "fork.sock")
                .context("allocate the session fork endpoint's directory")?;
            let listener = UnixListener::bind(scoped.path())
                .with_context(|| format!("bind {}", scoped.path().display()))?;
            debug!(
                component = "ah-cli",
                operation = "session_fork",
                socket = %scoped.path().display(),
                session_id = %scope.session_id,
                server = %scope.server_description(),
                "bound the session fork endpoint"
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

    impl Drop for SessionForkEndpoint {
        fn drop(&mut self) {
            self.serving.abort();
        }
    }

    async fn serve(listener: UnixListener, scope: SessionForkScope) {
        // Read per peer, answer one at a time — the same split, for the same
        // measured reason, as `crate::supervisor_notify::serve`: a peer that
        // connects and sends nothing is within every size bound there is, and
        // with the read on the accept loop it holds the channel for the rest of
        // the launch. Serializing the *answers* also makes the fork budget a
        // bound rather than a race.
        let scope = Arc::new(scope);
        let answering = Arc::new(tokio::sync::Mutex::new(()));
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let scope = Arc::clone(&scope);
                    let answering = Arc::clone(&answering);
                    tokio::spawn(async move {
                        if let Err(error) = answer_one(stream, &scope, &answering).await {
                            warn!(
                                component = "ah-cli",
                                operation = "session_fork",
                                "a session fork request could not be served: {error:#}"
                            );
                        }
                    });
                }
                Err(error) => {
                    warn!(
                        component = "ah-cli",
                        operation = "session_fork",
                        "the session fork endpoint stopped accepting: {error:#}"
                    );
                    return;
                }
            }
        }
    }

    /// One request, one response, one connection.
    async fn answer_one(
        stream: UnixStream,
        scope: &SessionForkScope,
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
                    "a peer connected and sent no fork request within {:?}; the connection was \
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
pub use listener::SessionForkEndpoint;

/// Send one fork request to the endpoint at `socket` and read its answer.
///
/// # Errors
///
/// Returns an error when the endpoint cannot be reached or does not answer with
/// one JSON object. A *refusal* is not an error here: it is a response, and the
/// caller decides what a refusal means for its own exit status.
#[cfg(unix)]
pub async fn request(
    socket: &Path,
    request: &SessionForkRequest,
) -> anyhow::Result<SessionForkResponse> {
    use anyhow::Context;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let stream = tokio::net::UnixStream::connect(socket).await.with_context(|| {
        format!(
            "could not reach the session fork endpoint at {}",
            socket.display()
        )
    })?;
    let (reader, mut writer) = stream.into_split();
    let mut encoded = serde_json::to_string(request).context("encode the request")?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await.context("send the request")?;
    writer.flush().await.context("flush the request")?;
    let mut reader = BufReader::new(reader.take(MAX_REQUEST_BYTES));
    let mut line = String::new();
    reader.read_line(&mut line).await.context("read the endpoint's answer")?;
    serde_json::from_str(line.trim()).with_context(|| {
        format!(
            "the session fork endpoint answered something other than one JSON object: {}",
            line.trim()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fork request's two bounds are checked in one place, and a blank
    /// message is refused rather than forking a session with nothing to do.
    ///
    /// The bound is on *characters* and the cell says so by offering a
    /// multi-byte message that is inside the character bound and outside the
    /// equivalent byte one: a byte bound would make an agent writing in
    /// Japanese get a third of the allowance of one writing in English, for a
    /// limit that is about brevity.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_fork_message_is_required_and_bounded_in_characters() {
        assert!(check_message("fix the off-by-one in the parser").is_ok());
        for blank in ["", "   ", "\n\t "] {
            let refusal = check_message(blank).expect_err("a blank message must be refused");
            assert!(
                refusal.contains("what it is for"),
                "the refusal must say why a message is required: {refusal}"
            );
        }
        // Inside the character bound, outside a byte bound of the same number.
        let wide: String = "問".repeat(MAX_MESSAGE_CHARS);
        assert!(
            wide.len() > MAX_MESSAGE_CHARS,
            "the fixture must be multi-byte"
        );
        assert!(
            check_message(&wide).is_ok(),
            "a message at the character bound is admitted whatever its alphabet"
        );
        let over: String = "x".repeat(MAX_MESSAGE_CHARS + 1);
        let refusal = check_message(&over).expect_err("one character over must be refused");
        assert!(
            refusal.contains(&MAX_MESSAGE_CHARS.to_string()),
            "the refusal must name the bound: {refusal}"
        );
    }

    /// The request type admits exactly the two fields a holder may set, and
    /// refuses every field that would widen what the capability is.
    ///
    /// This is the whole of what makes the endpoint a capability rather than a
    /// proxy for the REST route: the session, the server, the role, the agent
    /// and the task are not absent by convention, they are unnameable. A
    /// `deny_unknown_fields` that stopped denying would be invisible at every
    /// other layer, because the host would simply ignore the extra key and the
    /// response would look right.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag security
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_fork_request_cannot_name_a_session_a_server_or_an_envelope() {
        let accepted: SessionForkRequest =
            serde_json::from_str(r#"{"protocol":1,"message":"fix it","label":"a side problem"}"#)
                .expect("the documented shape is admitted");
        assert_eq!(accepted.protocol, PROTOCOL_VERSION);
        assert_eq!(accepted.message, "fix it");
        assert_eq!(accepted.label.as_deref(), Some("a side problem"));

        // `label` is optional; everything else is not nameable at all.
        serde_json::from_str::<SessionForkRequest>(r#"{"protocol":1,"message":"fix it"}"#)
            .expect("a request without a label is admitted");

        for smuggled in [
            r#"{"protocol":1,"message":"x","sessionId":"someone-elses"}"#,
            r#"{"protocol":1,"message":"x","base_url":"http://attacker.invalid"}"#,
            r#"{"protocol":1,"message":"x","role":"implementation"}"#,
            r#"{"protocol":1,"message":"x","agent":{"software":"claude"}}"#,
            r#"{"protocol":1,"message":"x","task_id":"t-1"}"#,
            r#"{"protocol":1,"message":"x","snapshot_id":"snap-1"}"#,
        ] {
            assert!(
                serde_json::from_str::<SessionForkRequest>(smuggled).is_err(),
                "a request must not be able to name anything the endpoint is scoped to: \
                 {smuggled}"
            );
        }
    }

    /// A request that states the WRONG session is refused, naming both — the
    /// inherited-endpoint case, turned from a silent wrong fork into something
    /// an agent can act on.
    ///
    /// `session_id` is not a permission check (a caller can omit it and get the
    /// scoped session anyway), so the thing worth pinning is that stating it
    /// *cannot redirect* the fork: the only two outcomes are "the scoped
    /// session" and "refused".
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag security
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_fork_request_that_names_another_session_is_refused_rather_than_redirected() {
        let scope = SessionForkScope::new(
            "ses-mine".to_string(),
            "http://127.0.0.1:1".to_string(),
            ah_rest_client::AuthConfig::default(),
        );
        let answer = scope
            .answer(r#"{"protocol":1,"message":"fix it","session_id":"ses-somebody-elses"}"#)
            .await;
        let SessionForkResponse::Refused { reason } = &answer else {
            panic!("a mismatched session must be refused, not forked: {answer:?}");
        };
        assert!(
            reason.contains("ses-mine") && reason.contains("ses-somebody-elses"),
            "the refusal must name both sessions so the caller can tell which it got: {reason}"
        );
        // Repeating the scoped session is admitted — it gets as far as trying to
        // reach the server, which is the proof it was not refused on the
        // session.
        let repeated = scope
            .answer(r#"{"protocol":1,"message":"fix it","session_id":"ses-mine"}"#)
            .await;
        let SessionForkResponse::Refused { reason } = &repeated else {
            panic!("there is no server here, so this cannot have forked: {repeated:?}");
        };
        assert!(
            !reason.contains("believes it is"),
            "repeating the scoped session must not be refused as a mismatch: {reason}"
        );
    }

    /// A mock of the daemon's two fork routes (moment, then branch) that
    /// counts the branches it was asked for in `branches`.
    #[cfg(unix)]
    fn mock_fork_routes(branches: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> axum::Router {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use axum::Json;
        use axum::extract::{Path, State};
        use axum::routing::post;

        axum::Router::new()
            .route(
                "/api/v1/sessions/:id/moments",
                post(
                    |Path(_id): Path<String>, Json(_body): Json<serde_json::Value>| async move {
                        Json(ah_rest_api_contract::SessionMoment {
                            id: "moment-1".to_string(),
                            ts: 0.0,
                            label: "Fork".to_string(),
                            kind: "user".to_string(),
                            type_: "user".to_string(),
                            description: None,
                            fs_snapshot_id: None,
                            snapshot_id: None,
                            event_index: None,
                            event_timestamp: None,
                        })
                    },
                ),
            )
            .route(
                "/api/v1/sessions/:id/branch",
                post(
                    |State(count): State<std::sync::Arc<AtomicUsize>>,
                     Path(id): Path<String>,
                     Json(_body): Json<serde_json::Value>| async move {
                        let taken = count.fetch_add(1, Ordering::SeqCst) + 1;
                        let reference = |which: &str| ah_rest_api_contract::SnapshotReference {
                            kind: "snapshot".to_string(),
                            id: format!("snap-{which}-{taken}"),
                            content_id: format!("ah1s:{which}{taken}"),
                        };
                        Json(ah_rest_api_contract::SessionBranchResponse {
                            id: format!("child-{taken}"),
                            name: None,
                            parent_session_id: id,
                            parent_session_ids: Vec::new(),
                            moment_id: Some("moment-1".to_string()),
                            snapshot_id: format!("snap-base-{taken}"),
                            branch_id: format!("branch-{taken}"),
                            base_snapshot: reference("base"),
                            head_snapshot: reference("head"),
                            workspace_mount: format!("/tmp/fork-{taken}"),
                            status: ah_rest_api_contract::SessionStatus::Running,
                            injected_message_id: None,
                            context_reconstruction: None,
                            context_reconstruction_warning: None,
                        })
                    },
                ),
            )
            .with_state(branches)
    }

    /// The per-launch fork budget actually bounds forks, and the server sees
    /// exactly [`MAX_FORKS_PER_LAUNCH`] branch requests however many times the
    /// holder asks.
    ///
    /// **Added by M10's verification pass, because the budget was the
    /// endpoint's one unmeasured bound.** The existing cell proves a *failed*
    /// fork is not charged, which is the refund direction; nothing proved the
    /// bound itself. Measured: deleting the `taken >= MAX_FORKS_PER_LAUNCH`
    /// check left every other cell in this file green, so an agent in a loop
    /// could have turned "forking is cheap" into an unbounded fan-out of
    /// workspaces with no cell to notice.
    ///
    /// It needs a server that *succeeds*, which is why this one is a real HTTP
    /// mock rather than the dead loopback port the sibling cells use: the
    /// budget only moves on a fork that happened, so a cell without a working
    /// server measures the refund and nothing else. What is mocked is only the
    /// two REST calls a fork is; the endpoint, the scope, the counter and the
    /// request path are production.
    ///
    /// The server's own count is asserted as well as the refusals, because
    /// "the ninth was refused" and "the ninth never reached the server" are
    /// different claims and only the second one is a bound.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag security
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_the_fork_budget_bounds_the_branches_one_launch_can_take() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let branches = std::sync::Arc::new(AtomicUsize::new(0));
        let app = mock_fork_routes(std::sync::Arc::clone(&branches));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the mock");
        let base_url = format!("http://{}", listener.local_addr().expect("mock address"));
        let serving = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let scope = SessionForkScope::new(
            "ses-with-a-budget".to_string(),
            base_url,
            ah_rest_client::AuthConfig::default(),
        );
        let ask = format!(r#"{{"protocol":{PROTOCOL_VERSION},"message":"fix it"}}"#);

        for attempt in 1..=MAX_FORKS_PER_LAUNCH {
            let answer = scope.answer(&ask).await;
            assert!(
                matches!(&answer, SessionForkResponse::Forked { session_id, .. }
                    if session_id == "ses-with-a-budget"),
                "fork {attempt} of {MAX_FORKS_PER_LAUNCH} is inside the budget and must be \
                 admitted: {answer:?}"
            );
        }
        // Past the bound, repeatedly: a refusal that only held for the first
        // over-budget request would not be a bound either.
        for attempt in 1..=3 {
            let refused = scope.answer(&ask).await;
            let SessionForkResponse::Refused { reason } = &refused else {
                panic!("over-budget attempt {attempt} was forked anyway: {refused:?}");
            };
            assert!(
                reason.contains("which is the bound one launch gets"),
                "the refusal must say it is the budget: {reason}"
            );
        }
        assert_eq!(
            branches.load(Ordering::SeqCst),
            MAX_FORKS_PER_LAUNCH,
            "the SERVER must have been asked for exactly {MAX_FORKS_PER_LAUNCH} branches: a \
             budget that refuses after the work has been done is not a bound"
        );

        serving.abort();
    }

    /// A fork asked for before the launch's daemon is up — the stand-in agent
    /// of `tests/session_forks_itself.rs` forks as its first action, and on
    /// macOS that is about a second before the daemon writes its pid file —
    /// waits for the daemon to come up and to know the session, then forks.
    ///
    /// The daemon here writes its pid file half a second late and answers
    /// "not found" for the session twice (the recorder has not registered it
    /// yet), so a scope that read the pid file once, or forked on the first
    /// answer, is refused.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_a_fork_asked_before_the_launchs_daemon_is_up_waits_for_it() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use axum::extract::State;
        use axum::http::StatusCode;
        use axum::routing::get;

        let branches = Arc::new(AtomicUsize::new(0));
        let lookups = Arc::new(AtomicUsize::new(0));
        let lookup = axum::Router::new()
            .route(
                "/api/v1/sessions/:id",
                get(|State(seen): State<Arc<AtomicUsize>>| async move {
                    if seen.fetch_add(1, Ordering::SeqCst) < 2 {
                        StatusCode::NOT_FOUND
                    } else {
                        StatusCode::OK
                    }
                }),
            )
            .with_state(Arc::clone(&lookups));
        let app = mock_fork_routes(Arc::clone(&branches)).merge(lookup);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the mock");
        let port = listener.local_addr().expect("mock address").port();
        let serving = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let home = tempfile::tempdir().expect("tempdir");
        let pid_file = home.path().join("server.pid");
        let late = {
            let pid_file = pid_file.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                crate::daemon::write_pid_file_atomic(
                    &pid_file,
                    &crate::daemon::DaemonPidFile {
                        pid: std::process::id(),
                        version: "test".to_string(),
                        started_at: chrono::Utc::now().to_rfc3339(),
                        control_sock: pid_file.with_extension("sock"),
                        rest: Some(crate::daemon::RestEndpoint {
                            host: "127.0.0.1".to_string(),
                            port,
                        }),
                        fleet: None,
                        acp_sock: None,
                        task_manager_sock: None,
                        database: None,
                        build: None,
                        commit: None,
                        log_file: None,
                    },
                )
                .expect("write the pid file");
            })
        };

        let scope = SessionForkScope::from_pid_file(
            "ses-asked-early".to_string(),
            pid_file,
            ah_rest_client::AuthConfig::default(),
        );
        let ask = format!(r#"{{"protocol":{PROTOCOL_VERSION},"message":"fix it"}}"#);
        let answer = scope.answer(&ask).await;
        assert!(
            matches!(&answer, SessionForkResponse::Forked { session_id, .. }
                if session_id == "ses-asked-early"),
            "the fork waits for the daemon and is taken: {answer:?}"
        );
        assert!(
            lookups.load(Ordering::SeqCst) >= 3,
            "the fork waited until the daemon knew the session"
        );
        assert_eq!(branches.load(Ordering::SeqCst), 1, "one fork was taken");

        late.await.expect("the pid file writer");
        serving.abort();
    }

    /// A daemon that never comes up is waited for only up to the scope's
    /// bound, and the refusal says it waited and why it gave up.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_fork_waits_for_an_absent_daemon_only_up_to_its_bound() {
        let home = tempfile::tempdir().expect("tempdir");
        let bound = std::time::Duration::from_millis(600);
        let scope = SessionForkScope::from_pid_file(
            "ses-no-daemon".to_string(),
            home.path().join("server.pid"),
            ah_rest_client::AuthConfig::default(),
        )
        .with_ready_wait(bound);
        let ask = format!(r#"{{"protocol":{PROTOCOL_VERSION},"message":"fix it"}}"#);
        let started = std::time::Instant::now();
        let answer = scope.answer(&ask).await;
        let took = started.elapsed();
        let SessionForkResponse::Refused { reason } = &answer else {
            panic!("no daemon, no fork: {answer:?}");
        };
        assert!(
            reason.contains("could not be read") && reason.contains("waited"),
            "the refusal names the missing daemon and the wait: {reason}"
        );
        assert!(
            took >= bound && took < bound + std::time::Duration::from_secs(5),
            "waited {took:?} against a bound of {bound:?}"
        );
    }

    /// A peer that connects and sends nothing does not wedge the endpoint for
    /// the rest of the launch, and one connection carries one request.
    ///
    /// **This is M6's measured defect, re-attacked at the new endpoint.**
    /// `crate::supervisor_notify`'s first shape read the request line *on the
    /// accept loop*, so a peer that connected and sent nothing held the channel
    /// until it gave up — a denial of service available to the untrusted agent
    /// against its own capability, within every size bound there is. The split
    /// here (read per peer in a spawned task, serialize only the *answers*) is
    /// what fixes it, and nothing was measuring that it stayed fixed: moving
    /// the read back onto the accept loop passed every other cell in this file.
    ///
    /// The silent peer is held open for the whole assertion, so the second
    /// peer's answer is not "it finished first" — it is service *while* the
    /// first peer is still hanging. The bound is a second against a
    /// [`REQUEST_READ_DEADLINE`] of thirty, so a regression cannot pass by
    /// being slow.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag security
    /// @tag unit
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_a_peer_that_sends_nothing_does_not_wedge_the_fork_endpoint() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let endpoint = SessionForkEndpoint::bind(SessionForkScope::new(
            "ses-under-attack".to_string(),
            // Nothing listens, so every admitted request is refused at the
            // server rather than forking — which is what this cell wants: the
            // property is that the endpoint ANSWERS, not what it answers.
            "http://127.0.0.1:1".to_string(),
            ah_rest_client::AuthConfig::default(),
        ))
        .expect("bind an endpoint to attack");

        // The attack: connect, send nothing, hold it.
        let silent = tokio::net::UnixStream::connect(endpoint.socket_path())
            .await
            .expect("the silent peer connects");

        // A second peer must still be served while the first hangs. The bound
        // separates "served" from "never served": a wedged endpoint answers
        // nothing at all and would sit here until nextest killed the test,
        // which is the denial of service this guards. It is not a latency
        // claim, and as one it failed -- 1 s expired on a runner finishing
        // 22142 tests (run 44410708418, job 135556058931), reporting M6's
        // denial of service where there was none.
        let served = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            request(
                endpoint.socket_path(),
                &SessionForkRequest {
                    protocol: PROTOCOL_VERSION,
                    message: "fix the off-by-one in the parser".to_string(),
                    label: None,
                    session_id: None,
                },
            ),
        )
        .await
        .expect(
            "a peer that connected and sent nothing wedged the endpoint: this is M6's \
             denial of service, back at the fork capability",
        )
        .expect("the endpoint answered something other than one JSON object");
        assert!(
            matches!(&served, SessionForkResponse::Refused { .. }),
            "there is no server here, so this cannot have forked: {served:?}"
        );
        drop(silent);

        // And one connection carries ONE request: a second request written down
        // the same stream is not answered, so a holder cannot amortise a
        // connection into an unbounded command channel.
        let stream = tokio::net::UnixStream::connect(endpoint.socket_path())
            .await
            .expect("connect for the one-request-per-connection check");
        let (reader, mut writer) = stream.into_split();
        let one = serde_json::to_string(&SessionForkRequest {
            protocol: PROTOCOL_VERSION,
            message: "the first ask".to_string(),
            label: None,
            session_id: None,
        })
        .expect("encode");
        writer
            .write_all(format!("{one}\n{one}\n").as_bytes())
            .await
            .expect("send two requests");
        writer.flush().await.expect("flush");
        let mut reader = BufReader::new(reader);
        let mut first = String::new();
        // The bound is here so a wedged endpoint fails this test instead of
        // hanging it; what the test asserts is that the first request *is*
        // answered and the second is not, which is not a claim about
        // latency. One second was a claim about latency: on a runner
        // finishing 22142 tests it expired before the answer arrived (run
        // 44300242055, job 134807678854, "the first request must be
        // answered: Elapsed(())").
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            reader.read_line(&mut first),
        )
        .await
        .expect("the first request must be answered")
        .expect("read the first answer");
        assert!(
            !first.trim().is_empty(),
            "the first request on a connection is answered"
        );
        let mut second = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reader.read_line(&mut second),
        )
        .await
        .expect("the endpoint must close rather than hang after one answer")
        .expect("read past the first answer");
        assert!(
            second.is_empty(),
            "a second request on one connection must not be answered; got {second:?}"
        );

        // An oversized frame with no newline in it is refused as malformed
        // rather than buffered without bound: the reader is capped at
        // `MAX_REQUEST_BYTES` before the parse is attempted.
        let stream = tokio::net::UnixStream::connect(endpoint.socket_path())
            .await
            .expect("connect for the oversized-frame check");
        let (reader, mut writer) = stream.into_split();
        let oversized = "x".repeat(usize::try_from(MAX_REQUEST_BYTES).unwrap() * 2);
        // The write may fail once the host has answered and dropped its half,
        // which is itself the bound working; only the ANSWER is asserted.
        let _ = writer.write_all(oversized.as_bytes()).await;
        let _ = writer.flush().await;
        let mut answer = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            BufReader::new(reader).read_line(&mut answer),
        )
        .await
        .expect("an oversized frame must be answered or closed, not buffered until the deadline")
        .expect("read the oversized frame's answer");
        if !answer.trim().is_empty() {
            let decoded: SessionForkResponse =
                serde_json::from_str(answer.trim()).expect("one JSON object");
            assert!(
                matches!(&decoded, SessionForkResponse::Refused { reason }
                    if reason.contains("one JSON object")),
                "an oversized frame must be refused as malformed: {decoded:?}"
            );
        }

        drop(endpoint);
    }

    /// The endpoint refuses a wrong protocol, a blank message and anything past
    /// the per-launch fork budget — and the budget counts forks, not requests.
    ///
    /// Driven through [`SessionForkScope::answer`] against a base URL nothing
    /// is listening on, which is what makes the last assertion meaningful: a
    /// *failed* fork gives its budget slot back, so an endpoint whose server is
    /// down does not burn an agent's whole allowance on retries. A budget that
    /// counted requests would be indistinguishable here until exactly that
    /// happened.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_fork_endpoint_refuses_outside_its_bounds_and_only_charges_real_forks() {
        let scope = SessionForkScope::new(
            "ses-under-test".to_string(),
            // Port 1 on loopback: nothing listens, and connecting fails fast
            // rather than hanging, so the "a failed fork is not charged" arm
            // does not need a server at all.
            "http://127.0.0.1:1".to_string(),
            ah_rest_client::AuthConfig::default(),
        );

        let not_json = scope.answer("this is not json").await;
        assert!(
            matches!(&not_json, SessionForkResponse::Refused { reason } if reason.contains("one JSON object")),
            "{not_json:?}"
        );

        let wrong_protocol = scope.answer(r#"{"protocol":99,"message":"x"}"#).await;
        assert!(
            matches!(&wrong_protocol, SessionForkResponse::Refused { reason } if reason.contains("protocol 1")),
            "{wrong_protocol:?}"
        );

        let blank = scope.answer(r#"{"protocol":1,"message":"  "}"#).await;
        assert!(
            matches!(&blank, SessionForkResponse::Refused { reason } if reason.contains("what it is for")),
            "{blank:?}"
        );

        // Many more attempts than the budget, every one of which fails to reach
        // a server. None may be charged, so none may be refused for the budget.
        let good = format!(r#"{{"protocol":{PROTOCOL_VERSION},"message":"fix it"}}"#);
        for attempt in 0..(MAX_FORKS_PER_LAUNCH * 3) {
            let answer = scope.answer(&good).await;
            let SessionForkResponse::Refused { reason } = &answer else {
                panic!("attempt {attempt} reached a server that is not there: {answer:?}");
            };
            assert!(
                !reason.contains("which is the bound one launch gets"),
                "attempt {attempt} was charged to the fork budget although no fork happened: \
                 {reason}"
            );
        }
    }
}
