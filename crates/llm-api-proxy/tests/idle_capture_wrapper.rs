// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

//! An idle capture wrapper sleeps, and it still shuts down promptly
//! (`specs/Auto-Daemonization.md` § Work that runs once per host, AD-AREQ9,
//! finding R7; milestone RA-M5 of
//! `milestones/2026-11-25-Single-Instance-Work.milestones.org`).
//!
//! A host runs one `llm-api-proxy raw-tls-mitm-launch` per session. Each one
//! used to poll two shutdown flags (the notification accept loop every
//! 100 ms, every connected client's writer every 50 ms) and park a runtime
//! worker per CPU, so a hundred idle sessions woke the host thousands of
//! times a second for nothing. These tests run the real binary with a
//! recorder connected, the way `ah` runs it, and read the kernel's
//! per-thread context-switch counters (`/proc/<pid>/task/<tid>/status`), so
//! a wakeup from any source counts, not only the ones this change removed.
//!
//! # Mocks
//!
//! None. The child is a `/bin/sh` loop that waits for a file, standing in
//! for an agent that makes no request: what is under test is the wrapper's
//! own idle behaviour and its shutdown, not an agent. The recorder is a plain
//! Unix socket that reads frames, as the recorder's listener does.

use std::collections::HashMap;
use std::io::Read as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use llm_api_proxy::notification_socket::ExpectedEventRequest;
use ssz::Decode as _;

/// The window over which an idle wrapper's wakeups are counted
/// (RA-M5: "for 30 s").
const IDLE_WINDOW: Duration = Duration::from_secs(30);

/// Time for the launch to finish starting (the child spawned, the recorder
/// greeted) before the idle window opens.
const SETTLE: Duration = Duration::from_secs(3);

/// The wrapper's own bound on its shutdown drains
/// (`RAW_MITM_SHUTDOWN_DRAIN_TIMEOUT`): a prompt shutdown finishes well
/// inside it.
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(5);

/// How the recorder reaches the wrapper's notification stream.
#[derive(Clone, Copy, Debug)]
enum RecorderLink {
    /// The wrapper binds `--notification-socket`; the recorder connects.
    Socket,
    /// The recorder binds `--notification-sink`; the wrapper connects.
    Sink,
}

/// A running `raw-tls-mitm-launch` whose child exits once `stop` exists.
struct Launch {
    child: Child,
    stop: PathBuf,
    /// The wrapper's stderr: a file, not a pipe, so a log nobody reads
    /// during the run cannot fill a pipe and block the wrapper.
    stderr: PathBuf,
    /// Taken by [`Launch::stop`]; `Drop` only ends the processes.
    recorder: Option<std::thread::JoinHandle<RecorderSaw>>,
    _root: tempfile::TempDir,
}

/// What the recorder's end of the notification stream received.
#[derive(Debug)]
struct RecorderSaw {
    frames: Vec<ExpectedEventRequest>,
    /// Whether the stream ended with an orderly close, not a read timeout.
    closed: bool,
}

/// Every frame on `stream` until the wrapper closes it.
fn read_frames(mut stream: UnixStream) -> RecorderSaw {
    stream.set_read_timeout(Some(Duration::from_secs(120))).expect("read timeout");
    let mut frames = Vec::new();
    loop {
        let mut len = [0u8; 4];
        match stream.read_exact(&mut len) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                return RecorderSaw {
                    frames,
                    closed: true,
                };
            }
            Err(_) => {
                return RecorderSaw {
                    frames,
                    closed: false,
                };
            }
        }
        let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
        stream.read_exact(&mut body).expect("read a frame");
        frames.push(ExpectedEventRequest::from_ssz_bytes(&body).expect("decode a frame"));
    }
}

