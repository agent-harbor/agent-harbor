// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA7 / DMI-AREQ1: the daemon's desktop-input authorization over the real
//! control socket.
//!
//! `specs/Computer-Use/Computer-Use.md` § "Authorization of a desktop request"
//! requires that the daemon, which holds one standing Accessibility and
//! Screen Recording grant, answers a desktop request only for a caller it can
//! place: same user only, an attested Agent Harbor client for the user's own
//! sessions, and a per-session capability plus per-session consent for a
//! sandboxed (agent-launched) caller. It also requires an audit line per
//! request with no typed text, a per-session rate limit, a kill switch, and a
//! structured `grant-missing` when the grant is absent.
//!
//! # What is real
//!
//! * The control socket, the connection loop
//!   (`ah_server::rpc::server::serve_daemon_control_socket`), the wire codec and
//!   the client helpers (`ah_server::rpc::client`).
//! * The caller's kernel credentials: the user-path cells connect from this
//!   test process, and the sandboxed cells connect from a real sandboxed
//!   process (`ah_ipc::peer::sandboxed_peer`: a PID and user namespace on
//!   Linux, a Seatbelt profile on macOS), exactly as the steering gate's tests
//!   do (`control_plane_steering_gate.rs`).
//!
//! # Fakes, and why each is needed (mock justification)
//!
//! * [`FakeBackend`] replaces only the OS input and capture API. Real AX and
//!   `CGEvent` calls need a logged-in Mac, a granted Agent Harbor identity and
//!   a display; none exists on a hermetic CI runner. The fake records the
//!   calling pid so a test can see which process performed the action.
//! * [`ManualClock`] replaces wall time, because the rate limit's refill and a
//!   capability's expiry must be tested without sleeping for minutes.
//! * [`ScriptedConsent`] replaces the native confirmation dialog. That dialog
//!   is Agent Harbor's own, not scriptable by an agent, and it needs a window
//!   server, so a test answers it.
//! * [`RecordingAudit`] and [`RecordingIndicator`] replace the log and the
//!   tray, so the test can read what was emitted.
//!
//! The same-user cell and the other-user cell use [`classify`] on
//! [`PeerFacts`] values. A test cannot produce a connection from another
//! uid without root, so that matrix is a pure function over the kernel facts
//! the production code reads, and its inputs are stated in each row.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // test diagnostics go to the console

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::control_plane_wire::{
    ControlRequest, ControlResponse, DesktopGrantsRequest, DesktopRequest,
    MintDesktopCapabilityRequest,
};
use ah_core::desktop_input::{
    CODE_BACKEND_UNAVAILABLE, CODE_GRANT_MISSING, CODE_KILL_SWITCH, CODE_NOT_AUTHORIZED,
    CODE_RATE_LIMITED, DesktopOp, Grant, GrantState,
};
use ah_ipc::{BoxedIpcStream, CodeSignatureAttestation, SandboxAttestation};
use ah_server::desktop_input::{
    Caller, ConsentRequest, DesktopBackend, DesktopService, DesktopServiceOptions, FakeBackend,
    IndicatorEvent, ManualClock, PeerFacts, RateLimit, RecordingAudit, RecordingIndicator,
    ScriptedConsent, classify,
};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::test_support::NullTaskManager;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// What a test wires into the daemon: the service and its observable parts.
struct Daemon {
    service: Arc<DesktopService>,
    backend: Arc<FakeBackend>,
    audit: Arc<RecordingAudit>,
    clock: Arc<ManualClock>,
    consent: Arc<ScriptedConsent>,
    indicator: Arc<RecordingIndicator>,
}

impl Daemon {
    /// A daemon with every grant given, consent answered `consent`, and the
    /// production rate limit (20 events per second, burst 50).
    fn granted(consent: bool) -> Self {
        Self::with_backend(FakeBackend::granted(), consent)
    }

    fn with_backend(backend: Arc<FakeBackend>, consent: bool) -> Self {
        let audit = Arc::new(RecordingAudit::default());
        let clock = Arc::new(ManualClock::default());
        let consent_prompt = Arc::new(ScriptedConsent::new(consent));
        let indicator = Arc::new(RecordingIndicator::default());
        let service = DesktopService::new(
            backend.clone(),
            DesktopServiceOptions {
                clock: clock.clone(),
                audit: audit.clone(),
                consent: consent_prompt.clone(),
                indicator: indicator.clone(),
                rate: RateLimit::default(),
            },
        );
        Self {
            service: Arc::new(service),
            backend,
            audit,
            clock,
            consent: consent_prompt,
            indicator,
        }
    }
}

/// Serve one connection per accepted client on `socket`, as the daemon does.
/// `attested` false serves every connection as an unattested peer.
async fn serve(socket: PathBuf, desktop: Option<Arc<DesktopService>>, attested: bool) {
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the control socket");
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
        let control = if attested {
            ControlPeer::new(peer, None)
        } else {
            ControlPeer::anonymous()
        };
        let desktop = desktop.clone();
        tokio::spawn(async move {
            let _ = serve_daemon_control_socket(
                Arc::new(NullTaskManager),
                stream,
                None,
                None,
                None,
                control.with_desktop_service(desktop),
                None,
            )
            .await;
        });
    }
}

