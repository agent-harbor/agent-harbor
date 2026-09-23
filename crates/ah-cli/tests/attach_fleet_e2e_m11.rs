// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M11: `ah session attach` against a session on another machine.
//!
//! These drive the REAL command as a process — the same binary a user runs —
//! against a real server, over a real QUIC enrollment channel, to a real
//! pseudo-terminal on the other side. Nothing in the path is stubbed, because
//! the claim under test is precisely that the whole path works: a user types
//! an id and ends up typing into a terminal on a machine they never named.
//!
//! The client's stdin/stdout are pipes rather than a pty. That changes nothing
//! the tests assert — raw mode has no effect on a pipe, and the follower
//! protocol, the framing, the reconnect and the detach key all behave the same
//! — while making the session's output directly readable.

// Unix-only, like every suite built on `common/attach_quic_harness.rs`: the
// harness reaches its recorded PTY over `tokio::net::UnixStream` in a socket
// root under `/tmp`, none of which exists on Windows. Ungated, this target
// does not compile there, and `cargo clippy --all-targets` fails the whole
// workspace.
#![cfg(unix)]

use std::io::Write;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use anyhow::{Context, Result};

#[path = "common/attach_quic_harness.rs"]
mod attach_quic_harness;

use attach_quic_harness::{ExecutorFixture, RecordedSession, ah_bin, socket_root};

/// A server, an executor and a session on it — the whole fleet a test needs.
struct Fleet {
    harness: RestHarness,
    session: RecordedSession,
    executor: ExecutorFixture,
    /// The id a REST caller uses, which is NOT the id the recorder knows.
    session_id: String,
    /// An empty home for the client, so it cannot find anything locally.
    client_home: std::path::PathBuf,
}

impl Fleet {
    /// Stand up a session on an executor and tell the server where it lives.
    async fn stand_up(recorder_id: &str, marker: &str) -> Result<Self> {
        let controller = Arc::new(TestTaskController::new());
        let harness = RestHarness::start(controller).await;

        let root = socket_root("ah-m11-")?;
        let session = RecordedSession::start(root, recorder_id, marker).await?;
        let executor = ExecutorFixture::connect(session.socket.clone()).await?;

        let session_id = harness.create_session().await;
        harness
            .executor_presence
            .register("m11-executor", "m11-vm", std::time::Instant::now())
            .await;
        harness
            .executor_presence
            .set_connection("m11-executor", executor.connection.clone())
            .await;
        harness
            .executor_router
            .set_executor_route_alias(
                session_id.clone(),
                recorder_id,
                "m11-executor",
                Arc::new(ah_rest_server::executor_routing::QuicPullClient::new(
                    executor.connection.clone(),
                )),
            )
            .await;

        let client_home = socket_root("ah-m11-home-")?;
        Ok(Self {
            harness,
            session,
            executor,
            session_id,
            client_home,
        })
    }

    /// Spawn `ah session attach` pointed at this fleet.
    ///
    /// `XDG_RUNTIME_DIR` is an empty directory so the client's local-session
    /// lookup genuinely misses: a local hit would attach over a Unix socket
    /// and prove nothing about the fleet path.
    fn attach(&self, extra: &[&str], server: &str) -> Result<std::process::Child> {
        let mut command = std::process::Command::new(ah_bin());
        command
            .args(["session", "attach", "--server", server])
            .args(extra)
            .arg(&self.session_id)
            .env("HOME", &self.client_home)
            .env("AH_HOME", &self.client_home)
            .env("XDG_RUNTIME_DIR", &self.client_home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.spawn().context("spawn `ah session attach`")
    }

    async fn tear_down(self) {
        self.executor.shutdown();
        self.session.cleanup().await;
        let _ = std::fs::remove_dir_all(&self.client_home);
        self.harness.shutdown();
    }
}

/// Drain a child's stdout on a thread, accumulating into a shared buffer.
///
/// A thread rather than async because `std::process::ChildStdout` is blocking
/// and the attaching client never closes it — reading it inline would hang the
/// test rather than fail it.
fn drain(
    mut stdout: std::process::ChildStdout,
) -> (Arc<std::sync::Mutex<Vec<u8>>>, std::thread::JoinHandle<()>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let handle = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = [0u8; 4096];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => sink.lock().expect("sink").extend_from_slice(&buf[..n]),
            }
        }
    });
    (seen, handle)
}

