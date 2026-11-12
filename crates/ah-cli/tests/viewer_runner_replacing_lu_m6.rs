// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M6, the viewer gap: an attached viewer lives through its runner's
//! replacement (`specs/Live-Upgrades.md` § Stop and resume steps 2, 3 and 6).
//!
//! The viewer under test is the real `ah session attach --launched <id>`
//! process, on a real pseudo-terminal, following a real Unix session socket
//! (found the way a launch finds it: in the user's session-socket directory).
//! What is proven:
//!
//! * after `RunnerReplacing` the viewer draws the upgrade placeholder, buffers
//!   the keys typed meanwhile (the old runner never sees them), takes the
//!   release of the socket for the hand-over and not for the end of the
//!   session, reconnects when a new runner binds the same path, shows its
//!   screen, hands it the buffered keys once and in order, and stays up;
//! * a replacement that never comes ends the viewer with status 75
//!   (`EX_TEMPFAIL`) once the reconnect window passes;
//! * `RunnerReplacingAborted` lifts the placeholder, repaints, and sends the
//!   buffered keys to the runner that stayed, without a reconnect;
//! * an exit frame ends the viewer with the agent's status, also after
//!   `RunnerReplacing` (a Stop that cancels the hand-over), and a stream that
//!   ends with no frame and no `RunnerReplacing` is a session that ended, as
//!   before.
//!
//! Stand-ins, and why each is allowed here: the **runner** is a listener of
//! this test that speaks the session-socket protocol (`ah-passthrough-protocol`)
//! and sends exactly the frames the real runner sends at a hand-over. The real
//! runner and its hand-over are driven end to end, with a viewer on a
//! pseudo-terminal, by `runner_upgrade_resume_lu_m6.rs`; a stand-in is needed
//! here to control the moment each frame arrives and to leave the socket
//! unbound for as long as a case needs (the reconnect window's expiry, the gap
//! in which keys are typed). The window is shortened by the
//! `AH_ATTACH_RECONNECT_WINDOW_MS` seam, which only a build with the
//! `attach-tui-seam` feature reads.
//!
//! @tag live-upgrades
//! @tag integration

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::task_manager_wire::{
    RunnerReplacingAbortedPayload, RunnerReplacingPayload, TaskManagerMessage,
};
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use tokio::net::UnixListener;
use tokio::sync::broadcast;

#[path = "common/attached_viewer.rs"]
mod attached_viewer;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use attached_viewer::Viewer;
use failure_log::FailureLog;
use scratch_home::ScratchWorld;

const SUITE: &str = "viewer-runner-replacing-lu-m6";
/// Eight characters: the session's socket directory is named by them.
const SESSION: &str = "lu6view1";
const PATIENCE: Duration = Duration::from_secs(60);
/// The line the placeholder draws, up to the versions.
const PLACEHOLDER: &str = "the conversation resumes";