async fn wait_for(socket: &Path) {
    for _ in 0..200 {
        if socket.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the control socket was never bound: {}", socket.display());
}

/// A connection from this process, which the kernel attests as unsandboxed
/// and owned by this user: the user path.
async fn connect(socket: &Path) -> BoxedIpcStream {
    Box::new(
        tokio::net::UnixStream::connect(socket)
            .await
            .expect("connect to the control socket"),
    )
}

fn click(x: f64, y: f64) -> DesktopOp {
    DesktopOp::Click {
        x,
        y,
        button: "left".to_string(),
        app: None,
    }
}

fn typed(text: &str) -> DesktopOp {
    DesktopOp::Type {
        text: text.to_string(),
        app: None,
    }
}

/// The reply to one desktop input request from a user connection.
async fn user_desktop(
    stream: &mut BoxedIpcStream,
    session_id: &str,
    capability: &str,
    op: &DesktopOp,
) -> ah_core::control_plane_wire::DesktopResponse {
    ah_server::rpc::client::desktop_on_stream(stream, 1, session_id, capability, op)
        .await
        .expect("the daemon answers a desktop request")
}

/// Mint a capability from the user connection, as `ah desktop session` would.
async fn mint(
    stream: &mut BoxedIpcStream,
    session_id: &str,
    verbs: &[&str],
    ttl_secs: u64,
) -> String {
    ah_server::rpc::client::mint_desktop_capability_on_stream(
        stream,
        session_id,
        "invented-agent",
        verbs,
        &[],
        ttl_secs,
    )
    .await
    .expect("the user mints a desktop capability")
}

fn code_of(response: &ah_core::control_plane_wire::DesktopResponse) -> String {
    String::from_utf8_lossy(&response.code).into_owned()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod sandboxed {
    use super::*;

    /// Send `request` from a sandboxed process and return the decoded reply.
    /// The peer is a separate process, so the call runs off the runtime's
    /// worker threads. The trailing malformed frame makes the daemon close the
    /// connection, which the peer waits for, as the steering gate's helper does.
    pub async fn request(socket: &Path, request: ControlRequest) -> ControlResponse {
        let socket = socket.to_path_buf();
        let framed = tokio::task::spawn_blocking(move || {
            let mut opener = request.to_length_prefixed_bytes();
            opener.extend_from_slice(&[1, 0, 0, 0, 0xFF]);
            let mut peer = ah_ipc::peer::sandboxed_peer::spawn(&socket, &opener)
                .expect("start a sandboxed peer");
            let reply = peer.read_until_closed().expect("the daemon answers");
            assert_eq!(peer.wait().expect("reap the peer"), 0, "the peer connected");
            reply
        })
        .await
        .expect("the sandboxed peer ran");
        ControlResponse::read_from(&mut &framed[..]).await.expect("a control response")
    }

    /// A sandboxed agent's desktop input for `session_id`, with `capability`.
    pub async fn desktop(
        socket: &Path,
        session_id: &str,
        capability: &str,
        op: &DesktopOp,
    ) -> ah_core::control_plane_wire::DesktopResponse {
        match request(
            socket,
            ControlRequest::Desktop(DesktopRequest {
                request_id: 7,
                session_id: session_id.as_bytes().to_vec(),
                capability: capability.as_bytes().to_vec(),
                op_json: op.to_json(),
            }),
        )
        .await
        {
            ControlResponse::Desktop(r) => r,
            other => panic!("a desktop request was answered with {other:?}"),
        }
    }
}

/// Run `body` against a daemon serving `desktop` on a fresh control socket.
async fn with_socket<F, Fut>(desktop: Option<Arc<DesktopService>>, attested: bool, body: F)
where
    F: FnOnce(PathBuf) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let dir = tempfile::tempdir().expect("scratch");
    let socket = dir.path().join("daemon.sock");
    let server = tokio::spawn(serve(socket.clone(), desktop, attested));
    wait_for(&socket).await;
    body(socket).await;
    server.abort();
}

// ---------------------------------------------------------------------------
// The caller classification (pure: the kernel facts are the inputs)
// ---------------------------------------------------------------------------

fn facts(
    attested: bool,
    uid: Option<u32>,
    sandbox: SandboxAttestation,
    signature: CodeSignatureAttestation,
) -> PeerFacts {
    PeerFacts {
        attested,
        uid,
        own_uid: 1004,
        sandbox,
        signature,
        pid: Some(4242),
    }
}

/// Each row is one caller the daemon may meet. A refusal is the stable code
/// `not-authorized`, and the admitted rows say who they are.
#[test]
fn classify_admits_only_the_same_user_attested_or_sandboxed_callers() {
    let unsandboxed = SandboxAttestation::Unsandboxed;
    let signed = CodeSignatureAttestation::SameSigner;
    let not_applicable = CodeSignatureAttestation::NotApplicable;

    // Same user, unsandboxed, signed like the daemon (macOS) or with no
    // signature to check (Linux): the user's own client.
    assert_eq!(
        classify(&facts(
            true,
            Some(1004),
            unsandboxed.clone(),
            signed.clone()
        ))
        .ok(),
        Some(Caller::User)
    );
    assert_eq!(
        classify(&facts(
            true,
            Some(1004),
            unsandboxed.clone(),
            not_applicable.clone()
        ))
        .ok(),
        Some(Caller::User)
    );

    // Sandboxed: an agent, which needs a capability.
    assert_eq!(
        classify(&facts(
            true,
            Some(1004),
            SandboxAttestation::Sandboxed("a PID namespace".into()),
            not_applicable.clone()
        ))
        .ok(),
        Some(Caller::Agent)
    );

    // Refused, each with `not-authorized`:
    let refusals = [
        // Unattested: the connection carries no kernel credentials.
        facts(
            false,
            Some(1004),
            unsandboxed.clone(),
            not_applicable.clone(),
        ),
        // Another user's process (the socket is owner-only, so the kernel
        // should already refuse it; the daemon does not rely on that).
        facts(
            true,
            Some(1005),
            unsandboxed.clone(),
            not_applicable.clone(),
        ),
        // No uid reported at all.
        facts(true, None, unsandboxed.clone(), not_applicable.clone()),
        // Sandboxing cannot be told apart from an unsandboxed process.
        facts(
            true,
            Some(1004),
            SandboxAttestation::Unknown("no namespace data".into()),
            not_applicable.clone(),
        ),
        // Unsandboxed but not signed like the daemon (macOS).
        facts(
            true,
            Some(1004),
            unsandboxed.clone(),
            CodeSignatureAttestation::Mismatch("a different team".into()),
        ),
        // Unsandboxed, and the signature check could not be made.
        facts(
            true,
            Some(1004),
            unsandboxed.clone(),
            CodeSignatureAttestation::Unknown("no audit token".into()),
        ),
    ];
    for refused in refusals {
        let refusal = classify(&refused).expect_err("the caller is refused");
        assert_eq!(refusal.code, CODE_NOT_AUTHORIZED, "{refusal:?}");
    }
}

// ---------------------------------------------------------------------------
// The user path over the real socket
// ---------------------------------------------------------------------------

/// The daemon performs the action in its own process, and the request is
/// audited with the caller's class and the verb.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_click_is_performed_by_the_daemon_and_audited() {
    let daemon = Daemon::granted(true);
    let backend = daemon.backend.clone();
    let audit = daemon.audit.clone();
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        let reply = user_desktop(&mut stream, "ses-user", "", &click(12.0, 34.0)).await;
        assert!(reply.ok, "{reply:?}");
        assert_eq!(
            String::from_utf8_lossy(&reply.message),
            "clicked left at (12, 34)"
        );

        let calls = backend.calls();
        assert_eq!(calls.len(), 1, "one action reached the backend: {calls:?}");
        assert_eq!(
            calls[0].caller_pid,
            std::process::id(),
            "the daemon's process performed the action"
        );
        assert_eq!(calls[0].op, click(12.0, 34.0));

        let events = audit.events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].caller, "user");
        assert_eq!(events[0].verb, "click");
        assert_eq!(events[0].outcome, "performed");
    })
    .await;
}

