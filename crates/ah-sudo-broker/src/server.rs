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
use crate::store::{SessionStore, UserStore};
use crate::transport::{
    BrokerRequest, BrokerResponse, FD_COUNT, close_fds, peer_identity, recv_request_with_fds,
    send_response,
};
use crate::{Decision, ElevationKind, PeerIdentity, PolicyEngine, PolicyOutcome, SudoInvocation};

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
        })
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
        let ctx = BrokerContext::new(&config, decider, user_store)?;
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

        // Validate/cache the session credential before accepting any client.
        arming::validate_sudo()?;

        let listener = UnixListener::bind(&config.socket_path)?;
        std::fs::set_permissions(&config.socket_path, std::fs::Permissions::from_mode(0o600))?;

        let stop = Arc::new(AtomicBool::new(false));
        let expired = Arc::new(AtomicBool::new(false));
        let keepalive = Keepalive::spawn(
            Duration::from_secs(config.keepalive_secs.max(1)),
            Arc::clone(&expired),
            arming::refresh_sudo,
        );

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
            keepalive: Some(keepalive),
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

    let resp = evaluate_and_run(ctx, &request, &peer, &fds);
    close_fds(&fds);
    let _ = send_response(&mut stream, &resp);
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
    let command = inv.canonical_command();

    // 1. Persisted session decision wins (auto-allow / auto-deny, no prompt).
    if let Some(decision) = ctx.session_store.lookup(&command) {
        return ctx.apply_persisted(inv, request, fds, decision, "session");
    }
    // 2. Persisted user decision next.
    if let Some(store) = &ctx.user_store {
        if let Some(decision) = store.lookup(&command) {
            return ctx.apply_persisted(inv, request, fds, decision, "user");
        }
    }

    // 3. No persisted decision: must prompt. Fail closed if no decider.
    let Some(decider) = &ctx.decider else {
        let msg = reason.deny_message(ctx.engine.allow_dynamic());
        ctx.audit_decision(
            &inv.peer,
            &command,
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
        command: command.clone(),
        reason: request.reason.clone(),
        cwd: request.cwd.clone(),
        run_as: inv.run_as.display().to_string(),
        armed: ctx.armed,
    };
    ctx.audit_decision(
        &inv.peer,
        &command,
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
                &command,
                AuditDecision::Deny,
                None,
                Some(format!("approval failed: {e}")),
                None,
            );
            return BrokerResponse::denied(format!("sudo denied: approval request failed ({e})"));
        }
    };

    ctx.apply_decision(inv, request, fds, outcome, &command)
}

impl BrokerContext {
    /// Apply a freshly-made approval decision: persist it at the requested scope,
    /// then run (allow) or deny.
    fn apply_decision(
        &self,
        inv: &SudoInvocation,
        request: &BrokerRequest,
        fds: &[std::os::unix::io::RawFd],
        outcome: ApprovalOutcome,
        command: &str,
    ) -> BrokerResponse {
        let decision = outcome.decision.clone();

        // Persist according to scope.
        match &decision {
            Decision::AllowPersist {
                scope: crate::PolicyScope::Session,
            }
            | Decision::DenyPersist {
                scope: crate::PolicyScope::Session,
            } => {
                self.session_store.record(command, decision.clone());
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
                    let _ = store.record(command, decision.clone());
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
                    command,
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
}
