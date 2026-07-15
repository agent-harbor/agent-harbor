// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The egress-broker server: listen on a Unix socket, verify each peer, raise a
//! [`DomainApprovalRequest`] on the reused approval bus, BLOCK on the decider,
//! and — on approval — apply the grant by opening egress to the host via the
//! [`EgressGrantSink`].
//!
//! This mirrors `ah_sudo_broker::server` but is much thinner: a domain request
//! passes no FDs and runs no command, so there is no policy engine, no allowlist
//! fast-path, and no privileged execution — every request that is not
//! auto-approved goes to the human, and an approval is applied as an `AddHost`
//! grant, not a command run. Deny-by-default and fail-closed throughout.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ah_sudo_broker::{ApprovalDecider, Decision, PeerIdentity, RequestIdSource, peer_identity};

use crate::grant::EgressGrantSink;
use crate::transport::{DomainRequest, DomainResponse, recv_json, send_json};
use crate::{DomainApprovalRequest, normalize_host};

/// Configuration for a domain-broker server instance.
pub struct DomainBrokerConfig {
    /// Path to bind the Unix listening socket (mode forced to 0600).
    pub socket_path: PathBuf,
    /// Optional ready-file written with the broker pid once listening.
    pub ready_file: Option<PathBuf>,
    /// Session id recorded in approval requests.
    pub session_id: String,
}

impl DomainBrokerConfig {
    /// Build with a generated session id.
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            ready_file: None,
            session_id: default_session_id(),
        }
    }
}

fn default_session_id() -> String {
    format!("egress-{}", std::process::id())
}

/// Shared, immutable-after-bind context handed to each connection thread.
pub struct DomainBrokerContext {
    /// The approval decider each request blocks on (a [`PendingRegistry`] in
    /// production; a `MockDecider` in tests). Reused verbatim from the sudo bus.
    ///
    /// [`PendingRegistry`]: ah_sudo_broker::PendingRegistry
    pub decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>>,
    /// Where an approved grant is applied (opens egress to the host).
    pub grant_sink: Arc<dyn EgressGrantSink>,
    /// Source of approval-request ids.
    pub ids: RequestIdSource,
    /// Broker session id (recorded in requests).
    pub session_id: String,
}

impl DomainBrokerContext {
    /// Build a context from a decider and a grant sink.
    pub fn new(
        config: &DomainBrokerConfig,
        decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>>,
        grant_sink: Arc<dyn EgressGrantSink>,
    ) -> Self {
        Self {
            decider,
            grant_sink,
            ids: RequestIdSource::default(),
            session_id: config.session_id.clone(),
        }
    }
}

/// A running domain broker. Owns the listener and the shared context; removes the
/// socket on drop.
pub struct DomainBroker {
    listener: UnixListener,
    socket_path: PathBuf,
    ready_file: Option<PathBuf>,
    ctx: Arc<DomainBrokerContext>,
    stop: Arc<AtomicBool>,
}