fn wait_for(what: &str, timeout: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What a stand-in runner is told to do on every connection it serves.
#[derive(Clone, Debug)]
enum Order {
    Replacing,
    Aborted,
    Exit(u32),
    Text(String),
    /// Close every connection, as the old runner does at the hand-over.
    Close,
}

type Received = Arc<Mutex<Vec<(u32, FollowerToServer)>>>;

/// A runner of one generation: serves the session socket, answers a screen
/// request with its screen, and records what the viewers send, by generation.
struct Generation {
    number: u32,
    socket: PathBuf,
    orders: broadcast::Sender<Order>,
    accept: tokio::task::JoinHandle<()>,
    /// While set, a new connection is accepted and closed at once, as a
    /// listener that is going away does.
    refuse: Arc<std::sync::atomic::AtomicBool>,
    /// How many connections were refused.
    refused: Arc<std::sync::atomic::AtomicUsize>,
}

impl Generation {
    fn bind(socket: &Path, number: u32, screen: &'static str, received: &Received) -> Self {
        let listener = UnixListener::bind(socket).expect("bind the session socket");
        let (orders, _) = broadcast::channel(16);
        let accepting = orders.clone();
        let received = Arc::clone(received);
        let refuse = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (refusing, counted) = (Arc::clone(&refuse), Arc::clone(&refused));
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if refusing.load(std::sync::atomic::Ordering::SeqCst) {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    drop(stream);
                    continue;
                }
                let mut orders = accepting.subscribe();
                let received = Arc::clone(&received);
                tokio::spawn(async move {
                    let (mut reader, mut writer) = tokio::io::split(stream);
                    loop {
                        tokio::select! {
                            frame = FollowerToServer::read_from(&mut reader) => {
                                let Ok(frame) = frame else { return };
                                let wants_screen = frame == FollowerToServer::RequestScreenBacklog;
                                received.lock().unwrap().push((number, frame));
                                if wants_screen {
                                    let painted = format!("\x1bc{screen}\r\n").into_bytes();
                                    if ServerToFollower::PtyData(painted)
                                        .write_to(&mut writer)
                                        .await
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                            order = orders.recv() => {
                                let frame = match order {
                                    Ok(Order::Replacing) => ServerToFollower::Other(Box::new(
                                        TaskManagerMessage::RunnerReplacing(
                                            RunnerReplacingPayload::upgrade(
                                                u64::from(number), "2.1.312", "2.1.320",
                                            ),
                                        ),
                                    )),
                                    Ok(Order::Aborted) => ServerToFollower::Other(Box::new(
                                        TaskManagerMessage::RunnerReplacingAborted(
                                            RunnerReplacingAbortedPayload::new(
                                                u64::from(number), "handoff-write-failed",
                                            ),
                                        ),
                                    )),
                                    Ok(Order::Exit(code)) => ServerToFollower::ExitCode(code),
                                    Ok(Order::Text(text)) => {
                                        ServerToFollower::PtyData(text.into_bytes())
                                    }
                                    Ok(Order::Close) | Err(_) => return,
                                };
                                if frame.write_to(&mut writer).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        });
        Self {
            number,
            socket: socket.to_path_buf(),
            orders,
            accept,
            refuse,
            refused,
        }
    }

    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }

    /// Release the socket, as the old runner does: every connection closes,
    /// the listener goes and the path is free for a successor.
    async fn release(self) {
        let _ = self.orders.send(Order::Close);
        self.accept.abort();
        let _ = self.accept.await;
        let _ = std::fs::remove_file(&self.socket);
        // Let the connection tasks see the order before the test goes on.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = self.number;
    }
}

/// What `received` holds that came from `generation`, as keystroke bytes.
fn typed_at(received: &Received, generation: u32) -> Vec<u8> {
    received
        .lock()
        .unwrap()
        .iter()
        .filter(|(number, _)| *number == generation)
        .filter_map(|(_, frame)| match frame {
            FollowerToServer::Keystrokes(bytes) => Some(bytes.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn screen_requests(received: &Received, generation: u32) -> usize {
    received
        .lock()
        .unwrap()
        .iter()
        .filter(|(number, frame)| {
            *number == generation && *frame == FollowerToServer::RequestScreenBacklog
        })
        .count()
}

/// One test's world: the viewer's home, the user's session-socket directory
/// and the path the runner binds in it.
struct Fixture {
    world: ScratchWorld,
    log: FailureLog,
    runtime_dir: PathBuf,
    socket: PathBuf,
    received: Received,
}

impl Fixture {
    fn new(test: &str) -> Self {
        let world = ScratchWorld::new("ah-lu6v-").expect("scratch world");
        let runtime_dir = world.path().join("x");
        let dir = runtime_dir.join("ah-sess").join(SESSION);
        std::fs::create_dir_all(&dir).unwrap();
        // The directories of a session's sockets are the user's alone.
        for path in [runtime_dir.join("ah-sess"), dir.clone()] {
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
        }
        Self {
            socket: dir.join("runner.sock"),
            log: FailureLog::new(SUITE, test),
            world,
            runtime_dir,
            received: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn generation(&self, number: u32) -> Generation {
        let screen: &'static str = match number {
            1 => "GEN1-SCREEN",
            2 => "GEN2-SCREEN",
            _ => "GEN3-SCREEN",
        };
        Generation::bind(&self.socket, number, screen, &self.received)
    }

    /// The viewer, once it has drawn the first generation's screen.
    /// A viewer that is not the one of a launch (`ah session attach <id>`).
    fn plain_viewer(&self, window_ms: u64) -> Viewer {
        let viewer = Viewer::start_as(&self.world, &self.runtime_dir, SESSION, window_ms, false);
        wait_for("the viewer to paint the first screen", PATIENCE, || {
            viewer.screen_text().contains("GEN1-SCREEN")
        });
        viewer
    }

    fn viewer(&self, window_ms: u64) -> Viewer {
        let viewer = Viewer::start(&self.world, &self.runtime_dir, SESSION, window_ms);
        wait_for("the viewer to paint the first screen", PATIENCE, || {
            viewer.screen_text().contains("GEN1-SCREEN")
        });
        viewer
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = std::fs::copy(
                self.world.path().join("viewer.stderr"),
                self.log.path().with_extension("viewer.stderr"),
            );
            self.log.note(&format!(
                "frames received: {:?}",
                self.received.lock().unwrap()
            ));
        }
    }
}

/// `RunnerReplacing`, the release of the socket, a new runner on the same
/// path: the viewer survives it, shows the new screen, and the keys typed in
/// the gap reach the new runner once, in order, and not the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_lives_through_its_runners_replacement() {
    let mut fixture = Fixture::new("a-viewer-lives-through-its-runners-replacement");
    let first = fixture.generation(1);
    let mut viewer = fixture.viewer(60_000);
    wait_for("the viewer to ask for the screen", PATIENCE, || {
        screen_requests(&fixture.received, 1) >= 1
    });

    // A key typed before the fence reaches the old runner.
    viewer.type_bytes(b"before\r");
    wait_for(
        "the old runner to get a key typed before the fence",
        PATIENCE,
        || typed_at(&fixture.received, 1) == b"before\r",
    );

    first.order(Order::Replacing);
    wait_for("the placeholder", PATIENCE, || {
        viewer.screen_text().contains(PLACEHOLDER)
    });

    // Typed while the placeholder stands: buffered, in order, not sent.
    viewer.type_bytes(b"one ");
    std::thread::sleep(Duration::from_millis(200));
    viewer.type_bytes(b"two\r");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        typed_at(&fixture.received, 1),
        b"before\r",
        "keys typed under the placeholder are not sent to the runner being replaced"
    );

    // The old runner releases the socket. The viewer is not at the session's
    // end: it keeps waiting, with the socket unbound for a while.
    first.release().await;
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        viewer.still_running(),
        "the release of the socket is not the session's end"
    );

    // The new runner binds the same path.
    let second = fixture.generation(2);
    wait_for(
        "the viewer to reconnect and show the new screen",
        PATIENCE,
        || viewer.screen_text().contains("GEN2-SCREEN"),
    );
    wait_for("the new runner to get the buffered keys", PATIENCE, || {
        typed_at(&fixture.received, 2) == b"one two\r"
    });
    assert_eq!(
        screen_requests(&fixture.received, 2),
        1,
        "the new runner is asked for its screen once"
    );
    // The screen request is the first frame the new runner is sent, and the
    // keys follow it.
    let order: Vec<_> = fixture
        .received
        .lock()
        .unwrap()
        .iter()
        .filter(|(number, _)| *number == 2)
        .map(|(_, frame)| matches!(frame, FollowerToServer::Keystrokes(_)))
        .collect();
    assert_eq!(
        order.first(),
        Some(&false),
        "the screen request comes first"
    );
    assert!(
        viewer.still_running(),
        "the viewer stays up after the hand-over"
    );
    assert!(!viewer.screen_text().contains("Session lu6view1 ended"));

    // Live again: new output reaches the pane, and a key goes to the new
    // runner, once.
    second.order(Order::Text("LIVE-FROM-GEN2".into()));
    wait_for("the new runner's output", PATIENCE, || {
        viewer.screen_text().contains("LIVE-FROM-GEN2")
    });
    viewer.type_bytes(b"after\r");
    wait_for("the new runner to get a live key", PATIENCE, || {
        typed_at(&fixture.received, 2) == b"one two\rafter\r"
    });
    assert_eq!(typed_at(&fixture.received, 1), b"before\r");

    // The session's end, reported by the new runner, ends the viewer with the
    // agent's status.
    second.order(Order::Exit(7));
    assert_eq!(viewer.exit_code(PATIENCE), Some(7));
    fixture.log.note("lived through the replacement");
}

/// A replacement that never comes: once the window passes the viewer ends with
/// `EX_TEMPFAIL`, saying why, and not with the failure of an unreported exit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_whose_runner_is_never_replaced_ends_with_75() {
    let fixture = Fixture::new("a-viewer-whose-runner-is-never-replaced-ends-with-75");
    let first = fixture.generation(1);
    let mut viewer = fixture.viewer(1_500);
    wait_for("the viewer to ask for the screen", PATIENCE, || {
        screen_requests(&fixture.received, 1) >= 1
    });
    first.order(Order::Replacing);
    wait_for("the placeholder", PATIENCE, || {
        viewer.screen_text().contains(PLACEHOLDER)
    });
    first.release().await;
    assert_eq!(
        viewer.exit_code(Duration::from_secs(30)),
        Some(75),
        "the viewer ends with EX_TEMPFAIL when no runner answers in the window"
    );
    assert!(
        viewer.screen_text().contains("no new runner"),
        "it says why: {:?}",
        viewer.screen_text()
    );
}

/// The same, for an attach that is not the viewer of a launch (operator
/// decision of 2026-11-12): a viewer that gives up waiting through a runner
/// replacement ends with `EX_TEMPFAIL` whether or not it was `--launched`,
/// where a plain attach used to exit 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_attach_whose_runner_is_never_replaced_ends_with_75_too() {
    let fixture = Fixture::new("a-plain-attach-whose-runner-is-never-replaced-ends-with-75-too");
    let first = fixture.generation(1);
    let mut viewer = fixture.plain_viewer(1_500);
    wait_for("the viewer to ask for the screen", PATIENCE, || {
        screen_requests(&fixture.received, 1) >= 1
    });
    first.order(Order::Replacing);
    wait_for("the placeholder", PATIENCE, || {
        viewer.screen_text().contains(PLACEHOLDER)
    });
    first.release().await;
    assert_eq!(
        viewer.exit_code(Duration::from_secs(30)),
        Some(75),
        "a plain attach ends with EX_TEMPFAIL when no runner answers in the window"
    );
    assert!(
        viewer.screen_text().contains("no new runner"),
        "{:?}",
        viewer.screen_text()
    );
}

/// `RunnerReplacingAborted` lifts the placeholder and repaints the agent's
/// screen, and the keys typed under the placeholder go to the runner that
/// stayed: no reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_aborted_replacement_lifts_the_placeholder_and_sends_the_buffered_keys() {
    let mut fixture =
        Fixture::new("an-aborted-replacement-lifts-the-placeholder-and-sends-the-buffered-keys");
    let first = fixture.generation(1);
    let mut viewer = fixture.viewer(60_000);
    wait_for("the viewer to ask for the screen", PATIENCE, || {
        screen_requests(&fixture.received, 1) >= 1
    });

    first.order(Order::Replacing);
    wait_for("the placeholder", PATIENCE, || {
        viewer.screen_text().contains(PLACEHOLDER)
    });
    viewer.type_bytes(b"kept ");
    std::thread::sleep(Duration::from_millis(200));
    viewer.type_bytes(b"keys\r");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        typed_at(&fixture.received, 1).is_empty(),
        "buffered under the placeholder"
    );

    let mark = viewer.mark();
    first.order(Order::Aborted);
    wait_for("the agent's screen to be painted again", PATIENCE, || {
        viewer.drew_since(mark, "GEN1-SCREEN")
    });
    wait_for("the runner to get the buffered keys", PATIENCE, || {
        typed_at(&fixture.received, 1) == b"kept keys\r"
    });
    assert_eq!(
        screen_requests(&fixture.received, 1),
        1,
        "the viewer did not reconnect"
    );
    assert!(viewer.still_running());

    // The session goes on as before: live output and keys.
    first.order(Order::Text("STILL-GEN1".into()));
    wait_for("live output after the abort", PATIENCE, || {
        viewer.drew_since(mark, "STILL-GEN1")
    });
    viewer.type_bytes(b"x");
    wait_for("a live key", PATIENCE, || {
        typed_at(&fixture.received, 1) == b"kept keys\rx"
    });
    fixture.log.note("abort lifted the placeholder");
}

/// An exit frame ends the viewer with the agent's status; with no
/// `RunnerReplacing` since, a stream that just ends is a session that ended
/// without a status (1), as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exit_with_no_replacement_ends_the_viewer_with_the_agents_status() {
    let fixture =
        Fixture::new("an-exit-with-no-replacement-ends-the-viewer-with-the-agents-status");
    let first = fixture.generation(1);
    let mut viewer = fixture.viewer(60_000);
    first.order(Order::Exit(3));
    assert_eq!(viewer.exit_code(PATIENCE), Some(3));
    first.release().await;

    // No frame at all and no `RunnerReplacing`: the session ended, unreported.
    let fixture = Fixture::new("a-stream-that-ends-with-no-replacement-is-a-session-that-ended");
    let first = fixture.generation(1);
    let mut viewer = fixture.viewer(60_000);
    first.release().await;
    assert_eq!(
        viewer.exit_code(PATIENCE),
        Some(1),
        "an end with no status and no replacement keeps today's status"
    );
}

/// A Stop after the fence cancels the hand-over: the runner then reports the
/// agent's exit like any session's, and the viewer ends with it, not waiting
/// for a replacement.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exit_after_the_fence_still_ends_the_viewer() {
    let fixture = Fixture::new("an-exit-after-the-fence-still-ends-the-viewer");
    let first = fixture.generation(1);
    let mut viewer = fixture.viewer(60_000);
    wait_for("the viewer to ask for the screen", PATIENCE, || {
        screen_requests(&fixture.received, 1) >= 1
    });
    first.order(Order::Replacing);
    wait_for("the placeholder", PATIENCE, || {
        viewer.screen_text().contains(PLACEHOLDER)
    });
    first.order(Order::Exit(5));
    assert_eq!(viewer.exit_code(PATIENCE), Some(5));
}

