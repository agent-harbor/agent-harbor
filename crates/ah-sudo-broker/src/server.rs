// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The broker server: listen on a Unix socket, verify each peer, evaluate the
//! M0 policy engine, and run approved commands under `sudo -n` with the
//! client's passed stdio FDs.
//!
//! M1 scope: allowlist fast-path (no prompt) and deny (exit 126) for
//! non-allowlisted commands when dynamic requests are disabled.
//!
//! M2 scope: when dynamic requests are enabled, a non-allowlisted command is
//! escalated to the approval bus — the broker raises a [`SudoApprovalRequest`]
//! and BLOCKS the invocation on an [`ApprovalDecider`] until a [`Decision`]
//! arrives. Session/user-scoped persistence short-circuits the prompt for
//! identical later invocations, and every allow/deny/escalate is appended to
//! the audit log. Any decider/transport error fails closed (deny).

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::approval::{ApprovalDecider, ApprovalOutcome, RequestIdSource, SudoApprovalRequest};
use crate::arming::{self, Keepalive};
use crate::audit::{AuditDecision, AuditEntry, AuditLog};
use crate::domain::{DomainApprovalRequest, EgressGrantSink, normalize_host};
use crate::store::{ApprovalKey, SessionStore, UserStore};
use crate::transport::{
    BrokerRequest, BrokerResponse, DomainRequest, FD_COUNT, RequestKind, close_fds, peer_identity,
    recv_request_with_fds, send_response,
};
use crate::{Decision, ElevationKind, PeerIdentity, PolicyEngine, PolicyOutcome, SudoInvocation};

/// The domain-egress wiring layered onto a broker by [`Broker::bind_with_domain`]:
/// the decider a `RequestKind::Domain` blocks on, paired with the sink an approved
/// grant is applied through.
pub type DomainWiring = (
    Arc<dyn ApprovalDecider<DomainApprovalRequest>>,
    Arc<dyn EgressGrantSink>,
);

/// Configuration for a broker server instance.
pub struct BrokerConfig {
    /// Path to bind the Unix listening socket (mode forced to 0600).
    pub socket_path: PathBuf,
    /// Optional ready-file written with the broker pid once listening.
    pub ready_file: Option<PathBuf>,
    /// Comma-separated allowlist (M0 `PolicyEngine` semantics).
    pub allowed_commands: String,
    /// Whether dynamic requests are enabled. When true, a non-allowlisted
    /// command escalates to the approval bus; when false, it denies immediately.
    pub allow_dynamic: bool,
    /// Keepalive interval for `sudo -n -v`.
    pub keepalive_secs: u64,
    /// Session id recorded in approval requests and audit entries.
    pub session_id: String,
    /// Whether to prefer the privileged-daemon backend (`RunElevated`) when a
    /// daemon is reachable (M7). Defaults to `true`; `--no-sudo-daemon` clears
    /// it to force the `sudo -n` fallback even when a daemon exists.
    pub use_daemon: bool,
    /// Explicit `ah-fs-snapshots-daemon` socket path override. When `None`, the
    /// standard `AH_FS_SNAPSHOTS_DAEMON_SOCKET` / default resolution is used.
    pub daemon_socket: Option<PathBuf>,
    /// Whether to arm the sudo credential (`sudo -v` at bind + keepalive). `true`
    /// for a sudo session. Set to `false` for a domain-only session: the broker
    /// still binds the socket and serves `RequestKind::Domain`, but never touches
    /// the sudo credential (any sudo request is denied by the empty policy).
    pub arm_sudo: bool,
}

impl BrokerConfig {
    /// Build with the default keepalive interval and a generated session id.
    pub fn new(socket_path: PathBuf, allowed_commands: String, allow_dynamic: bool) -> Self {
        Self {
            socket_path,
            ready_file: None,
            allowed_commands,
            allow_dynamic,
            keepalive_secs: arming::DEFAULT_KEEPALIVE_SECS,
            session_id: default_session_id(),
            use_daemon: true,
            daemon_socket: None,
            arm_sudo: true,
        }
    }
}

/// A default session id derived from the broker pid (stable for the process).
fn default_session_id() -> String {
    format!("sudo-{}", std::process::id())
}

/// Shared, immutable-after-bind context handed to each connection thread. Holds
/// the policy engine, the approval decider, the session/user stores, the audit
/// log, the request-id source, and the broker session id.
pub struct BrokerContext {
    /// The static policy engine (allowlist + dynamic toggle).
    pub engine: PolicyEngine,
    /// The approval decider escalation blocks on. `None` means dynamic requests
    /// are disabled (M1 behavior: would-be escalations deny immediately).
    pub decider: Option<Arc<dyn ApprovalDecider>>,
    /// Session-scoped persisted approvals/denials (in memory).
    pub session_store: SessionStore,
    /// User-scoped persisted approvals (JSON file).
    pub user_store: Option<UserStore>,
    /// The audit sink.
    pub audit: AuditLog,
    /// Source of approval-request ids.
    pub ids: RequestIdSource,
    /// Broker session id (for requests + audit).
    pub session_id: String,
    /// Whether the broker is armed (no password needed). M2 backend is the
    /// fallback `sudo -v`, which the broker arms at bind, so this is `true`.
    pub armed: bool,
    /// Prefer the privileged-daemon `RunElevated` backend when reachable (M7).
    pub use_daemon: bool,
    /// Explicit daemon socket path override (M7); `None` = standard resolution.
    pub daemon_socket: Option<PathBuf>,
    /// The decider a domain (egress) request blocks on. `None` ⇒ dynamic domain
    /// requests are not enabled for this session (a `RequestKind::Domain` is
    /// denied fail-closed). Set via [`BrokerContext::with_domain_support`].
    pub domain_decider: Option<Arc<dyn ApprovalDecider<DomainApprovalRequest>>>,
    /// Where an approved domain grant is applied (opens egress to the host).
    /// `None` ⇒ an approved domain request cannot be applied (fail-closed deny).
    pub grant_sink: Option<Arc<dyn EgressGrantSink>>,
}

