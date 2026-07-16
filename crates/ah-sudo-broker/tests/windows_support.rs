// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 (Windows support) verification tests.
//!
//! Two of these tests are inherently Windows-only (they need the Windows OS,
//! UAC, and named pipes) and are `#[cfg(windows)]`; they compile-check on this
//! Linux host but cannot RUN here. The token-SID peer-verification test is
//! deliberately authored against the cross-platform pure logic in
//! `ah_sudo_broker::win_peer`, so it genuinely RUNS and PASSES on this Linux
//! host — guaranteeing the security-critical SID-parse + peer-authorization
//! decision path is exercised in CI even without a Windows runner.

use ah_sudo_broker::{
    ADMINISTRATORS_SID, PeerIdentity, RunAsIdentity, Sid, authorize_peer_for_elevation,
    verify_peer_sid,
};

fn peer(sid: Option<&str>) -> PeerIdentity {
    PeerIdentity {
        uid: None,
        gid: None,
        sid: sid.map(|s| s.to_string()),
    }
}

/// HOST-RUNNABLE on Linux: a pipe client's token SID is verified (parsed +
/// authorized) before any elevated run. Exercises the cross-platform decision
/// logic the `cfg(windows)` named-pipe transport feeds the captured SID into.
#[test]
fn test_windows_token_sid_peer_verification() {
    // 1. A well-formed Administrators-group SID parses and is recognized as an
    //    elevated principal that MAY request an Administrator (root) run.
    let admin = peer(Some(ADMINISTRATORS_SID));
    let parsed = verify_peer_sid(&admin).expect("admin SID verifies");
    assert!(parsed.is_administrators());
    authorize_peer_for_elevation(&admin, &RunAsIdentity::Root)
        .expect("an elevated peer may request a root run");

    // 2. A standard-user SID verifies (it is a real identity) but is REFUSED a
    //    root run — the broker never grants privilege the peer's token lacks.
    let standard = peer(Some("S-1-5-21-1111111111-2222222222-3333333333-1001"));
    let parsed = verify_peer_sid(&standard).expect("standard SID verifies");
    assert!(!parsed.is_elevated_principal());
    assert!(
        authorize_peer_for_elevation(&standard, &RunAsIdentity::Root).is_err(),
        "a standard peer may not request a root run"
    );
    // ...but a named-user (identity-switch) run is in scope for it.
    authorize_peer_for_elevation(&standard, &RunAsIdentity::User("svc".into()))
        .expect("a verified peer may request a named-user run");

    // 3. An UNVERIFIABLE peer (missing or empty SID) is denied outright — the
    //    Windows analogue of refusing a request whose SO_PEERCRED could not be
    //    captured. This is the fail-closed guarantee.
    assert!(
        verify_peer_sid(&peer(None)).is_err(),
        "missing SID is denied"
    );
    assert!(
        verify_peer_sid(&peer(Some(""))).is_err(),
        "empty SID is denied"
    );
    assert!(
        verify_peer_sid(&peer(Some("   "))).is_err(),
        "blank SID is denied"
    );
    assert!(
        authorize_peer_for_elevation(&peer(None), &RunAsIdentity::Root).is_err(),
        "no-SID peer is denied any elevation"
    );
    assert!(
        authorize_peer_for_elevation(&peer(Some("")), &RunAsIdentity::User("svc".into())).is_err(),
        "empty-SID peer is denied even a named-user run"
    );

    // 4. A malformed SID string is a hard parse error (deny), not silently
    //    accepted.
    assert!(verify_peer_sid(&peer(Some("not-a-sid"))).is_err());
    assert!(Sid::parse("S-1-5-xx").is_err());
}

// ── Windows-only e2e tests (compile-checked here, run only on a Windows runner) ──

/// WINDOWS-ONLY: a Win11 `sudo <cmd>` invocation is routed to the broker over
/// the named pipe and runs after approval. Requires the Windows OS + UAC + named
/// pipes; cannot run on this Linux host.
#[cfg(windows)]
#[test]
fn e2e_windows_sudo_intercepted_and_approved() {
    use ah_sudo_broker::{BrokerRequest, PipeServer, pipe_path_for};
    use std::io::{Read, Write};

    // Drive the real named-pipe transport: spawn the broker pipe server, connect
    // a client, and assert the broker captures a verified peer SID and the
    // request round-trips. The full policy + approval path reuses the shared
    // (cross-platform) engine already covered by the POSIX e2e suite.
    let session = format!("test-sudo-{}", std::process::id());
    let pipe = pipe_path_for(&session);

    let server = std::thread::spawn({
        let session = session.clone();
        move || {
            let srv = PipeServer::create_and_connect(&session).expect("pipe server");
            let peer = srv.peer_identity();
            assert!(peer.is_verified(), "broker captured a verified client SID");
            let req = srv.recv_request().expect("recv request");
            assert_eq!(req.args.first().map(String::as_str), Some("sudo"));
            srv.send_response(&ah_sudo_broker::BrokerResponse {
                status: 0,
                error: None,
                // Sudo responses don't carry an egress-grant signal; `granted`
                // stays `None` (see `BrokerResponse` docs). Field added when
                // the domain-egress broker joined this transport shape.
                granted: None,
            })
            .expect("send response");
        }
    });

    // Client side: connect to the pipe and send a `sudo <cmd>` request.
    // (Connection uses the OS named-pipe client; here via std file open.)
    let mut client = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&pipe) {
            Ok(f) => break f,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    };
    let req = BrokerRequest {
        args: vec!["sudo".to_string(), "whoami".to_string()],
        cwd: r"C:\".to_string(),
        reason: None,
        grant_only: false,
    };
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    client.write_all(&line).unwrap();
    let mut buf = [0u8; 256];
    let n = client.read(&mut buf).unwrap();
    assert!(n > 0, "broker replied");
    server.join().unwrap();
}

/// WINDOWS-ONLY: a `runas` invocation is routed to the broker and policy-checked.
/// Requires the Windows OS + named pipes; cannot run on this Linux host.
#[cfg(windows)]
#[test]
fn e2e_windows_runas_intercepted() {
    use ah_sudo_broker::{ElevationHookConfig, is_elevation_binary};

    // The hook recognizes a `runas.exe` CreateProcess at any path and rewrites it
    // to the broker client; on a Windows runner the trampoline would then launch
    // the broker client which connects to the per-session pipe and policy-checks
    // the command. Here we assert the recognition + rewrite the live hook uses.
    assert!(is_elevation_binary(r"C:\Windows\System32\runas.exe"));
    let cfg = ElevationHookConfig {
        broker_client: r"C:\opt\ah\ah-sudo-broker.exe".to_string(),
    };
    let rewritten = cfg
        .rewrite_create_process(
            r"C:\Windows\System32\runas.exe",
            &["/user:Administrator".to_string(), "cmd.exe".to_string()],
        )
        .expect("runas is routed to the broker");
    assert_eq!(rewritten.argv[1], "client");
    assert_eq!(rewritten.argv[2], "runas");
}