/// An unattested connection is refused before the backend is reached, and the
/// refusal is audited as such.
#[tokio::test(flavor = "multi_thread")]
async fn an_unattested_peer_is_refused_before_the_backend_is_reached() {
    let daemon = Daemon::granted(true);
    let backend = daemon.backend.clone();
    let audit = daemon.audit.clone();
    with_socket(Some(daemon.service.clone()), false, |socket| async move {
        let mut stream = connect(&socket).await;
        let reply = user_desktop(&mut stream, "ses-user", "", &click(1.0, 1.0)).await;
        assert!(!reply.ok);
        assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED);
        assert!(
            backend.calls().is_empty(),
            "no input reached the backend from an unattested peer"
        );
        assert_eq!(audit.events().len(), 1);
        assert_eq!(audit.events()[0].outcome, "refused");
    })
    .await;
}

/// The rate limit: 50 events in a burst, then 20 per second as time passes.
#[tokio::test(flavor = "multi_thread")]
async fn the_rate_limit_refuses_past_the_burst_and_refills_with_time() {
    let daemon = Daemon::granted(true);
    let clock = daemon.clock.clone();
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        for i in 0..50 {
            let reply = user_desktop(&mut stream, "ses-rate", "", &click(f64::from(i), 0.0)).await;
            assert!(reply.ok, "event {i} is inside the burst: {reply:?}");
        }
        let refused = user_desktop(&mut stream, "ses-rate", "", &click(0.0, 0.0)).await;
        assert_eq!(code_of(&refused), CODE_RATE_LIMITED, "{refused:?}");

        // Another session has its own bucket.
        let other = user_desktop(&mut stream, "ses-other", "", &click(0.0, 0.0)).await;
        assert!(other.ok, "a different session is not limited: {other:?}");

        // One second later, 20 events are admitted again, and no more.
        clock.advance(Duration::from_secs(1));
        for i in 0..20 {
            let reply = user_desktop(&mut stream, "ses-rate", "", &click(f64::from(i), 1.0)).await;
            assert!(reply.ok, "refill event {i}: {reply:?}");
        }
        let refused = user_desktop(&mut stream, "ses-rate", "", &click(0.0, 0.0)).await;
        assert_eq!(code_of(&refused), CODE_RATE_LIMITED);
    })
    .await;
}