/// Every replacement has a reconnect window of its own: the second hand-over of
/// a viewer's life, whose new runner binds later than the first window's end,
/// is lived through as well. (A deadline kept from the first gap made the
/// viewer give up at once.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_replacement_has_a_reconnect_window_of_its_own() {
    let fixture = Fixture::new("each-replacement-has-a-reconnect-window-of-its-own");
    let first = fixture.generation(1);
    // A window of 6 s, gaps of 1 s and 4.5 s: the second gap ends after the end
    // of the first one's window (6 s after the first release), inside its own.
    // The reconnection backs off (100 ms doubling to 2 s), so it connects a
    // little after a runner binds, not at once.
    let mut viewer = fixture.viewer(6_000);
    wait_for("the viewer to ask for the screen", PATIENCE, || {
        screen_requests(&fixture.received, 1) >= 1
    });
    first.order(Order::Replacing);
    wait_for("the placeholder", PATIENCE, || {
        viewer.screen_text().contains(PLACEHOLDER)
    });
    first.release().await;
    std::thread::sleep(Duration::from_millis(1000));
    let second = fixture.generation(2);
    wait_for("the second runner's screen", PATIENCE, || {
        viewer.screen_text().contains("GEN2-SCREEN")
    });

    let mark = viewer.mark();
    second.order(Order::Replacing);
    wait_for("the placeholder again", PATIENCE, || {
        viewer.drew_since(mark, PLACEHOLDER)
    });
    second.release().await;
    std::thread::sleep(Duration::from_millis(4500));
    assert!(
        viewer.still_running(),
        "the second gap is inside its own window"
    );
    let third = fixture.generation(3);
    wait_for("the third runner's screen", PATIENCE, || {
        viewer.drew_since(mark, "GEN3-SCREEN")
    });
    third.order(Order::Exit(0));
    assert_eq!(viewer.exit_code(PATIENCE), Some(0));
}