impl BrokerContext {
    /// Build a context from a config, an optional decider, and an optional user
    /// store. The audit log defaults to the per-session state-dir sink.
    pub fn new(
        config: &BrokerConfig,
        decider: Option<Arc<dyn ApprovalDecider>>,
        user_store: Option<UserStore>,
    ) -> std::io::Result<Self> {
        let engine = PolicyEngine::new(&config.allowed_commands, config.allow_dynamic)
            .map_err(|e| std::io::Error::other(format!("invalid allowlist: {e}")))?;
        let audit = AuditLog::open_default(&config.session_id)?;
        Ok(Self {
            engine,
            decider,
            session_store: SessionStore::new(),
            user_store,
            audit,
            ids: RequestIdSource::default(),
            session_id: config.session_id.clone(),
            armed: true,
            use_daemon: config.use_daemon,
            daemon_socket: config.daemon_socket.clone(),
            domain_decider: None,
            grant_sink: None,
        })
    }

    /// Layer domain-egress support onto this context: register the decider a
    /// `RequestKind::Domain` blocks on and the sink an approved grant is applied
    /// through. Without this, domain requests fail closed (deny).
    pub fn with_domain_support(
        mut self,
        decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>>,
        grant_sink: Arc<dyn EgressGrantSink>,
    ) -> Self {
        self.domain_decider = Some(decider);
        self.grant_sink = Some(grant_sink);
        self
    }

    /// Build a context with an explicit audit log (used by tests / e2e).
    pub fn with_audit(
        config: &BrokerConfig,
        decider: Option<Arc<dyn ApprovalDecider>>,
        user_store: Option<UserStore>,
        audit: AuditLog,
    ) -> std::io::Result<Self> {
        let engine = PolicyEngine::new(&config.allowed_commands, config.allow_dynamic)
            .map_err(|e| std::io::Error::other(format!("invalid allowlist: {e}")))?;
        Ok(Self {
            engine,
            decider,
            session_store: SessionStore::new(),
            user_store,
            audit,
            ids: RequestIdSource::default(),
            session_id: config.session_id.clone(),
            armed: true,
            use_daemon: config.use_daemon,
            daemon_socket: config.daemon_socket.clone(),
            domain_decider: None,
            grant_sink: None,
        })
    }
}

/// A running broker. Owns the listener, the shared context, and the keepalive
/// task. Disarms (`sudo -k`) and removes the socket on drop.
pub struct Broker {
    listener: UnixListener,
    socket_path: PathBuf,
    ready_file: Option<PathBuf>,
    ctx: Arc<BrokerContext>,
    stop: Arc<AtomicBool>,
    expired: Arc<AtomicBool>,
    keepalive: Option<Keepalive>,
}

impl Broker {
    /// Bind the socket, validate the sudo credential (`sudo -v`), start the
    /// keepalive task, and write the ready-file. Fails closed: if `sudo -v`
    /// fails, the broker does not start.
    ///
    /// This is the M1-compatible entry point: dynamic requests, if enabled in
    /// the config, escalate to a [`PendingRegistry`](crate::PendingRegistry)
    /// decider that an out-of-process surface resolves. For full control over
    /// the decider / stores / audit sink, use [`Broker::bind_with`].
    pub fn bind(config: BrokerConfig) -> std::io::Result<Self> {
        Self::bind_with_domain(config, None)
    }

    /// Bind the standard sudo context (as [`Broker::bind`]) with optional
    /// domain-egress support layered on. When `domain` is `Some((decider, sink))`
    /// the SAME socket also serves `RequestKind::Domain` requests: the decider is
    /// what a domain request blocks on and `sink` applies an approved grant.
    ///
    /// This is the consolidation entry point: one broker, one socket, both the
    /// sudo and the egress verticals. A domain-only session (`config.arm_sudo ==
    /// false`, empty allowlist, `allow_dynamic == false`) binds and serves only
    /// domain requests; sudo requests are denied by the empty policy as before.
    pub fn bind_with_domain(
        config: BrokerConfig,
        domain: Option<DomainWiring>,
    ) -> std::io::Result<Self> {
        let decider: Option<Arc<dyn ApprovalDecider>> = if config.allow_dynamic {
            Some(Arc::new(crate::approval::PendingRegistry::new()))
        } else {
            None
        };
        let user_store = if config.allow_dynamic {
            UserStore::open_default().ok()
        } else {
            None
        };
        let mut ctx = BrokerContext::new(&config, decider, user_store)?;
        if let Some((domain_decider, grant_sink)) = domain {
            ctx = ctx.with_domain_support(domain_decider, grant_sink);
        }
        Self::bind_with(config, ctx)
    }

    /// Bind with a fully-constructed [`BrokerContext`] (custom decider, stores,
    /// or audit sink).
    pub fn bind_with(config: BrokerConfig, ctx: BrokerContext) -> std::io::Result<Self> {
        // Prepare the socket path: ensure parent dir (0700) and remove stale.
        if let Some(parent) = config.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        if config.socket_path.exists() {
            std::fs::remove_file(&config.socket_path)?;
        }

        // Validate/cache the session credential before accepting any client —
        // but only when the sudo vertical is armed. A domain-only broker never
        // touches the sudo credential (there is no privileged command to run).
        if config.arm_sudo {
            arming::validate_sudo()?;
        }

        let listener = UnixListener::bind(&config.socket_path)?;
        std::fs::set_permissions(&config.socket_path, std::fs::Permissions::from_mode(0o600))?;

        let stop = Arc::new(AtomicBool::new(false));
        let expired = Arc::new(AtomicBool::new(false));
        // The keepalive refreshes the sudo credential; a domain-only broker has
        // none, so it runs without a keepalive (nothing to expire).
        let keepalive = if config.arm_sudo {
            Some(Keepalive::spawn(
                Duration::from_secs(config.keepalive_secs.max(1)),
                Arc::clone(&expired),
                arming::refresh_sudo,
            ))
        } else {
            None
        };

        if let Some(ready) = &config.ready_file {
            std::fs::write(ready, format!("{}\n", std::process::id()))?;
        }

        Ok(Self {
            listener,
            socket_path: config.socket_path,
            ready_file: config.ready_file,
            ctx: Arc::new(ctx),
            stop,
            expired,
            keepalive,
        })
    }