/// Every input action is audited, and the text typed is recorded as its
/// length only. The secret-looking text must appear in no audit event.
#[tokio::test(flavor = "multi_thread")]
async fn every_input_action_is_audited_and_no_typed_text_is_recorded() {
    let secret = "invented-typed-secret-0042";
    let daemon = Daemon::granted(true);
    let audit = daemon.audit.clone();
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        assert!(user_desktop(&mut stream, "ses-audit", "", &typed(secret)).await.ok);
        assert!(user_desktop(&mut stream, "ses-audit", "", &click(3.0, 4.0)).await.ok);
    })
    .await;

    let events = audit.events();
    assert_eq!(events.len(), 2, "one event per action: {events:?}");
    assert_eq!(events[0].verb, "type");
    assert_eq!(events[0].text_len, Some(secret.len()));
    assert_eq!(events[1].verb, "click");
    assert_eq!(events[1].text_len, None);
    let rendered = format!("{events:?}");
    assert!(
        !rendered.contains(secret),
        "an audit event carries the typed text: {rendered}"
    );
}

/// A missing grant is a structured refusal naming the grant, not a silent
/// empty result and not a fallback.
#[tokio::test(flavor = "multi_thread")]
async fn grant_missing_is_a_structured_error_naming_the_grant() {
    let backend = FakeBackend::with_grants(GrantState::Denied, GrantState::Granted);
    let daemon = Daemon::with_backend(backend, true);
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        let reply = user_desktop(&mut stream, "ses-user", "", &click(1.0, 1.0)).await;
        assert!(!reply.ok);
        assert_eq!(code_of(&reply), CODE_GRANT_MISSING);
        assert_eq!(String::from_utf8_lossy(&reply.grant), "accessibility");
        assert!(
            String::from_utf8_lossy(&reply.message).contains("Agent Harbor"),
            "{reply:?}"
        );
    })
    .await;
}

/// The grant status query names each grant's state and the holder, for the
/// health check that GA8 adds.
#[tokio::test(flavor = "multi_thread")]
async fn grants_query_reports_each_grant_state_and_the_holder() {
    let backend = FakeBackend::with_grants(GrantState::Denied, GrantState::NotDetermined);
    let daemon = Daemon::with_backend(backend, true);
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        let response = ah_server::rpc::client::desktop_grants_on_stream(&mut stream)
            .await
            .expect("the daemon answers the grant query");
        assert!(response.ok, "{response:?}");
        let snapshot: serde_json::Value =
            serde_json::from_slice(&response.grants_json).expect("grants json");
        assert_eq!(snapshot["accessibility"], "denied");
        assert_eq!(snapshot["screen_recording"], "not-determined");
        assert_eq!(snapshot["holder"], "fake-agent-harbor");
        assert_eq!(snapshot["automating"], false);
    })
    .await;
}

/// The kill switch: `stop-all` revokes every capability and refuses input
/// until `resume`. Resume does not bring back a revoked capability.
#[tokio::test(flavor = "multi_thread")]
async fn stop_all_refuses_input_until_resume_and_revokes_capabilities() {
    let daemon = Daemon::granted(true);
    let backend = daemon.backend.clone();
    let service = daemon.service.clone();
    with_socket(Some(service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        let token = mint(&mut stream, "ses-kill", &["input"], 60).await;
        assert!(!token.is_empty());
        assert_eq!(service.active_capabilities(), 1);

        let stopped = user_desktop(&mut stream, "ses-kill", "", &DesktopOp::StopAll).await;
        assert!(stopped.ok, "{stopped:?}");
        assert!(service.is_killed());
        assert_eq!(
            service.active_capabilities(),
            0,
            "stop-all revokes every capability"
        );

        let refused = user_desktop(&mut stream, "ses-user", "", &click(1.0, 1.0)).await;
        assert_eq!(code_of(&refused), CODE_KILL_SWITCH);

        let resumed = user_desktop(&mut stream, "ses-user", "", &DesktopOp::Resume).await;
        assert!(resumed.ok, "{resumed:?}");
        let again = user_desktop(&mut stream, "ses-user", "", &click(1.0, 1.0)).await;
        assert!(again.ok, "input is admitted after resume: {again:?}");
        assert_eq!(backend.calls().len(), 1, "only the post-resume click ran");
    })
    .await;
}

/// The grant-present visible indicator: the first input after 30 s of idle
/// raises a notification, and inputs inside the window do not.
#[tokio::test(flavor = "multi_thread")]
async fn the_indicator_fires_on_the_first_input_after_idle() {
    let daemon = Daemon::granted(true);
    let clock = daemon.clock.clone();
    let indicator = daemon.indicator.clone();
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        assert!(user_desktop(&mut stream, "ses-ind", "", &click(1.0, 1.0)).await.ok);
        assert!(user_desktop(&mut stream, "ses-ind", "", &click(2.0, 2.0)).await.ok);
        assert_eq!(indicator.events().len(), 1, "{:?}", indicator.events());

        clock.advance(Duration::from_secs(31));
        assert!(user_desktop(&mut stream, "ses-ind", "", &click(3.0, 3.0)).await.ok);
        assert_eq!(
            indicator.events(),
            vec![
                IndicatorEvent::InputAfterIdle {
                    session_id: "ses-ind".to_string(),
                    verb: "click".to_string(),
                },
                IndicatorEvent::InputAfterIdle {
                    session_id: "ses-ind".to_string(),
                    verb: "click".to_string(),
                },
            ]
        );
    })
    .await;
}