/// Wait until `needle` appears in what the client has printed.
async fn wait_for(seen: &Arc<std::sync::Mutex<Vec<u8>>>, needle: &str, secs: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        let text = String::from_utf8_lossy(&seen.lock().expect("seen")).to_string();
        if text.contains(needle) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

fn text_of(seen: &Arc<std::sync::Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&seen.lock().expect("seen")).to_string()
}

/// From this machine, `ah session attach` drives a session on another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_attach_reaches_a_session_on_another_machine() -> Result<()> {
    const MARKER: &str = "AGENT-IS-UP";
    let fleet = Fleet::stand_up("m11-reach", MARKER).await?;
    let server = fleet.harness.rest_url.clone();

    let mut client = fleet.attach(&[], &server)?;
    let mut stdin = client.stdin.take().context("client stdin")?;
    let (seen, _drain) = drain(client.stdout.take().context("client stdout")?);

    // The session's existing output arrives without anyone typing.
    assert!(
        wait_for(&seen, MARKER, 30).await,
        "the attaching terminal must be painted with the session's output; saw {:?}",
        text_of(&seen)
    );

    // And the agent ACTS on what is typed: `cat` is reading, and the shell it
    // is feeding echoes the line back, so seeing it proves the bytes reached
    // the far PTY rather than being echoed locally.
    stdin.write_all(b"THE-USER-TYPED-THIS\n")?;
    stdin.flush()?;
    assert!(
        wait_for(&seen, "THE-USER-TYPED-THIS", 30).await,
        "typed input must reach the remote PTY; saw {:?}",
        text_of(&seen)
    );

    let _ = client.kill();
    fleet.tear_down().await;
    Ok(())
}

/// Detaching leaves the session running; reattaching repaints and resumes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_attach_detach_reattach_preserves_session() -> Result<()> {
    const MARKER: &str = "STILL-WORKING";
    let mut fleet = Fleet::stand_up("m11-detach", MARKER).await?;
    let server = fleet.harness.rest_url.clone();

    let mut first = fleet.attach(&[], &server)?;
    let mut first_stdin = first.stdin.take().context("stdin")?;
    let (first_seen, _d1) = drain(first.stdout.take().context("stdout")?);
    assert!(
        wait_for(&first_seen, MARKER, 30).await,
        "first attachment must see the session; saw {:?}",
        text_of(&first_seen)
    );

    // Something typed before detaching, so the reattachment has a distinct
    // piece of history to replay rather than only the original marker.
    first_stdin.write_all(b"BEFORE-DETACH\n")?;
    first_stdin.flush()?;
    assert!(
        wait_for(&first_seen, "BEFORE-DETACH", 30).await,
        "input before detaching must land; saw {:?}",
        text_of(&first_seen)
    );

    // Ctrl-b d: the documented detach key.
    first_stdin.write_all(&[0x02, b'd'])?;
    first_stdin.flush()?;
    let detached = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(Some(status)) = first.try_wait() {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    assert!(
        detached.is_ok(),
        "the detach key must end the client; it is still attached"
    );
    assert!(
        text_of(&first_seen).contains("still running"),
        "detaching must say the session survived, not exit silently; saw {:?}",
        text_of(&first_seen)
    );

    // The session itself is asked, rather than inferred from the client's
    // exit: a detach that killed the agent would look identical otherwise.
    assert!(
        fleet.session.is_running(),
        "detaching must leave the session running"
    );

    // Reattaching replays what happened while nobody was watching.
    let mut second = fleet.attach(&[], &server)?;
    let (second_seen, _d2) = drain(second.stdout.take().context("stdout")?);
    assert!(
        wait_for(&second_seen, "BEFORE-DETACH", 30).await,
        "reattaching must repaint the screen, including what was typed before \
         the detach; saw {:?}",
        text_of(&second_seen)
    );

    // And live output resumes on the new attachment.
    let mut second_stdin = second.stdin.take().context("stdin")?;
    second_stdin.write_all(b"AFTER-REATTACH\n")?;
    second_stdin.flush()?;
    assert!(
        wait_for(&second_seen, "AFTER-REATTACH", 30).await,
        "the reattached terminal must be live, not a replay; saw {:?}",
        text_of(&second_seen)
    );

    let _ = second.kill();
    fleet.tear_down().await;
    Ok(())
}