impl DomainBroker {
    /// Bind the socket (mode 0600 in a 0700 parent) and write the ready-file.
    /// Fail-closed: any bind error prevents the broker from starting.
    pub fn bind(config: DomainBrokerConfig, ctx: DomainBrokerContext) -> std::io::Result<Self> {
        if let Some(parent) = config.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        if config.socket_path.exists() {
            std::fs::remove_file(&config.socket_path)?;
        }

        let listener = UnixListener::bind(&config.socket_path)?;
        std::fs::set_permissions(&config.socket_path, std::fs::Permissions::from_mode(0o600))?;

        if let Some(ready) = &config.ready_file {
            std::fs::write(ready, format!("{}\n", std::process::id()))?;
        }

        Ok(Self {
            listener,
            socket_path: config.socket_path,
            ready_file: config.ready_file,
            ctx: Arc::new(ctx),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    /// The bound socket path (useful for tests / env export).
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// A shareable stop flag; set it to end `serve`.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// The shared broker context (for an out-of-process surface to reach the
    /// decider).
    pub fn context(&self) -> Arc<DomainBrokerContext> {
        Arc::clone(&self.ctx)
    }

    /// Serve connections until the stop flag is set. Each connection is handled
    /// on its own thread (the decider blocks per-request on a human).
    pub fn serve(&self) -> std::io::Result<()> {
        self.listener.set_nonblocking(true)?;
        while !self.stop.load(Ordering::Relaxed) {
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

impl Drop for DomainBroker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(ready) = &self.ready_file {
            let _ = std::fs::remove_file(ready);
        }
    }
}

/// Handle a single `request-domain` connection: capture verified peer creds,
/// receive the request, evaluate, and reply with exactly one response.
pub fn handle_connection(mut stream: UnixStream, ctx: &DomainBrokerContext) {
    // Capture verified peer credentials BEFORE any read (fail-closed).
    let peer = peer_identity(&stream);

    let request: DomainRequest = match recv_json(&mut stream) {
        Ok(v) => v,
        Err(e) => {
            let _ = send_json(
                &mut stream,
                &DomainResponse::denied(format!("egress broker error: {e}")),
            );
            return;
        }
    };

    let resp = evaluate(ctx, &request, &peer);
    let _ = send_json(&mut stream, &resp);
}

/// Core decision path, factored out so tests can drive it directly. Verify the
/// peer, normalize the host, raise the approval request, block on the decider,
/// and apply the grant on approval. Any error fails closed (deny).
fn evaluate(
    ctx: &DomainBrokerContext,
    request: &DomainRequest,
    peer: &PeerIdentity,
) -> DomainResponse {
    // 1. Fail closed on an unverifiable peer — never trust the agent's claim.
    if !peer.is_verified() {
        return DomainResponse::denied("egress denied: requester identity could not be verified");
    }

    // 2. Normalize/validate the host (rejects bogus/injected values before they
    //    could reach the resolver control channel).
    let Some(host) = normalize_host(&request.host) else {
        return DomainResponse::denied(format!(
            "egress denied: '{}' is not a valid hostname",
            request.host
        ));
    };

    // 3. Raise the approval request and BLOCK until a human decides.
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

    let outcome = match ctx.decider.decide(&approval) {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(
                target: "ah::egress::broker",
                host = %host,
                error = %e,
                "EG0: approval failed — denying egress request (fail-closed)"
            );
            return DomainResponse::denied(format!("egress denied: approval request failed ({e})"));
        }
    };

    // 4. Apply the decision.
    if !outcome.decision.is_allow() {
        tracing::info!(
            target: "ah::egress::broker",
            host = %host,
            "EG0: egress request denied by approver"
        );
        return DomainResponse::denied(format!("egress to '{host}' denied by approver"));
    }

    // 5. Approved → apply the grant (open egress). A grant-application failure
    //    fails closed: we do NOT tell the agent egress is open when it is not.
    if let Err(e) = ctx.grant_sink.grant(&host) {
        tracing::error!(
            target: "ah::egress::broker",
            host = %host,
            error = %e,
            "EG0: approved but grant application failed — denying (fail-closed)"
        );
        return DomainResponse::denied(format!(
            "egress to '{host}' approved but could not be applied: {e}"
        ));
    }

    let scope_note = match &outcome.decision {
        Decision::AllowPersist { scope } | Decision::DenyPersist { scope } => {
            format!(" (scope: {scope:?})")
        }
        _ => String::new(),
    };
    tracing::info!(
        target: "ah::egress::broker",
        host = %host,
        "EG0: egress granted — host admitted to the running allowlist"
    );
    DomainResponse::granted(format!(
        "granted: egress to '{host}' is now allowed{scope_note}; retry the connection"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_sudo_broker::{ApprovalOutcome, MockDecider, PendingRegistry, PolicyScope};

    use crate::grant::RecordingGrantSink;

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
    ) -> DomainBrokerContext {
        let config = DomainBrokerConfig {
            socket_path: PathBuf::from("/unused"),
            ready_file: None,
            session_id: "test-sess".to_string(),
        };
        DomainBrokerContext::new(&config, decider, sink)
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
        let resp = evaluate(&ctx, &req("api.example.com"), &unverified_peer());
        assert!(!resp.granted);
        assert!(resp.message.contains("could not be verified"));
        assert!(sink.granted().is_empty(), "no grant on an unverified peer");
    }

    #[test]
    fn approved_request_applies_grant() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::allow()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate(&ctx, &req("API.Example.com."), &verified_peer());
        assert!(resp.granted, "message: {}", resp.message);
        // The grant was applied with the NORMALIZED host.
        assert_eq!(sink.granted(), vec!["api.example.com"]);
    }

    #[test]
    fn denied_request_applies_no_grant() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::deny()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate(&ctx, &req("api.example.com"), &verified_peer());
        assert!(!resp.granted);
        assert!(sink.granted().is_empty());
    }

    #[test]
    fn failing_decider_fails_closed() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::failing());
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate(&ctx, &req("api.example.com"), &verified_peer());
        assert!(!resp.granted);
        assert!(resp.message.contains("approval request failed"));
        assert!(sink.granted().is_empty());
    }

    #[test]
    fn grant_failure_fails_closed() {
        let sink = Arc::new(RecordingGrantSink::failing());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::allow()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate(&ctx, &req("api.example.com"), &verified_peer());
        assert!(!resp.granted, "approved but grant failed → deny");
        assert!(resp.message.contains("could not be applied"));
    }

    #[test]
    fn bogus_host_denied() {
        let sink = Arc::new(RecordingGrantSink::new());
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> =
            Arc::new(MockDecider::new(ApprovalOutcome::allow()));
        let ctx = ctx_with(decider, sink.clone());
        let resp = evaluate(&ctx, &req("http://evil.com/path"), &verified_peer());
        assert!(!resp.granted);
        assert!(sink.granted().is_empty());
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
        let handle =
            std::thread::spawn(move || evaluate(&ctx_bg, &req("granted.test"), &verified_peer()));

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
        assert!(resp.granted, "message: {}", resp.message);
        assert_eq!(sink.granted(), vec!["granted.test"]);
    }
}