/// A daemon with no desktop backend says so, with a stable code, rather than
/// performing nothing silently.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_without_a_desktop_backend_answers_backend_unavailable() {
    with_socket(None, true, |socket| async move {
        let mut stream = connect(&socket).await;
        let reply = user_desktop(&mut stream, "ses-user", "", &click(1.0, 1.0)).await;
        assert!(!reply.ok);
        assert_eq!(code_of(&reply), CODE_BACKEND_UNAVAILABLE);
    })
    .await;
}

// ---------------------------------------------------------------------------
// The agent path: a real sandboxed process
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod agent_path {
    use super::*;

    /// A sandboxed caller with no capability is refused, and no input runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandboxed_caller_without_a_capability_is_refused() {
        let daemon = Daemon::granted(true);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let reply = sandboxed::desktop(&socket, "ses-agent", "", &click(1.0, 1.0)).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");
            assert!(backend.calls().is_empty());
        })
        .await;
    }

    /// A capability is for one session: presented for another, it is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_capability_is_refused_for_another_session() {
        let daemon = Daemon::granted(true);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let token = mint(&mut user, "ses-a", &["input"], 60).await;

            let reply = sandboxed::desktop(&socket, "ses-b", &token, &click(1.0, 1.0)).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");
            assert!(backend.calls().is_empty());

            // The same token, for its own session, is honoured.
            let reply = sandboxed::desktop(&socket, "ses-a", &token, &click(1.0, 1.0)).await;
            assert!(reply.ok, "{reply:?}");
            assert_eq!(backend.calls().len(), 1);
        })
        .await;
    }

    /// A read-only capability does not allow input.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_only_capability_does_not_allow_input() {
        let daemon = Daemon::granted(true);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let token = mint(&mut user, "ses-read", &["read"], 60).await;
            let reply = sandboxed::desktop(&socket, "ses-read", &token, &click(1.0, 1.0)).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");
            assert!(backend.calls().is_empty());
        })
        .await;
    }

    /// A capability expires; a request after its lifetime is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_expired_capability_is_refused() {
        let daemon = Daemon::granted(true);
        let clock = daemon.clock.clone();
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let token = mint(&mut user, "ses-exp", &["input"], 60).await;
            clock.advance(Duration::from_secs(61));
            let reply = sandboxed::desktop(&socket, "ses-exp", &token, &click(1.0, 1.0)).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");
            assert!(backend.calls().is_empty());
        })
        .await;
    }

    /// Consent is asked once per session and remembered for that session only.
    #[tokio::test(flavor = "multi_thread")]
    async fn consent_is_asked_once_per_session() {
        let daemon = Daemon::granted(true);
        let consent = daemon.consent.clone();
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let token_a = mint(&mut user, "ses-a", &["input"], 60).await;
            let token_b = mint(&mut user, "ses-b", &["input"], 60).await;

            assert!(sandboxed::desktop(&socket, "ses-a", &token_a, &click(1.0, 1.0)).await.ok);
            assert!(sandboxed::desktop(&socket, "ses-a", &token_a, &click(2.0, 2.0)).await.ok);
            assert_eq!(consent.requests().len(), 1, "one ask for session A");
            let asked = consent.requests();
            assert_eq!(
                asked[0],
                ConsentRequest {
                    session_id: "ses-a".to_string(),
                    agent: "invented-agent".to_string(),
                    apps: Vec::new(),
                }
            );

            assert!(sandboxed::desktop(&socket, "ses-b", &token_b, &click(3.0, 3.0)).await.ok);
            assert_eq!(consent.requests().len(), 2, "session B is asked for itself");
            assert_eq!(backend.calls().len(), 3);
        })
        .await;
    }

    /// Declined consent refuses the session's input and runs nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn declined_consent_performs_nothing() {
        let daemon = Daemon::granted(false);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let token = mint(&mut user, "ses-no", &["input"], 60).await;
            let reply = sandboxed::desktop(&socket, "ses-no", &token, &click(1.0, 1.0)).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");
            assert!(backend.calls().is_empty());
        })
        .await;
    }

    /// Only a user connection mints capabilities, and only a user connection
    /// may stop or resume the desktop.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandboxed_caller_cannot_mint_stop_or_resume() {
        let daemon = Daemon::granted(true);
        let service = daemon.service.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mint_reply = sandboxed::request(
                &socket,
                ControlRequest::MintDesktopCapability(MintDesktopCapabilityRequest {
                    request_id: 9,
                    session_id: b"ses-agent".to_vec(),
                    agent: b"invented-agent".to_vec(),
                    verbs: vec![b"input".to_vec()],
                    apps: Vec::new(),
                    ttl_secs: 60,
                }),
            )
            .await;
            match mint_reply {
                ControlResponse::MintDesktopCapability(r) => {
                    assert!(!r.ok, "a sandboxed caller minted a capability");
                    assert!(r.token.is_empty());
                }
                other => panic!("unexpected reply {other:?}"),
            }
            assert_eq!(service.active_capabilities(), 0);

            let stop = sandboxed::desktop(&socket, "ses-agent", "", &DesktopOp::StopAll).await;
            assert_eq!(code_of(&stop), CODE_NOT_AUTHORIZED, "{stop:?}");
            assert!(
                !service.is_killed(),
                "a sandboxed caller stopped the desktop"
            );
        })
        .await;
    }
}