    /// The bound socket path (useful for tests / env export).
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// A shareable stop flag; set it from a signal handler to end `serve`.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// The shared broker context (for an out-of-process surface to reach the
    /// decider / audit log).
    pub fn context(&self) -> Arc<BrokerContext> {
        Arc::clone(&self.ctx)
    }

    /// Serve connections until the stop flag is set or the credential expires.
    /// Each connection is handled on its own thread.
    pub fn serve(&self) -> std::io::Result<()> {
        self.listener.set_nonblocking(true)?;
        while !self.stop.load(Ordering::Relaxed) && !self.expired.load(Ordering::Relaxed) {
            match self.listener.accept() {
                Ok((stream, _addr)) => {
                    let ctx = Arc::clone(&self.ctx);
                    std::thread::spawn(move || {
                        handle_connection(stream, &ctx);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(ka) = self.keepalive.take() {
            ka.stop();
        }
        // Disarm: drop the cached sudo timestamp.
        arming::invalidate_sudo();
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(ready) = &self.ready_file {
            let _ = std::fs::remove_file(ready);
        }
    }
}

/// Handle a single shim connection: capture peer creds, receive the request +
/// FDs, evaluate policy, and run-or-deny. Always sends exactly one response.
pub fn handle_connection(mut stream: UnixStream, ctx: &BrokerContext) {
    // Capture verified peer credentials BEFORE any read.
    let peer = peer_identity(&stream);

    let (request, fds) = match recv_request_with_fds(&stream) {
        Ok(v) => v,
        Err(e) => {
            let _ = send_response(&mut stream, &BrokerResponse::broker_error(e.to_string()));
            return;
        }
    };

    // Dispatch on the request discriminant: sudo runs a command with the passed
    // stdio FDs; domain grants egress and passes no FDs.
    let resp = match request {
        RequestKind::Sudo(req) => evaluate_and_run(ctx, &req, &peer, &fds),
        RequestKind::Domain(req) => evaluate_domain(ctx, &req, &peer),
    };
    close_fds(&fds);
    let _ = send_response(&mut stream, &resp);
}

/// Core domain-egress decision path (the analog of [`evaluate_and_run`] for the
/// egress vertical), factored out so tests can drive it directly. Verify the
/// peer, normalize the host, raise the approval request on the domain decider,
/// block until a human decides, and apply the grant on approval. A domain
/// request SKIPS the FD-count check and the sudo policy engine entirely. Any
/// error — unverified peer, missing decider/sink, decider error, grant failure —
/// fails closed (deny), never falsely claiming egress opened.
fn evaluate_domain(
    ctx: &BrokerContext,
    request: &DomainRequest,
    peer: &PeerIdentity,
) -> BrokerResponse {
    // 1. Fail closed on an unverifiable peer — never trust the agent's claim.
    if !peer.is_verified() {
        return BrokerResponse::domain_denied(
            "egress denied: requester identity could not be verified",
        );
    }

    // 2. Normalize/validate the host (rejects bogus/injected values before they
    //    could reach the resolver control channel).
    let Some(host) = normalize_host(&request.host) else {
        return BrokerResponse::domain_denied(format!(
            "egress denied: '{}' is not a valid hostname",
            request.host
        ));
    };

    // 3. Fail closed when dynamic domain requests are not enabled for this
    //    session (no decider registered).
    let Some(decider) = &ctx.domain_decider else {
        return BrokerResponse::domain_denied(format!(
            "egress denied: '{host}' — dynamic domain requests are not enabled for this session"
        ));
    };

    // 4. Raise the approval request and BLOCK until a human decides.
    let approval = DomainApprovalRequest {
        id: ctx.ids.next(),
        session_id: ctx.session_id.clone(),
        requester: peer.clone(),
        host: host.clone(),
        reason: if request.reason.trim().is_empty() {
            None
        } else {
            Some(request.reason.clone())
        },
        cwd: request.cwd.clone(),
    };

    let outcome = match decider.decide(&approval) {
        Ok(o) => o,
        Err(e) => {
            return BrokerResponse::domain_denied(format!(
                "egress denied: approval request failed ({e})"
            ));
        }
    };

    // 5. Apply the decision.
    if !outcome.decision.is_allow() {
        return BrokerResponse::domain_denied(format!("egress to '{host}' denied by approver"));
    }

    // 6. Approved → apply the grant (open egress). A missing sink or a grant
    //    failure fails closed: never tell the agent egress is open when it is not.
    let Some(sink) = &ctx.grant_sink else {
        return BrokerResponse::domain_denied(format!(
            "egress to '{host}' approved but no grant sink is configured for this session"
        ));
    };
    if let Err(e) = sink.grant(&host) {
        return BrokerResponse::domain_denied(format!(
            "egress to '{host}' approved but could not be applied: {e}"
        ));
    }

    let scope_note = match &outcome.decision {
        Decision::AllowPersist { scope } | Decision::DenyPersist { scope } => {
            format!(" (scope: {scope:?})")
        }
        _ => String::new(),
    };
    BrokerResponse::domain_granted(format!(
        "granted: egress to '{host}' is now allowed{scope_note}; retry the connection"
    ))
}

/// Core decision + execution path, factored out so tests can drive it directly.
fn evaluate_and_run(
    ctx: &BrokerContext,
    request: &BrokerRequest,
    peer: &PeerIdentity,
    fds: &[std::os::unix::io::RawFd],
) -> BrokerResponse {
    if fds.len() < FD_COUNT {
        return BrokerResponse::broker_error("client did not pass stdin/stdout/stderr");
    }
    if request.args.is_empty() {
        return BrokerResponse::denied("no command supplied to sudo");
    }

    // Normalize + evaluate against the M0 policy engine.
    let cwd = PathBuf::from(&request.cwd);
    let (inv, outcome) =
        match ctx.engine.check(ElevationKind::Sudo, &request.args, cwd, peer.clone()) {
            Ok(v) => v,
            Err(e) => {
                // Parse errors (rejected front-end flags, no command) are denials.
                ctx.audit_decision(
                    peer,
                    &reconstruct_command(&request.args),
                    AuditDecision::Deny,
                    None,
                    Some(format!("{e}")),
                    None,
                );
                return BrokerResponse::denied(format!("sudo denied by policy: {e}"));
            }
        };

    match outcome {
        PolicyOutcome::Allow { .. } => {
            if request.grant_only {
                // `request-sudo` for an already-allowlisted command: nothing to
                // grant (the shim would run it directly), so report success.
                ctx.audit_decision(
                    peer,
                    &inv.canonical_command(),
                    AuditDecision::Allow,
                    None,
                    Some("request-sudo: already allowlisted".to_string()),
                    None,
                );
                grant_response(&inv)
            } else {
                run_and_audit(ctx, &inv, request, fds, None)
            }
        }
        PolicyOutcome::Escalate { reason } => {
            // M2: escalate to the approval bus, blocking until a decision.
            escalate(ctx, &inv, request, fds, &reason)
        }
        PolicyOutcome::Deny { reason } => {
            let msg = reason.deny_message(ctx.engine.allow_dynamic());
            ctx.audit_decision(
                peer,
                &inv.canonical_command(),
                AuditDecision::Deny,
                None,
                Some(format!("{reason:?}")),
                None,
            );
            BrokerResponse::denied(format!("sudo denied by policy: {msg}"))
        }
    }
}

/// Escalate a non-allowlisted invocation. First consult the session/user stores
/// (a persisted decision short-circuits the prompt); otherwise raise an approval
/// request and block on the decider. Fail-closed on any decider error.
fn escalate(
    ctx: &BrokerContext,
    inv: &SudoInvocation,
    request: &BrokerRequest,
    fds: &[std::os::unix::io::RawFd],
    reason: &crate::OutcomeReason,
) -> BrokerResponse {
    // Persisted decisions are keyed by (run-as identity, canonical command),
    // the pair the human sees in the prompt: a decision about a command run as
    // one identity never answers for the same command run as another.
    let key = ApprovalKey::for_invocation(inv);
    let command = key.command();

    // 1. Persisted session decision wins (auto-allow / auto-deny, no prompt).
    if let Some(decision) = ctx.session_store.lookup(&key) {
        return ctx.apply_persisted(inv, request, fds, decision, "session");
    }
    // 2. Persisted user decision next.
    if let Some(store) = &ctx.user_store {
        if let Some(decision) = store.lookup(&key) {
            return ctx.apply_persisted(inv, request, fds, decision, "user");
        }
    }

    // 3. No persisted decision: must prompt. Fail closed if no decider.
    let Some(decider) = &ctx.decider else {
        let msg = reason.deny_message(ctx.engine.allow_dynamic());
        ctx.audit_decision(
            &inv.peer,
            command,
            AuditDecision::Deny,
            None,
            Some("no approval decider configured".to_string()),
            None,
        );
        return BrokerResponse::denied(format!("sudo denied by policy: {msg}"));
    };

    // Audit the escalation itself before blocking on the human.
    let approval = SudoApprovalRequest {
        id: ctx.ids.next(),
        session_id: ctx.session_id.clone(),
        requester: inv.peer.clone(),
        command: command.to_string(),
        reason: request.reason.clone(),
        cwd: request.cwd.clone(),
        run_as: inv.run_as.display().to_string(),
        armed: ctx.armed,
    };
    ctx.audit_decision(
        &inv.peer,
        command,
        AuditDecision::Escalate,
        None,
        request.reason.clone(),
        None,
    );

    // Block until the human (or out-of-process surface) decides. Any error from
    // the decider — closed channel, transport failure, timeout — fails closed.
    let outcome = match decider.decide(&approval) {
        Ok(o) => o,
        Err(e) => {
            ctx.audit_decision(
                &inv.peer,
                command,
                AuditDecision::Deny,
                None,
                Some(format!("approval failed: {e}")),
                None,
            );
            return BrokerResponse::denied(format!("sudo denied: approval request failed ({e})"));
        }
    };

    ctx.apply_decision(inv, request, fds, outcome, &key)
}

impl BrokerContext {
    /// Apply a freshly-made approval decision: persist it under `key` (the
    /// invocation's run-as identity and canonical command) at the requested
    /// scope, then run (allow) or deny.
    fn apply_decision(
        &self,
        inv: &SudoInvocation,
        request: &BrokerRequest,
        fds: &[std::os::unix::io::RawFd],
        outcome: ApprovalOutcome,
        key: &ApprovalKey,
    ) -> BrokerResponse {
        let decision = outcome.decision.clone();
        let command = key.command();

        // Persist according to scope.
        match &decision {
            Decision::AllowPersist {
                scope: crate::PolicyScope::Session,
            }
            | Decision::DenyPersist {
                scope: crate::PolicyScope::Session,
            } => {
                self.session_store.record(key, decision.clone());
            }
            Decision::AllowPersist {
                scope: crate::PolicyScope::User,
            }
            | Decision::DenyPersist {
                scope: crate::PolicyScope::User,
            } => {
                if let Some(store) = &self.user_store {
                    // A user-store write failure must not turn an allow into a
                    // silent run with no record: log it, but the decision stands
                    // for this invocation (the human explicitly approved it).
                    let _ = store.record(key, decision.clone());
                }
            }
            _ => {}
        }

        if decision.is_allow() {
            if request.grant_only {
                // `request-sudo`: grant permission without running. Persist a
                // session-scoped allow so the agent's follow-up `sudo <cmd>`
                // (a normal, non-grant request) runs without re-prompting, even
                // when the approver chose a one-shot `Allow`.
                self.session_store.record(
                    key,
                    Decision::AllowPersist {
                        scope: crate::PolicyScope::Session,
                    },
                );
                self.audit_decision(
                    &inv.peer,
                    command,
                    AuditDecision::Allow,
                    scope_of(&decision),
                    Some("request-sudo: granted (not run)".to_string()),
                    None,
                );
                return grant_response(inv);
            }
            run_and_audit(self, inv, request, fds, Some(&decision))
        } else {
            self.audit_decision(
                &inv.peer,
                command,
                AuditDecision::Deny,
                scope_of(&decision),
                Some("denied by approver".to_string()),
                None,
            );
            BrokerResponse::denied("sudo denied by approver")
        }
    }

    /// Apply a previously-persisted decision (no prompt, no re-persist).
    fn apply_persisted(
        &self,
        inv: &SudoInvocation,
        request: &BrokerRequest,
        fds: &[std::os::unix::io::RawFd],
        decision: Decision,
        origin: &str,
    ) -> BrokerResponse {
        if decision.is_allow() {
            if request.grant_only {
                // Already granted this session/user; re-confirm without running.
                self.audit_decision(
                    &inv.peer,
                    &inv.canonical_command(),
                    AuditDecision::Allow,
                    scope_of(&decision),
                    Some(format!("request-sudo: already granted ({origin})")),
                    None,
                );
                return grant_response(inv);
            }
            run_and_audit(self, inv, request, fds, Some(&decision))
        } else {
            let command = inv.canonical_command();
            self.audit_decision(
                &inv.peer,
                &command,
                AuditDecision::Deny,
                scope_of(&decision),
                Some(format!("auto-denied ({origin} policy)")),
                None,
            );
            BrokerResponse::denied("sudo denied by policy: previously denied this session")
        }
    }

    /// Append one decision entry to the audit log (best-effort).
    fn audit_decision(
        &self,
        requester: &PeerIdentity,
        command: &str,
        decision: AuditDecision,
        scope: Option<crate::PolicyScope>,
        reason: Option<String>,
        exit_status: Option<i32>,
    ) {
        let mut entry = AuditEntry::now(
            self.session_id.clone(),
            requester.clone(),
            ElevationKind::Sudo,
            command,
            decision,
        )
        .with_reason(reason);
        entry.scope = scope;
        if let Some(code) = exit_status {
            entry = entry.with_exit_status(code);
        }
        let _ = self.audit.append(&entry);
    }
}

/// Run an approved invocation under `sudo -n` and audit the result (Allow with
/// the actual exit status). `persisted` carries the decision's scope, if any.
fn run_and_audit(
    ctx: &BrokerContext,
    inv: &SudoInvocation,
    request: &BrokerRequest,
    fds: &[std::os::unix::io::RawFd],
    persisted: Option<&Decision>,
) -> BrokerResponse {
    let command = inv.canonical_command();
    // Choose the privileged-execution backend: prefer the root daemon's
    // `RunElevated` path (no password, full terminal illusion) when a daemon is
    // reachable and `use_daemon` is set; otherwise fall back to `sudo -n`. Both
    // funnel through the shared `ah-pty-exec` helper so the terminal illusion is
    // identical.
    let backend = crate::Backend::select(ctx.use_daemon, ctx.daemon_socket.as_deref());
    // A minimal, policy-relevant environment for a daemon-run child. The
    // `sudo -n` fallback inherits the broker env directly and ignores this.
    let env: Vec<(String, String)> = std::env::var("PATH")
        .ok()
        .map(|p| vec![("PATH".to_string(), p)])
        .unwrap_or_default();
    match crate::pty_exec::run(&backend, inv, &request.cwd, fds, &env) {
        Ok(code) => {
            ctx.audit_decision(
                &inv.peer,
                &command,
                AuditDecision::Allow,
                persisted.and_then(scope_of),
                None,
                Some(code),
            );
            BrokerResponse {
                status: code,
                error: None,
                granted: None,
            }
        }
        Err(e) => {
            ctx.audit_decision(
                &inv.peer,
                &command,
                AuditDecision::Deny,
                None,
                Some(format!("broker failed to run sudo: {e}")),
                None,
            );
            BrokerResponse::broker_error(format!("broker failed to run sudo: {e}"))
        }
    }
}

/// A success response for a `request-sudo` grant: exit 0 with a human-readable
/// note on the (non-error) message channel describing what was granted. The
/// command is NOT run; the agent runs `sudo <cmd>` itself afterward.
fn grant_response(inv: &SudoInvocation) -> BrokerResponse {
    BrokerResponse {
        status: 0,
        error: Some(format!(
            "granted: '{}' may now run as {} via sudo",
            inv.canonical_command(),
            inv.run_as.display()
        )),
        granted: None,
    }
}

/// The scope a persisted decision targets, if any.
fn scope_of(decision: &Decision) -> Option<crate::PolicyScope> {
    match decision {
        Decision::AllowPersist { scope } | Decision::DenyPersist { scope } => Some(*scope),
        _ => None,
    }
}

/// Best-effort reconstruction of a front-end command string for audit when the
/// parser rejected the argv before producing an invocation.
fn reconstruct_command(args: &[String]) -> String {
    shlex::try_join(args.iter().map(|s| s.as_str())).unwrap_or_else(|_| args.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PolicyScope;
    use crate::approval::MockDecider;

    fn verified_peer() -> PeerIdentity {
        PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        }
    }

    fn unverified_peer() -> PeerIdentity {
        PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        }
    }

    fn req(args: &[&str]) -> BrokerRequest {
        BrokerRequest {
            args: args.iter().map(|s| s.to_string()).collect(),
            cwd: "/tmp".to_string(),
            reason: None,
            grant_only: false,
        }
    }

    fn test_ctx(
        allowlist: &str,
        allow_dynamic: bool,
        decider: Option<Arc<dyn ApprovalDecider>>,
    ) -> (BrokerContext, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = BrokerConfig::new(
            dir.path().join("socket"),
            allowlist.to_string(),
            allow_dynamic,
        );
        config.session_id = "test-sess".to_string();
        let audit = AuditLog::to_file(dir.path().join("audit.jsonl"));
        let user_store = UserStore::open(dir.path().join("sudo-allowlist.json")).unwrap();
        let ctx = BrokerContext::with_audit(&config, decider, Some(user_store), audit).unwrap();
        (ctx, dir)
    }

    fn open_devnull_fds() -> Vec<std::os::unix::io::RawFd> {
        (0..3)
            .map(|_| {
                let f = std::fs::File::open("/dev/null").unwrap();
                use std::os::unix::io::IntoRawFd;
                f.into_raw_fd()
            })
            .collect()
    }

    // A request from a peer whose credentials could not be verified must be
    // denied — we exercise the real evaluate path (no faking of is_verified).
    #[test]
    fn test_broker_rejects_unverified_peer() {
        let (ctx, _dir) = test_ctx("echo *", false, None);
        let fds = open_devnull_fds();
        let resp = evaluate_and_run(
            &ctx,
            &req(&["sudo", "echo", "hi"]),
            &unverified_peer(),
            &fds,
        );
        close_fds(&fds);
        assert_eq!(resp.status, 126, "unverified peer must be denied with 126");
        let msg = resp.error.unwrap_or_default();
        assert!(
            msg.contains("identity could not be verified"),
            "deny message should cite peer verification, got: {msg}"
        );
    }

    #[test]
    fn test_missing_stdio_is_broker_error() {
        let (ctx, _dir) = test_ctx("echo *", false, None);
        let resp = evaluate_and_run(&ctx, &req(&["sudo", "echo", "hi"]), &verified_peer(), &[]);
        assert_eq!(resp.status, 1);
        assert!(resp.error.unwrap().contains("stdin/stdout/stderr"));
    }

    #[test]
    fn test_unlisted_denied_with_126_when_no_dynamic() {
        let (ctx, _dir) = test_ctx("echo *", false, None);
        let fds = open_devnull_fds();
        let resp = evaluate_and_run(
            &ctx,
            &req(&["sudo", "rm", "-rf", "/"]),
            &verified_peer(),
            &fds,
        );
        close_fds(&fds);
        assert_eq!(resp.status, 126);
        assert!(resp.error.unwrap().contains("denied by policy"));
    }

    // Escalation with a Deny decision must refuse without running, and audit it.
    #[test]
    fn test_escalate_deny_refuses() {
        let decider: Arc<dyn ApprovalDecider> = Arc::new(MockDecider::new(ApprovalOutcome::deny()));
        let (ctx, _dir) = test_ctx("echo *", true, Some(Arc::clone(&decider)));
        let fds = open_devnull_fds();
        let resp = evaluate_and_run(&ctx, &req(&["sudo", "id"]), &verified_peer(), &fds);
        close_fds(&fds);
        assert_eq!(resp.status, 126, "denied approval exits 126");
        // Audit recorded an escalate + a deny.
        let entries = ctx.audit.read_all().unwrap();
        assert!(entries.iter().any(|e| e.decision == AuditDecision::Escalate));
        assert!(entries.iter().any(|e| e.decision == AuditDecision::Deny));
    }

    // A failing decider must fail closed (deny), never run.
    #[test]
    fn test_failing_decider_fails_closed() {
        let decider: Arc<dyn ApprovalDecider> = Arc::new(MockDecider::failing());
        let (ctx, _dir) = test_ctx("echo *", true, Some(decider));
        let fds = open_devnull_fds();
        let resp = evaluate_and_run(&ctx, &req(&["sudo", "id"]), &verified_peer(), &fds);
        close_fds(&fds);
        assert_eq!(resp.status, 126);
        assert!(resp.error.unwrap().contains("approval request failed"));
    }

    // DenyPersist{Session} must auto-deny an identical second invocation WITHOUT
    // re-consulting the decider.
    #[test]
    fn test_deny_persist_session_auto_denies() {
        let decider = MockDecider::new(ApprovalOutcome::decision(Decision::DenyPersist {
            scope: PolicyScope::Session,
        }));
        let decider_dyn: Arc<dyn ApprovalDecider> = Arc::new(decider.clone());
        let (ctx, _dir) = test_ctx("echo *", true, Some(decider_dyn));

        let fds = open_devnull_fds();
        let r1 = evaluate_and_run(&ctx, &req(&["sudo", "id"]), &verified_peer(), &fds);
        close_fds(&fds);
        assert_eq!(r1.status, 126);

        let fds = open_devnull_fds();
        let r2 = evaluate_and_run(&ctx, &req(&["sudo", "id"]), &verified_peer(), &fds);
        close_fds(&fds);
        assert_eq!(r2.status, 126);

        assert_eq!(
            decider.call_count(),
            1,
            "second identical invocation must be auto-denied without prompting"
        );
    }

    // -----------------------------------------------------------------------
    // Persisted approvals are keyed by (run-as identity, canonical command).
    //
    // Spec § Decision values: `AllowPersist` auto-approves *identical*
    // invocations, and the identity a command runs as is part of the
    // invocation (`SudoInvocation::run_as`). Approving a command as `nobody`
    // must therefore never auto-approve the same command as root. The probes
    // below are `request-sudo` grants (`grant_only`), which run nothing: they
    // show whether the broker auto-approved (the decider was not consulted) or
    // prompted (it was).
    // -----------------------------------------------------------------------

    /// A `request-sudo`-style probe for `args`: decided, never run.
    fn grant_probe(args: &[&str]) -> BrokerRequest {
        BrokerRequest {
            grant_only: true,
            ..req(args)
        }
    }

    /// Send one grant probe through the real decision path.
    fn probe(ctx: &BrokerContext, args: &[&str]) -> BrokerResponse {
        let fds = open_devnull_fds();
        let resp = evaluate_and_run(ctx, &grant_probe(args), &verified_peer(), &fds);
        close_fds(&fds);
        resp
    }

    /// A context for the broker session `session_id` over the user store at
    /// `user_store_path`. Two of these over one path model two sessions of the
    /// same user, which is what the user store spans.
    fn session_ctx(
        dir: &Path,
        session_id: &str,
        user_store_path: &Path,
        decider: Arc<dyn ApprovalDecider>,
    ) -> BrokerContext {
        let mut config = BrokerConfig::new(
            dir.join(format!("{session_id}.sock")),
            "echo *".to_string(),
            true,
        );
        config.session_id = session_id.to_string();
        let audit = AuditLog::to_file(dir.join(format!("{session_id}-audit.jsonl")));
        let user_store = UserStore::open(user_store_path.to_path_buf()).unwrap();
        BrokerContext::with_audit(&config, Some(decider), Some(user_store), audit).unwrap()
    }

    // `AllowPersist{Session}` given for `id` as `nobody` must not auto-approve
    // `id` as root; the same identity and command still auto-approves.
    #[test]
    fn test_session_store_allow_as_nobody_does_not_auto_approve_root() {
        let mock: MockDecider =
            MockDecider::new(ApprovalOutcome::decision(Decision::AllowPersist {
                scope: PolicyScope::Session,
            }));
        let decider: Arc<dyn ApprovalDecider> = Arc::new(mock.clone());
        let (ctx, _dir) = test_ctx("echo *", true, Some(decider));

        // The human approves `id` as `nobody` for the rest of the session.
        let first = probe(&ctx, &["sudo", "-u", "nobody", "id"]);
        assert_eq!(first.status, 0, "approved grant exits 0: {:?}", first.error);
        assert_eq!(mock.call_count(), 1, "the first request prompts");

        // Control: the same identity and command is auto-approved.
        let again = probe(&ctx, &["sudo", "-u", "nobody", "id"]);
        assert_eq!(
            again.status, 0,
            "same identity auto-approves: {:?}",
            again.error
        );
        assert_eq!(
            mock.call_count(),
            1,
            "the same identity and command must not prompt again"
        );

        // The same command as root is a different invocation: it must prompt.
        let _ = probe(&ctx, &["sudo", "id"]);
        assert_eq!(
            mock.call_count(),
            2,
            "a session approval of `id` as nobody must not auto-approve `id` as root"
        );
        assert_eq!(mock.asked()[1].run_as, "root", "the prompt must name root");
    }

    // `AllowPersist{User}` given for `id` as `nobody` in one session must not
    // auto-approve `id` as root in the next session, which shares the user
    // store; the same identity and command still auto-approves there.
    #[test]
    fn test_user_store_allow_as_nobody_does_not_auto_approve_root_next_session() {
        let dir = tempfile::tempdir().unwrap();
        let user_store_path = dir.path().join("sudo-allowlist.json");

        // Session 1: the human approves `id` as `nobody` for the user.
        let approver = MockDecider::new(ApprovalOutcome::decision(Decision::AllowPersist {
            scope: PolicyScope::User,
        }));
        let first_session = session_ctx(
            dir.path(),
            "sess-1",
            &user_store_path,
            Arc::new(approver.clone()),
        );
        let granted = probe(&first_session, &["sudo", "-u", "nobody", "id"]);
        assert_eq!(
            granted.status, 0,
            "approved grant exits 0: {:?}",
            granted.error
        );
        assert_eq!(approver.call_count(), 1, "the first request prompts");
        drop(first_session);

        // Session 2 starts with an empty session store, so only the user store
        // carries the approval. Its human denies whatever it is asked.
        let denier: MockDecider = MockDecider::new(ApprovalOutcome::deny());
        let next_session = session_ctx(
            dir.path(),
            "sess-2",
            &user_store_path,
            Arc::new(denier.clone()),
        );

        // Control: the same identity and command is auto-approved.
        let again = probe(&next_session, &["sudo", "-u", "nobody", "id"]);
        assert_eq!(
            again.status, 0,
            "a user approval carries over to the next session: {:?}",
            again.error
        );
        assert_eq!(
            denier.call_count(),
            0,
            "the same identity and command must not prompt"
        );

        // The same command as root must prompt, and is refused here.
        let as_root = probe(&next_session, &["sudo", "id"]);
        assert_eq!(
            denier.call_count(),
            1,
            "a user approval of `id` as nobody must not auto-approve `id` as root"
        );
        assert_eq!(
            as_root.status, 126,
            "the refused prompt denies: {:?}",
            as_root.error
        );
        assert_eq!(
            denier.asked()[0].run_as,
            "root",
            "the prompt must name root"
        );
    }

    // A user store written before approvals carried an identity holds
    // command-only keys. Loading it must drop them, never map them to root (or
    // to any other identity): the command prompts again as every identity.
    #[test]
    fn test_user_store_legacy_command_only_entry_no_longer_auto_approves() {
        let dir = tempfile::tempdir().unwrap();
        let user_store_path = dir.path().join("sudo-allowlist.json");

        // The exact command string the broker computes for `sudo id` on this
        // host (the program is resolved and canonicalized against PATH).
        let engine = PolicyEngine::new("echo *", true).unwrap();
        let command = engine
            .normalize(
                ElevationKind::Sudo,
                &["sudo".to_string(), "id".to_string()],
                PathBuf::from("/tmp"),
                verified_peer(),
            )
            .unwrap()
            .canonical_command();

        // The legacy on-disk shape, written literally: a flat
        // `{command: decision}` object approving that command for the user.
        let legacy = format!(
            r#"{{ {}: {{ "AllowPersist": {{ "scope": "User" }} }} }}"#,
            serde_json::to_string(&command).unwrap()
        );
        std::fs::write(&user_store_path, legacy).unwrap();

        let denier = MockDecider::new(ApprovalOutcome::deny());
        let ctx = session_ctx(
            dir.path(),
            "sess-legacy",
            &user_store_path,
            Arc::new(denier.clone()),
        );

        // As root: the legacy entry is never read as a root approval.
        let as_root = probe(&ctx, &["sudo", "id"]);
        assert_eq!(
            denier.call_count(),
            1,
            "a command-only legacy approval must not auto-approve `id` as root"
        );
        assert_eq!(
            as_root.status, 126,
            "the refused prompt denies: {:?}",
            as_root.error
        );

        // As another identity: the entry is dropped, not re-keyed to anyone.
        let as_nobody = probe(&ctx, &["sudo", "-u", "nobody", "id"]);
        assert_eq!(
            denier.call_count(),
            2,
            "a command-only legacy approval must not auto-approve `id` as nobody"
        );
        assert_eq!(
            as_nobody.status, 126,
            "the refused prompt denies: {:?}",
            as_nobody.error
        );
    }
}

/// Domain (egress) request-path tests: the same broker socket serves
/// `RequestKind::Domain` via [`evaluate_domain`]. These prove the consolidated
/// vertical — deny-by-default, fail-closed on every error, grant on approve —
/// exactly as the standalone egress broker did before consolidation.
#[cfg(test)]
mod domain_tests {
    use super::*;
    use crate::approval::{MockDecider, PendingRegistry};
    use crate::domain::RecordingGrantSink;
    use crate::{ApprovalOutcome, PolicyScope};

    fn verified_peer() -> PeerIdentity {
        PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        }
    }

    fn unverified_peer() -> PeerIdentity {
        PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        }
    }

    fn ctx_with(
        decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>>,
        sink: Arc<dyn EgressGrantSink>,
    ) -> BrokerContext {
        let dir = tempfile::tempdir().unwrap();
        let mut config = BrokerConfig::new(dir.path().join("socket"), String::new(), false);
        config.session_id = "test-sess".to_string();
        config.arm_sudo = false;
        let audit = AuditLog::to_file(dir.path().join("audit.jsonl"));
        BrokerContext::with_audit(&config, None, None, audit)
            .unwrap()
            .with_domain_support(decider, sink)
    }

    fn req(host: &str) -> DomainRequest {
        DomainRequest {
            host: host.to_string(),
            reason: "need it".to_string(),
            cwd: "/tmp".to_string(),
        }
    }

    #[test]
    fn unverified_peer_denied() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::allow()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate_domain(&ctx, &req("api.example.com"), &unverified_peer());
        assert_eq!(resp.granted, Some(false));
        assert!(resp.error.unwrap().contains("could not be verified"));
        assert!(sink.granted().is_empty(), "no grant on an unverified peer");
    }

    #[test]
    fn approved_request_applies_grant() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::allow()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate_domain(&ctx, &req("API.Example.com."), &verified_peer());
        assert_eq!(resp.granted, Some(true), "message: {:?}", resp.error);
        // The grant was applied with the NORMALIZED host.
        assert_eq!(sink.granted(), vec!["api.example.com"]);
    }