/// Wait, bounded, for `condition`.
fn wait_until(what: &str, deadline: Duration, mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + deadline;
    while !condition() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Launch {
    fn start(link: RecorderLink) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let root_path = root.path().canonicalize().expect("canonical tempdir");
        let out_dir = root_path.join("capture");
        let socket = root_path.join("events.sock");
        let stop = root_path.join("stop");
        let stderr = root_path.join("stderr.log");

        let sink = matches!(link, RecorderLink::Sink)
            .then(|| UnixListener::bind(&socket).expect("bind the sink as the recorder does"));

        let mut args: Vec<String> = vec![
            "raw-tls-mitm-launch".into(),
            // A connect-redirect origin is required; a TEST-NET address
            // nothing dials.
            "--origin".into(),
            "192.0.2.1:443".into(),
            "--route".into(),
            "api.anthropic.com=http://127.0.0.1:9".into(),
            "--child-env-template".into(),
            "HTTPS_PROXY=http://{mitm_addr}".into(),
            "--out-dir".into(),
            out_dir.to_string_lossy().into_owned(),
        ];
        args.push(
            match link {
                RecorderLink::Socket => "--notification-socket",
                RecorderLink::Sink => "--notification-sink",
            }
            .into(),
        );
        args.push(socket.to_string_lossy().into_owned());
        args.extend([
            "--".into(),
            "/bin/sh".into(),
            "-c".into(),
            "while [ ! -e \"$1\" ]; do sleep 0.1; done".into(),
            "sh".into(),
            stop.to_string_lossy().into_owned(),
        ]);
        let child = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"))
            .args(&args)
            .env("HOME", &root_path)
            .env("RUST_LOG", "info")
            .env_remove("AH_LLM_API_PROXY_WORKER_THREADS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr).expect("create the stderr log"))
            .spawn()
            .expect("start raw-tls-mitm-launch");

        let recorder = match sink {
            Some(sink) => std::thread::spawn(move || {
                sink.set_nonblocking(true).expect("nonblocking sink");
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    match sink.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false).expect("blocking stream");
                            return read_frames(stream);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                Instant::now() < deadline,
                                "the wrapper never reached the sink"
                            );
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(error) => panic!("accept on the sink: {error}"),
                    }
                }
            }),
            None => {
                wait_until("the notification socket", Duration::from_secs(30), || {
                    socket.exists()
                });
                let stream = UnixStream::connect(&socket).expect("connect as the recorder");
                std::thread::spawn(move || read_frames(stream))
            }
        };
        Launch {
            child,
            stop,
            stderr,
            recorder: Some(recorder),
            _root: root,
        }
    }

    /// Per-thread context switches (voluntary and involuntary) of the
    /// wrapper, keyed by thread id. Each one is a time the thread ran after
    /// sleeping or was preempted, so their sum bounds its wakeups.
    fn context_switches(&self) -> HashMap<u32, u64> {
        let tasks = PathBuf::from(format!("/proc/{}/task", self.child.id()));
        let mut switches = HashMap::new();
        for entry in std::fs::read_dir(&tasks).expect("read the wrapper's tasks").flatten() {
            let Some(tid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            // A thread that exited between the listing and the read has
            // nothing more to count.
            let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
                continue;
            };
            let total = status
                .lines()
                .filter(|line| line.contains("ctxt_switches:"))
                .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
                .sum();
            switches.insert(tid, total);
        }
        switches
    }

    fn threads(&self) -> usize {
        std::fs::read_dir(format!("/proc/{}/task", self.child.id()))
            .map(|entries| entries.count())
            .unwrap_or(0)
    }

    /// Let the child exit, and wait, bounded, for the wrapper to follow.
    /// Returns how long the wrapper took after the child was told to stop,
    /// its stderr and what the recorder received.
    fn stop(mut self) -> (Duration, String, RecorderSaw) {
        std::fs::write(&self.stop, b"").expect("tell the child to exit");
        let told = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("wait for the wrapper") {
                break status;
            }
            if told.elapsed() > Duration::from_secs(60) {
                let _ = self.child.kill();
                panic!("the wrapper did not exit within 60 s of its child");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let took = told.elapsed();
        let stderr = std::fs::read_to_string(&self.stderr).unwrap_or_default();
        assert!(
            status.success(),
            "the wrapper exits with its child's status: {status:?}\n{stderr}"
        );
        let saw = self
            .recorder
            .take()
            .expect("the recorder is joined once")
            .join()
            .expect("the recorder thread");
        (took, stderr, saw)
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        // A failed assertion leaves the launch running: end the child's
        // wait, then the wrapper itself, which this test started.
        let _ = std::fs::write(&self.stop, b"");
        if matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(500));
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The wrapper's wakeups per second over [`IDLE_WINDOW`], with its thread
/// count, once the launch has settled.
fn idle_wakeups_per_second(launch: &Launch) -> (f64, usize) {
    std::thread::sleep(SETTLE);
    let before = launch.context_switches();
    std::thread::sleep(IDLE_WINDOW);
    let after = launch.context_switches();
    // A thread that started inside the window counts in full; one that
    // ended counts what it did before the window opened as nothing more.
    let woke: u64 = after
        .iter()
        .map(|(tid, total)| total.saturating_sub(before.get(tid).copied().unwrap_or(0)))
        .sum();
    (woke as f64 / IDLE_WINDOW.as_secs_f64(), launch.threads())
}

fn assert_quiet(link: RecorderLink) {
    let launch = Launch::start(link);
    let (rate, threads) = idle_wakeups_per_second(&launch);
    let (_, stderr, saw) = launch.stop();
    assert!(
        matches!(
            saw.frames.first(),
            Some(ExpectedEventRequest::TrafficSourceRecords(_))
        ),
        "the recorder was connected through the window ({link:?}): {:?}\n{stderr}",
        saw.frames
    );
    assert!(
        rate < 1.0,
        "an idle wrapper with a connected recorder ({link:?}) wakes {rate:.2} times a second over \
         {} s across {threads} threads; it should sleep until traffic or shutdown",
        IDLE_WINDOW.as_secs()
    );
}

#[test]
fn an_idle_proxy_has_no_timer_wakeups() {
    assert_quiet(RecorderLink::Socket);
}

#[test]
fn an_idle_proxy_delivering_to_a_sink_has_no_timer_wakeups() {
    assert_quiet(RecorderLink::Sink);
}

/// Without its poll, the wrapper still notices shutdown at once: the child
/// exits, the connected recorder's stream is flushed and closed, and the
/// wrapper exits inside its own drain bound, without any drain timing out.
#[test]
fn the_proxy_shuts_down_promptly_without_its_poll() {
    for link in [RecorderLink::Socket, RecorderLink::Sink] {
        let launch = Launch::start(link);
        std::thread::sleep(SETTLE);
        let (took, stderr, saw) = launch.stop();
        assert!(
            saw.closed,
            "the wrapper closes the recorder's stream when it shuts down ({link:?}): {stderr}"
        );
        assert!(
            matches!(
                saw.frames.first(),
                Some(ExpectedEventRequest::TrafficSourceRecords(_))
            ),
            "the recorder received the stream before it closed ({link:?}): {:?}",
            saw.frames
        );
        assert!(
            !stderr.contains("timed out"),
            "no shutdown drain runs to its bound ({link:?}):\n{stderr}"
        );
        assert!(
            took < SHUTDOWN_DEADLINE,
            "the wrapper exits within {SHUTDOWN_DEADLINE:?} of its child, took {took:?} \
             ({link:?}):\n{stderr}"
        );
    }
}