/// Severing the client's connection detaches cleanly and reconnects.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_attach_survives_network_interruption() -> Result<()> {
    const MARKER: &str = "SURVIVES";
    let mut fleet = Fleet::stand_up("m11-netcut", MARKER).await?;

    // A TCP relay the test can cut. The client attaches THROUGH it, so the
    // interruption is a real transport failure at a real socket rather than a
    // flag the client was told to honour.
    let relay = Relay::start(fleet.harness.rest_url.clone()).await?;
    let mut client = fleet.attach(&[], &relay.origin)?;
    let mut stdin = client.stdin.take().context("stdin")?;
    let (seen, _drain) = drain(client.stdout.take().context("stdout")?);

    assert!(
        wait_for(&seen, MARKER, 30).await,
        "the attachment must be live before it is interrupted; saw {:?}",
        text_of(&seen)
    );

    // Cut every connection through the relay, then let it accept again.
    relay.sever();

    // The session is untouched by the client losing its network.
    assert!(
        fleet.session.is_running(),
        "a dropped connection must never kill the session"
    );

    // The client reconnects on its own and the server replays the backlog,
    // which repaints the marker a second time.
    let repainted = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let text = text_of(&seen);
            if text.matches(MARKER).count() >= 2 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        repainted,
        "reconnecting must replay the backlog and repaint; saw {:?}",
        text_of(&seen)
    );

    // And the resumed attachment is interactive, not just replaying.
    stdin.write_all(b"AFTER-THE-CUT\n")?;
    stdin.flush()?;
    assert!(
        wait_for(&seen, "AFTER-THE-CUT", 30).await,
        "input must flow again after the reconnect; saw {:?}",
        text_of(&seen)
    );

    let _ = client.kill();
    relay.shutdown();
    fleet.tear_down().await;
    Ok(())
}

/// A TCP relay whose in-flight connections can be dropped on demand.
struct Relay {
    origin: String,
    sever_tx: tokio::sync::watch::Sender<u64>,
    handle: tokio::task::JoinHandle<()>,
}

impl Relay {
    async fn start(upstream_origin: String) -> Result<Self> {
        let upstream = upstream_origin
            .strip_prefix("http://")
            .context("relay expects an http origin")?
            .to_string();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let (sever_tx, sever_rx) = tokio::sync::watch::channel(0u64);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    return;
                };
                let upstream = upstream.clone();
                let mut sever_rx = sever_rx.clone();
                // Mark the current generation as seen. Without this, a
                // connection opened AFTER a cut inherits the parent
                // receiver's unseen change and is severed the instant it is
                // made — which would make every reconnect fail and look
                // exactly like a client that does not reconnect at all.
                sever_rx.borrow_and_update();
                tokio::spawn(async move {
                    let Ok(mut outbound) = tokio::net::TcpStream::connect(&upstream).await else {
                        return;
                    };
                    // Copying until either side ends OR the test severs. The
                    // select is what makes the cut abrupt: both sockets are
                    // dropped mid-stream, exactly as a vanishing network does.
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound) => {}
                        _ = sever_rx.changed() => {}
                    }
                });
            }
        });

        Ok(Self {
            origin: format!("http://{addr}"),
            sever_tx,
            handle,
        })
    }

    fn sever(&self) {
        let next = *self.sever_tx.borrow() + 1;
        let _ = self.sever_tx.send(next);
    }

    fn shutdown(self) {
        self.handle.abort();
    }
}