    #[test]
    fn denied_request_applies_no_grant() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::deny()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate_domain(&ctx, &req("api.example.com"), &verified_peer());
        assert_eq!(resp.granted, Some(false));
        assert!(sink.granted().is_empty());
    }

    #[test]
    fn failing_decider_fails_closed() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::failing());
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate_domain(&ctx, &req("api.example.com"), &verified_peer());
        assert_eq!(resp.granted, Some(false));
        assert!(resp.error.unwrap().contains("approval request failed"));
        assert!(sink.granted().is_empty());
    }

    #[test]
    fn grant_failure_fails_closed() {
        let sink = Arc::new(RecordingGrantSink::failing());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::allow()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate_domain(&ctx, &req("api.example.com"), &verified_peer());
        assert_eq!(
            resp.granted,
            Some(false),
            "approved but grant failed → deny"
        );
        assert!(resp.error.unwrap().contains("could not be applied"));
    }

    #[test]
    fn bogus_host_denied() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::allow()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate_domain(&ctx, &req("http://evil.com/path"), &verified_peer());
        assert_eq!(resp.granted, Some(false));
        assert!(sink.granted().is_empty());
    }

    #[test]
    fn no_decider_fails_closed() {
        // A domain request with no domain decider registered must fail closed.
        let dir = tempfile::tempdir().unwrap();
        let mut config = BrokerConfig::new(dir.path().join("socket"), String::new(), false);
        config.arm_sudo = false;
        let audit = AuditLog::to_file(dir.path().join("audit.jsonl"));
        let ctx = BrokerContext::with_audit(&config, None, None, audit).unwrap();
        let resp = evaluate_domain(&ctx, &req("api.example.com"), &verified_peer());
        assert_eq!(resp.granted, Some(false));
        assert!(resp.error.unwrap().contains("not enabled"));
    }

    // The focused broker + approval-bus + grant-application proof: a request
    // parks on the PendingRegistry; resolving it Allow drives the grant.
    #[test]
    fn pending_registry_request_resolve_grants() {
        let sink = Arc::new(RecordingGrantSink::new());
        let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> = Arc::new(registry.clone());
        let ctx = Arc::new(ctx_with(decider, sink.clone()));

        let ctx_bg = Arc::clone(&ctx);
        let handle = std::thread::spawn(move || {
            evaluate_domain(&ctx_bg, &req("granted.test"), &verified_peer())
        });

        // Wait for the request to show up as pending, then approve it.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while registry.list_pending().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let pending = registry.list_pending();
        assert_eq!(pending.len(), 1, "request should be pending");
        assert_eq!(pending[0].host, "granted.test");

        assert!(registry.resolve(
            pending[0].id,
            ApprovalOutcome::decision(Decision::AllowPersist {
                scope: PolicyScope::Session
            })
        ));

        let resp = handle.join().unwrap();
        assert_eq!(resp.granted, Some(true), "message: {:?}", resp.error);
        assert_eq!(sink.granted(), vec!["granted.test"]);
    }
}