/// The grant status query is for the user. A sandboxed caller gets nothing.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_sandboxed_caller_cannot_read_the_grant_status() {
    let daemon = Daemon::granted(true);
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let reply = sandboxed::request(
            &socket,
            ControlRequest::DesktopGrants(DesktopGrantsRequest { request_id: 3 }),
        )
        .await;
        match reply {
            ControlResponse::DesktopGrants(r) => assert!(!r.ok, "{r:?}"),
            other => panic!("unexpected reply {other:?}"),
        }
    })
    .await;
}

/// The backend's grant reading is what the status query and the refusal
/// both use, so a test pins it directly.
#[test]
fn the_fake_backend_reports_the_grants_it_was_given() {
    let backend = FakeBackend::with_grants(GrantState::Granted, GrantState::Denied);
    let snapshot = backend.grants();
    assert_eq!(snapshot.accessibility, GrantState::Granted);
    assert_eq!(snapshot.screen_recording, GrantState::Denied);
    assert_eq!(Grant::Accessibility.as_str(), "accessibility");
}

// ---------------------------------------------------------------------------
// GA8: the grant prompt the health fix raises, through the daemon
// ---------------------------------------------------------------------------

/// The user's client asks the daemon to raise the prompt. The request is made
/// by the daemon's own process (the OS attributes the grant to Agent Harbor),
/// and a grant given by the answer is reported as `already-granted` next time.
#[tokio::test(flavor = "multi_thread")]
async fn grant_prompt_is_raised_by_the_daemon_for_the_users_client() {
    let backend = FakeBackend::with_grants(GrantState::Denied, GrantState::Granted);
    backend.grant_on_prompt(Grant::Accessibility);
    let daemon = Daemon::with_backend(backend.clone(), true);
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        let first = ah_server::rpc::client::desktop_request_grant_on_stream(
            &mut stream,
            1,
            "accessibility",
        )
        .await
        .expect("the daemon answers the grant prompt request");
        assert!(first.ok, "{first:?}");
        assert_eq!(String::from_utf8_lossy(&first.outcome), "prompt-raised");

        let second = ah_server::rpc::client::desktop_request_grant_on_stream(
            &mut stream,
            2,
            "accessibility",
        )
        .await
        .expect("the daemon answers again");
        assert_eq!(String::from_utf8_lossy(&second.outcome), "already-granted");
    })
    .await;
    let requests = backend.grant_requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests.iter().all(|r| r.caller_pid == std::process::id()),
        "the OS prompt must be raised by the daemon's process: {requests:?}"
    );
}

/// A second request while the grant is still missing does not raise a second
/// dialog: the answer is `os-suppressed`, which the health fix turns into a
/// System Settings pane.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_request_for_a_still_missing_grant_is_os_suppressed() {
    let backend = FakeBackend::with_grants(GrantState::Denied, GrantState::Denied);
    let daemon = Daemon::with_backend(backend, true);
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        let first = ah_server::rpc::client::desktop_request_grant_on_stream(
            &mut stream,
            1,
            "screen-recording",
        )
        .await
        .expect("answer");
        assert_eq!(String::from_utf8_lossy(&first.outcome), "prompt-raised");
        let second = ah_server::rpc::client::desktop_request_grant_on_stream(
            &mut stream,
            2,
            "screen-recording",
        )
        .await
        .expect("answer");
        assert_eq!(String::from_utf8_lossy(&second.outcome), "os-suppressed");
    })
    .await;
}