/// A listener that accepts and closes (the old runner not yet gone) is not
/// connected to in a tight loop: the attempts are paced by the backoff, and the
/// viewer connects to the runner that binds at last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_closed_without_a_frame_are_retried_with_a_pause() {
    let fixture = Fixture::new("connections-closed-without-a-frame-are-retried-with-a-pause");
    let first = fixture.generation(1);
    let mut viewer = fixture.viewer(60_000);
    wait_for("the viewer to ask for the screen", PATIENCE, || {
        screen_requests(&fixture.received, 1) >= 1
    });
    first.order(Order::Replacing);
    wait_for("the placeholder", PATIENCE, || {
        viewer.screen_text().contains(PLACEHOLDER)
    });
    first.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
    first.order(Order::Close);
    std::thread::sleep(Duration::from_millis(1500));
    let refused = first.refused.load(std::sync::atomic::Ordering::SeqCst);
    assert!(refused >= 1, "the viewer tried again");
    assert!(
        refused <= 12,
        "attempts are paced by a backoff, not made in a loop: {refused} in 1.5 s"
    );
    assert!(viewer.still_running());

    first.release().await;
    let second = fixture.generation(2);
    wait_for("the new runner's screen", PATIENCE, || {
        viewer.screen_text().contains("GEN2-SCREEN")
    });
    second.order(Order::Exit(0));
    assert_eq!(viewer.exit_code(PATIENCE), Some(0));
}