/// A sandboxed caller (an agent) cannot make the daemon raise a prompt, and
/// an unknown grant name is refused. Neither reaches the backend.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_sandboxed_caller_cannot_raise_a_grant_prompt() {
    let backend = FakeBackend::with_grants(GrantState::Denied, GrantState::Denied);
    let daemon = Daemon::with_backend(backend.clone(), true);
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let reply = sandboxed::request(
            &socket,
            ControlRequest::DesktopRequestGrant(
                ah_core::control_plane_wire::DesktopRequestGrantRequest {
                    request_id: 4,
                    grant: b"accessibility".to_vec(),
                },
            ),
        )
        .await;
        match reply {
            ControlResponse::DesktopRequestGrant(r) => assert!(!r.ok, "{r:?}"),
            other => panic!("unexpected reply {other:?}"),
        }
    })
    .await;
    assert!(backend.grant_requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_grant_name_is_refused_without_a_prompt() {
    let backend = FakeBackend::with_grants(GrantState::Denied, GrantState::Denied);
    let daemon = Daemon::with_backend(backend.clone(), true);
    with_socket(Some(daemon.service.clone()), true, |socket| async move {
        let mut stream = connect(&socket).await;
        let reply =
            ah_server::rpc::client::desktop_request_grant_on_stream(&mut stream, 1, "terminal")
                .await
                .expect("answer");
        assert!(!reply.ok, "{reply:?}");
    })
    .await;
    assert!(backend.grant_requests().is_empty());
}

// ---------------------------------------------------------------------------
// GA7 (second slice): the observation and capture classes
// ---------------------------------------------------------------------------
//
// The accessibility-tree and window verbs (class `observe`), and the screenshot
// and recording verbs (class `capture`), are authorized by the same path as the
// input verbs: the same caller classification, consent, per-session capability,
// rate limit, kill switch and audit. Each row checks one rule of the class
// table (`ah_core::desktop_input::capability_admits`) over the real socket.

mod observation_and_capture {
    use super::*;
    use ah_core::desktop_input::{CAPABILITY_CAPTURE, CAPABILITY_OBSERVE, TreeVerb};

    fn tree() -> DesktopOp {
        DesktopOp::Tree {
            verb: TreeVerb::Tree,
            target: ah_core::desktop_input::Target {
                session: None,
                force_new: false,
                endpoint: "http://127.0.0.1:4723".to_string(),
            },
            app: None,
            max_depth: 4,
        }
    }

    fn screenshot() -> DesktopOp {
        DesktopOp::Screenshot {
            region: None,
            output: Some("/invented/capture/shot.png".to_string()),
        }
    }

    /// Mint one capability for `session` and return its token.
    async fn mint_for(socket: &Path, session: &str, verbs: &[&str]) -> String {
        let mut user = connect(socket).await;
        mint(&mut user, session, verbs, 60).await
    }

    /// `observe` admits the tree; it does not admit pixels or input.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_observe_capability_admits_the_tree_and_refuses_capture_and_input() {
        let daemon = Daemon::granted(true);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let token = mint_for(&socket, "ses-obs", &[CAPABILITY_OBSERVE]).await;

            let reply = sandboxed::desktop(&socket, "ses-obs", &token, &tree()).await;
            assert!(reply.ok, "{reply:?}");

            let reply = sandboxed::desktop(&socket, "ses-obs", &token, &screenshot()).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");

            let reply = sandboxed::desktop(&socket, "ses-obs", &token, &click(1.0, 1.0)).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");

            let performed: Vec<&str> = backend.calls().iter().map(|c| c.op.verb()).collect();
            assert_eq!(performed, ["tree"], "only the tree was performed");
        })
        .await;
    }

    /// `capture` admits the screenshot; it does not admit the tree.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_capture_capability_admits_the_screenshot_and_refuses_the_tree() {
        let daemon = Daemon::granted(true);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let token = mint_for(&socket, "ses-cap", &[CAPABILITY_CAPTURE]).await;

            let reply = sandboxed::desktop(&socket, "ses-cap", &token, &screenshot()).await;
            assert!(reply.ok, "{reply:?}");

            let reply = sandboxed::desktop(&socket, "ses-cap", &token, &tree()).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");
            assert_eq!(backend.calls().len(), 1);
        })
        .await;
    }

    /// The approved umbrella `read` admits both read classes, not input.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_read_umbrella_admits_observation_and_capture_but_not_input() {
        let daemon = Daemon::granted(true);
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let token = mint_for(&socket, "ses-read2", &["read"]).await;
            let tree_reply = sandboxed::desktop(&socket, "ses-read2", &token, &tree()).await;
            assert!(tree_reply.ok, "{tree_reply:?}");
            let shot_reply = sandboxed::desktop(&socket, "ses-read2", &token, &screenshot()).await;
            assert!(shot_reply.ok, "{shot_reply:?}");
            let input_reply =
                sandboxed::desktop(&socket, "ses-read2", &token, &click(1.0, 1.0)).await;
            assert_eq!(
                code_of(&input_reply),
                CODE_NOT_AUTHORIZED,
                "{input_reply:?}"
            );
        })
        .await;
    }

    /// `input` contains the observation and capture classes.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_input_capability_admits_observation_capture_and_input() {
        let daemon = Daemon::granted(true);
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let token = mint_for(&socket, "ses-inp", &["input"]).await;
            for op in [tree(), screenshot(), click(1.0, 1.0)] {
                let reply = sandboxed::desktop(&socket, "ses-inp", &token, &op).await;
                assert!(reply.ok, "{}: {reply:?}", op.verb());
            }
        })
        .await;
    }

    /// A verb name outside the vocabulary is refused at the mint, not later.
    #[test]
    fn an_unknown_capability_verb_is_refused_at_the_mint() {
        let daemon = Daemon::granted(true);
        let refused = daemon.service.mint_capability(ah_server::desktop_input::CapabilitySpec {
            session_id: "ses-bad".to_string(),
            agent: "invented-agent".to_string(),
            verbs: vec!["teleport".to_string()],
            apps: Vec::new(),
            ttl: Duration::from_secs(60),
        });
        assert!(refused.is_err(), "{refused:?}");
    }

    /// An app-scoped observe capability reads only the named application's
    /// tree. A tree read that names no application is not inside the scope.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_app_scoped_observe_capability_refuses_an_unnamed_tree() {
        let daemon = Daemon::granted(true);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let token = ah_server::rpc::client::mint_desktop_capability_on_stream(
                &mut user,
                "ses-scope",
                "invented-agent",
                &[CAPABILITY_OBSERVE],
                &["Notes".to_string()],
                60,
            )
            .await
            .expect("the user mints a scoped capability");

            let reply = sandboxed::desktop(&socket, "ses-scope", &token, &tree()).await;
            assert_eq!(code_of(&reply), CODE_NOT_AUTHORIZED, "{reply:?}");
            assert!(backend.calls().is_empty());

            let named = DesktopOp::Tree {
                verb: TreeVerb::Find,
                target: ah_core::desktop_input::Target {
                    session: None,
                    force_new: false,
                    endpoint: "http://127.0.0.1:4723".to_string(),
                },
                app: Some("Notes".to_string()),
                max_depth: 4,
            };
            let reply = sandboxed::desktop(&socket, "ses-scope", &token, &named).await;
            assert!(reply.ok, "{reply:?}");
        })
        .await;
    }

    /// Observation and capture spend the same per-session budget as input: the
    /// burst is shared, so reads cannot be used to bypass the input limit.
    #[tokio::test(flavor = "multi_thread")]
    async fn observation_spends_the_per_session_budget() {
        let daemon = Daemon::granted(true);
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            for _ in 0..50 {
                let reply = user_desktop(&mut user, "ses-budget", "", &tree()).await;
                assert!(reply.ok, "{reply:?}");
            }
            let reply = user_desktop(&mut user, "ses-budget", "", &screenshot()).await;
            assert_eq!(code_of(&reply), CODE_RATE_LIMITED, "{reply:?}");
        })
        .await;
    }

    /// `stop-all` refuses observation and capture as it refuses input.
    #[tokio::test(flavor = "multi_thread")]
    async fn stop_all_refuses_observation_and_capture_until_resume() {
        let daemon = Daemon::granted(true);
        let backend = daemon.backend.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let stopped = user_desktop(&mut user, "ses-kill2", "", &DesktopOp::StopAll).await;
            assert!(stopped.ok, "{stopped:?}");
            let reply = user_desktop(&mut user, "ses-kill2", "", &tree()).await;
            assert_eq!(code_of(&reply), CODE_KILL_SWITCH, "{reply:?}");
            let reply = user_desktop(&mut user, "ses-kill2", "", &screenshot()).await;
            assert_eq!(code_of(&reply), CODE_KILL_SWITCH, "{reply:?}");
            assert!(backend.calls().is_empty());
        })
        .await;
    }

    /// A capture with Screen Recording not granted is `grant-missing` naming
    /// Screen Recording, not Accessibility.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_capture_without_screen_recording_names_that_grant() {
        let backend = FakeBackend::with_grants(GrantState::Granted, GrantState::Denied);
        let daemon = Daemon::with_backend(backend.clone(), true);
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let reply = user_desktop(&mut user, "ses-sr", "", &screenshot()).await;
            assert_eq!(code_of(&reply), CODE_GRANT_MISSING, "{reply:?}");
            assert_eq!(String::from_utf8_lossy(&reply.grant), "screen-recording");
            assert!(backend.calls().is_empty());
        })
        .await;
    }

    /// The tree a read returns travels back as the reply's data, not as text.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_returns_its_data_in_the_reply() {
        let backend = FakeBackend::granted();
        backend.set_output(
            "tree",
            serde_json::json!({"role": "window", "name": "Invented"}),
        );
        let daemon = Daemon::with_backend(backend, true);
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let reply = user_desktop(&mut user, "ses-data", "", &tree()).await;
            assert!(reply.ok, "{reply:?}");
            let data: serde_json::Value =
                serde_json::from_slice(&reply.result_json).expect("the reply carries JSON");
            assert_eq!(data["name"], "Invented");
        })
        .await;
    }

    /// An action's value is text for the audit: only its length is recorded.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_action_value_is_audited_by_length_only() {
        let daemon = Daemon::granted(true);
        let audit = daemon.audit.clone();
        let value = "invented-value-42";
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let mut user = connect(&socket).await;
            let op = DesktopOp::Action {
                target: ah_core::desktop_input::Target {
                    session: None,
                    force_new: false,
                    endpoint: "http://127.0.0.1:4723".to_string(),
                },
                app: Some("Notes".to_string()),
                path: "0/2".to_string(),
                action: "set_value".to_string(),
                value: Some(value.to_string()),
            };
            let reply = user_desktop(&mut user, "ses-act", "", &op).await;
            assert!(reply.ok, "{reply:?}");
        })
        .await;
        let events = audit.events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].verb, "action");
        assert_eq!(events[0].text_len, Some(value.chars().count()));
        assert!(
            !format!("{events:?}").contains(value),
            "the value is never logged"
        );
    }

    /// The first observation an agent makes asks the user, as the first input
    /// does, and the answer is remembered for that session only.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_observation_asks_for_consent_once_per_session() {
        let daemon = Daemon::granted(true);
        let consent = daemon.consent.clone();
        with_socket(Some(daemon.service.clone()), true, |socket| async move {
            let token = mint_for(&socket, "ses-consent-obs", &[CAPABILITY_OBSERVE]).await;
            for _ in 0..2 {
                let reply = sandboxed::desktop(&socket, "ses-consent-obs", &token, &tree()).await;
                assert!(reply.ok, "{reply:?}");
            }
        })
        .await;
        assert_eq!(consent.requests().len(), 1, "one question per session");
    }
}
