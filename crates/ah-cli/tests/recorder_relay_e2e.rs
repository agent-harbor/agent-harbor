// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! The live recorder keeps relaying whatever its agent or its terminal does
//! (`specs/ah-agent-record.md` § "Relay guarantees"): keys typed while the
//! agent is not reading are held and delivered in order, a terminal that
//! stops draining blocks neither the agent's output nor the keys, and the
//! footer says which side is degraded while it is.
//!
//! Each test runs the real `ah agent record` live viewer in a pseudo-terminal
//! this test owns. The test is the terminal: it types into the PTY master,
//! reads (or, to stall the terminal, stops reading) what the recorder draws,
//! and keeps the screen with a vt100 parser. The recorded agent is a shell
//! script stand-in, because only a stand-in can be told to stop reading its
//! input and can log every byte it receives.
//!
//! * `keys_typed_while_the_agent_is_not_reading_arrive_in_order`: 128 KiB
//!   pasted and 2 KiB typed while the agent does not read. The footer shows
//!   "agent not reading input"; once the agent reads, it receives every byte
//!   in order and the notice clears. Before the fix the recorder discarded
//!   every key the PTY had no room for.
//! * `a_terminal_that_stops_draining_blocks_neither_output_nor_keys`: the
//!   terminal stops reading while the agent prints. The agent keeps running,
//!   keys typed meanwhile reach it, as do keys typed after switching to the
//!   Agent Activity view and back (F4), and once the terminal reads again the
//!   screen catches up; the footer said "terminal not draining" meanwhile and
//!   no longer does. Before the fix the recorder blocked in its draw, so the
//!   keys never arrived.
//! * `a_chatty_agent_s_exit_ends_the_recorder_promptly`: the agent prints as
//!   fast as it can for eight seconds, then exits. The recorder exits soon
//!   after it, and its screen showed the agent's last line. Before the fix
//!   the recorder drew a full frame for every chunk of output, fell behind
//!   the agent, and its exit waited behind minutes of queued frames (the
//!   frame pacer, `ah_tui::frame_pacer`, draws at most one per interval).
//!
//! Every run gets its own HOME, AH_HOME, XDG_RUNTIME_DIR, XDG_CACHE_HOME,
//! AH_SOCKET_DIR and AH_LOG_FILE. `ah agent record` without a session starts
//! no daemon. The recorder is closed with F10 and killed if it does not exit.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const COLS: u16 = 140;
const ROWS: u16 = 40;
/// How long the recorder may take to show the agent: a debug `ah` on a
/// heavily loaded host is slow to start.
const START_TIMEOUT: Duration = Duration::from_secs(150);
/// How long a relayed key or a footer change may take.
const RELAY_TIMEOUT: Duration = Duration::from_secs(30);
/// The footer notices (`specs/ah-agent-record.md` § "Relay guarantees").
const NOT_READING: &str = "agent not reading input";
const NOT_DRAINING: &str = "terminal not draining";

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_cli_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

/// What the terminal received: every byte, the screen they draw, and which
/// footer notices the bottom row showed at any point.
struct Received {
    bytes: Vec<u8>,
    screen: vt100::Parser,
    notices_seen: Vec<&'static str>,
    /// Text to look for on the screen after every read, and whether the
    /// screen has shown it at any point.
    watched: Option<(String, bool)>,
}

impl Received {
    /// Feed `data` to the screen in small pieces, noting every footer notice
    /// the bottom row shows in between: a notice drawn while the terminal was
    /// stalled reaches it in the same read as the frame that clears it.
    fn process(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
        for piece in data.chunks(64) {
            self.screen.process(piece);
            let footer = self.screen.screen().rows(0, COLS).nth(usize::from(ROWS) - 1);
            for notice in [NOT_READING, NOT_DRAINING] {
                if footer.as_deref().is_some_and(|row| row.contains(notice))
                    && !self.notices_seen.contains(&notice)
                {
                    self.notices_seen.push(notice);
                }
            }
        }
        if let Some((text, seen)) = &mut self.watched {
            if !*seen && self.screen.screen().contents().contains(text.as_str()) {
                *seen = true;
            }
        }
    }
}

type SharedWriter = Arc<Mutex<Box<dyn std::io::Write + Send>>>;

/// The terminal the recorder runs in: a PTY whose master this test reads and
/// types into. The reader answers the cursor-position and device-attribute
/// queries a terminal answers, and stops reading while `paused`.
struct TestTerminal {
    writer: SharedWriter,
    received: Arc<Mutex<Received>>,
    paused: Arc<AtomicBool>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl TestTerminal {
    fn start(command: CommandBuilder) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open the test terminal");
        let child = pair.slave.spawn_command(command).expect("spawn ah agent record");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("terminal reader");
        let writer: SharedWriter = Arc::new(Mutex::new(
            pair.master.take_writer().expect("terminal writer"),
        ));
        let received = Arc::new(Mutex::new(Received {
            bytes: Vec::new(),
            screen: vt100::Parser::new(ROWS, COLS, 0),
            notices_seen: Vec::new(),
            watched: None,
        }));
        let paused = Arc::new(AtomicBool::new(false));
        {
            let received = Arc::clone(&received);
            let paused = Arc::clone(&paused);
            let replies = Arc::clone(&writer);
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    if paused.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    let n = match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let data = &buf[..n];
                    received.lock().expect("received").process(data);
                    answer_queries(data, &replies);
                }
            });
        }
        Self {
            writer,
            received,
            paused,
            child,
            _master: pair.master,
        }
    }

    fn screen(&self) -> String {
        self.received.lock().expect("received").screen.screen().contents()
    }

    fn received_len(&self) -> usize {
        self.received.lock().expect("received").bytes.len()
    }

    /// Whether the footer showed `notice` at any point so far.
    fn notice_seen(&self, notice: &str) -> bool {
        self.received.lock().expect("received").notices_seen.contains(&notice)
    }

    /// Note from now on whether the screen ever shows `text`.
    fn watch_for(&self, text: &str) {
        self.received.lock().expect("received").watched = Some((text.to_string(), false));
    }

    /// Whether the screen showed the text given to [`Self::watch_for`].
    fn watched_seen(&self) -> bool {
        self.received
            .lock()
            .expect("received")
            .watched
            .as_ref()
            .is_some_and(|(_, seen)| *seen)
    }

    fn type_bytes(&self, bytes: &[u8]) {
        let mut writer = self.writer.lock().expect("terminal writer");
        writer.write_all(bytes).expect("type into the terminal");
        writer.flush().expect("flush the terminal");
    }

    /// Whether `done` comes to hold for the screen within `timeout`; logs the
    /// screen either way.
    fn eventually(
        &self,
        log: &mut TestLog,
        what: &str,
        timeout: Duration,
        done: impl Fn(&str) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let screen = self.screen();
            if done(&screen) {
                log.line(format!("== {what}: ok\n{screen}"));
                return true;
            }
            if Instant::now() > deadline {
                log.line(format!("== {what}: TIMEOUT\n{screen}"));
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Wait until `done` holds for the screen; panics with the screen and
    /// `what` otherwise.
    fn wait_for(
        &self,
        log: &mut TestLog,
        what: &str,
        timeout: Duration,
        done: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let screen = self.screen();
            if done(&screen) {
                log.line(format!("== {what}: ok\n{screen}"));
                return screen;
            }
            if Instant::now() > deadline {
                // Every byte the terminal received, for replaying the screen.
                let bytes = log.path.with_extension("terminal");
                let _ = std::fs::write(&bytes, &self.received.lock().expect("received").bytes);
                log.line(format!(
                    "== {what}: TIMEOUT (terminal bytes: {})\n{screen}",
                    bytes.display()
                ));
                panic!(
                    "timed out waiting for {what}; screen:\n{screen}\nlog: {}",
                    log.path.display()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Close the recorder with F10 (`keys:close-session-to-dashboard`), which
    /// also ends its agent; kill it when it does not exit.
    fn close(&mut self) {
        self.paused.store(false, Ordering::SeqCst);
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.write_all(b"\x1b[21~");
            let _ = writer.flush();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                eprintln!("recorder exited: {status:?}");
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("recorder did not exit on F10; killing it");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for TestTerminal {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            self.close();
        }
    }
}

/// Reply to the terminal queries in `data` as a terminal would: the cursor
/// position (`CSI 6 n`) and the primary device attributes (`CSI c`).
fn answer_queries(data: &[u8], replies: &SharedWriter) {
    let text = String::from_utf8_lossy(data);
    let positions = text.matches("\x1b[6n").count();
    let attributes = text.matches("\x1b[c").count() + text.matches("\x1b[0c").count();
    if positions + attributes == 0 {
        return;
    }
    let Ok(mut replies) = replies.lock() else {
        return;
    };
    for _ in 0..positions {
        let _ = replies.write_all(b"\x1b[1;1R");
    }
    for _ in 0..attributes {
        let _ = replies.write_all(b"\x1b[?62;22c");
    }
    let _ = replies.flush();
}

/// A temporary world for one recorder run, every per-user location private.
struct World {
    root: tempfile::TempDir,
    runtime: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp root");
        for dir in ["home", "ah-home", "cache", "work"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("mkdir");
        }
        // Sockets live under the runtime directory: keep its path short.
        let runtime =
            tempfile::Builder::new().prefix("ahrl").tempdir_in("/tmp").expect("runtime dir");
        std::fs::create_dir_all(runtime.path().join("sockets")).expect("socket dir");
        Self { root, runtime }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// `ah agent record --out-file <ahr> -- bash <agent>` with `env`, in the
    /// isolated environment.
    fn recorder(&self, agent_script: &str, env: &[(&str, String)]) -> CommandBuilder {
        let agent = self.path("agent.sh");
        std::fs::write(&agent, agent_script).expect("write the stand-in agent");
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_ah"));
        command.args(["agent", "record", "--out-file"]);
        command.arg(self.path("session.ahr"));
        command.args(["--", "bash"]);
        command.arg(&agent);
        command.cwd(self.path("work"));
        command.env_clear();
        let path = std::env::var_os("PATH").unwrap_or_default();
        command.env("PATH", path);
        command.env("TERM", "xterm-256color");
        command.env("HOME", self.path("home"));
        command.env("_AH_TEST_HOME", self.path("home"));
        command.env("AH_HOME", self.path("ah-home"));
        command.env("XDG_CACHE_HOME", self.path("cache"));
        command.env("XDG_RUNTIME_DIR", self.runtime.path());
        command.env("AH_SOCKET_DIR", self.runtime.path().join("sockets"));
        command.env("AH_LOG_FILE", self.path("ah.log"));
        for (key, value) in env {
            command.env(key, value);
        }
        command
    }
}

fn read_file(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

/// A stand-in agent that does not read its input until the file `$GO`
/// exists, then reads exactly `$COUNT` bytes into `$OUT`. Raw mode: no line
/// editing, no echo.
const NOT_READING_AGENT: &str = r#"stty raw -echo
printf 'AGENT-READY\r\n'
while [ ! -e "$GO" ]; do sleep 0.05; done
head -c "$COUNT" > "$OUT"
printf 'AGENT-READ-ALL\r\n'
sleep 600
"#;

#[test]
fn keys_typed_while_the_agent_is_not_reading_arrive_in_order() {
    let name = "keys_typed_while_the_agent_is_not_reading_arrive_in_order";
    let mut log = TestLog::new(name);
    let world = World::new();
    let go = world.path("go");
    let out = world.path("received");

    // 128 KiB pasted, then 2 KiB typed one key at a time: more than the
    // kernel holds for a PTY's input, so most of it waits in the recorder.
    let paste: Vec<u8> = (0..128 * 1024)
        .map(|i: usize| b"abcdefghijklmnopqrstuvwxyz0123456789"[(i / 64 + i) % 36])
        .collect();
    let typed: Vec<u8> = (0..2048).map(|i: usize| b"zyxwvutsrqponmlkjihgfedcba"[i % 26]).collect();
    let mut expected = paste.clone();
    expected.extend_from_slice(&typed);

    let terminal = TestTerminal::start(world.recorder(
        NOT_READING_AGENT,
        &[
            ("GO", go.display().to_string()),
            ("OUT", out.display().to_string()),
            ("COUNT", expected.len().to_string()),
        ],
    ));
    terminal.wait_for(&mut log, "the stand-in is ready", START_TIMEOUT, |screen| {
        screen.contains("AGENT-READY")
    });
    std::thread::sleep(Duration::from_millis(500));

    // The recorder asked for bracketed paste: the paste arrives as one.
    let mut bracketed = b"\x1b[200~".to_vec();
    bracketed.extend_from_slice(&paste);
    bracketed.extend_from_slice(b"\x1b[201~");
    terminal.type_bytes(&bracketed);
    for chunk in typed.chunks(64) {
        terminal.type_bytes(chunk);
        std::thread::sleep(Duration::from_millis(20));
    }

    // The footer says the agent is holding input up (asserted below, after
    // the input itself).
    let held_notice_shown = terminal.eventually(
        &mut log,
        "the footer names held input",
        RELAY_TIMEOUT,
        |screen| screen.contains(NOT_READING),
    );

    std::fs::write(&go, b"").expect("let the agent read");
    let deadline = Instant::now() + RELAY_TIMEOUT;
    while read_file(&out).len() < expected.len() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let received = read_file(&out);
    log.line(format!(
        "agent received {} of {} bytes",
        received.len(),
        expected.len()
    ));
    if let Some(at) = received.iter().zip(&expected).position(|(got, sent)| got != sent) {
        panic!(
            "the agent's input differs from what was typed at byte {at} of {}; log: {}",
            expected.len(),
            log.path.display()
        );
    }
    assert!(
        received.len() == expected.len(),
        "the agent received {} of the {} bytes typed while it was not reading; log: {}",
        received.len(),
        expected.len(),
        log.path.display()
    );
    assert!(
        held_notice_shown,
        "the footer never said {NOT_READING:?} while the agent held input up; log: {}",
        log.path.display()
    );

    terminal.wait_for(
        &mut log,
        "the notice clears once the agent reads",
        RELAY_TIMEOUT,
        |screen| screen.contains("AGENT-READ-ALL") && !screen.contains(NOT_READING),
    );
}

/// A stand-in agent that prints a numbered line every 10 ms (and the number
/// to `$PROGRESS`) and appends every byte it receives to `$KEYS`.
const PRINTING_AGENT: &str = r#"stty raw -echo
exec 3<&0
cat <&3 > "$KEYS" &
printf 'AGENT-READY\r\n'
fill=$(printf '%0100d' 0)
i=0
while [ $i -lt 60000 ]; do
  i=$((i + 1))
  echo "$i" > "$PROGRESS"
  printf 'line %06d %s\r\n' "$i" "$fill"
  sleep 0.01
done
"#;

fn progress(path: &Path) -> u64 {
    String::from_utf8_lossy(&read_file(path)).trim().parse().unwrap_or(0)
}

#[test]
fn a_terminal_that_stops_draining_blocks_neither_output_nor_keys() {
    let name = "a_terminal_that_stops_draining_blocks_neither_output_nor_keys";
    let mut log = TestLog::new(name);
    let world = World::new();
    let keys = world.path("keys");
    let progress_file = world.path("progress");
    std::fs::write(&keys, b"").expect("keys file");

    let terminal = TestTerminal::start(world.recorder(
        PRINTING_AGENT,
        &[
            ("KEYS", keys.display().to_string()),
            ("PROGRESS", progress_file.display().to_string()),
        ],
    ));
    terminal.wait_for(&mut log, "the agent prints", START_TIMEOUT, |screen| {
        screen.contains("line 0000")
    });

    // The terminal stops draining. The agent's output fills the PTY between
    // the recorder and this terminal within a fraction of a second.
    terminal.paused.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(4));
    let at_stall = progress(&progress_file);
    let received_at_stall = terminal.received_len();
    log.line(format!(
        "stalled at agent line {at_stall}, {received_at_stall} bytes received"
    ));

    // Keys typed while the terminal is not draining reach the agent.
    terminal.type_bytes(b"stall-keys-42");
    let deadline = Instant::now() + RELAY_TIMEOUT;
    while !String::from_utf8_lossy(&read_file(&keys)).contains("stall-keys-42")
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    let keys_received = String::from_utf8_lossy(&read_file(&keys)).into_owned();
    let still_stalled = terminal.received_len() == received_at_stall;
    let later = progress(&progress_file);
    log.line(format!(
        "agent line {later} after the keys; keys received {keys_received:?}; \
         terminal still stalled: {still_stalled}"
    ));
    assert!(
        still_stalled,
        "the terminal kept receiving while it was meant to be stalled; log: {}",
        log.path.display()
    );
    if !keys_received.contains("stall-keys-42") {
        panic!(
            "keys typed while the terminal was not draining never reached the agent \
             (it received {keys_received:?}); log: {}",
            log.path.display()
        );
    }
    assert!(
        later > at_stall,
        "the agent stopped making progress while the terminal was not draining \
         (line {at_stall} then {later}); log: {}",
        log.path.display()
    );

    // The runtime UI switch (F4) there and back, still stalled: the switch
    // writes to the terminal too, and must not stop the relay either. Keys
    // typed after it reach the agent again.
    terminal.type_bytes(b"\x1bOS");
    std::thread::sleep(Duration::from_millis(300));
    terminal.type_bytes(b"\x1bOS");
    std::thread::sleep(Duration::from_millis(300));
    terminal.type_bytes(b"after-switch-77");
    let deadline = Instant::now() + RELAY_TIMEOUT;
    while !String::from_utf8_lossy(&read_file(&keys)).contains("after-switch-77")
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    let keys_received = String::from_utf8_lossy(&read_file(&keys)).into_owned();
    log.line(format!(
        "keys received after the switch {keys_received:?}; terminal still stalled: {}",
        terminal.received_len() == received_at_stall
    ));
    assert!(
        keys_received.contains("after-switch-77"),
        "keys typed after switching views while the terminal was not draining never \
         reached the agent (it received {keys_received:?}); log: {}",
        log.path.display()
    );

    // The terminal drains again: the screen catches up with the agent.
    terminal.paused.store(false, Ordering::SeqCst);
    let caught_up_to = progress(&progress_file);
    terminal.wait_for(&mut log, "the screen catches up", RELAY_TIMEOUT, |screen| {
        screen
            .lines()
            .filter_map(|line| line.split_once("line ")?.1.get(..6)?.parse::<u64>().ok())
            .any(|line| line >= caught_up_to)
    });
    assert!(
        terminal.notice_seen(NOT_DRAINING),
        "the footer never said {NOT_DRAINING:?} while the terminal was stalled; log: {}",
        log.path.display()
    );
    terminal.wait_for(&mut log, "the notice clears", RELAY_TIMEOUT, |screen| {
        !screen.contains(NOT_DRAINING)
    });
}

/// A stand-in agent that prints numbered lines as fast as the shell can for
/// eight seconds (every `printf` its own small write), prints its last line,
/// creates `$DONE` and exits.
const CHATTY_AGENT: &str = r#"printf 'AGENT-READY\r\n'
fill=$(printf '%0100d' 0)
i=0
end=$((SECONDS + 8))
while [ $SECONDS -lt $end ]; do
  i=$((i + 1))
  printf 'line %06d %s\r\n' "$i" "$fill"
done
printf 'AGENT-LAST-LINE %06d\r\n' "$i"
: > "$DONE"
"#;

#[test]
fn a_chatty_agent_s_exit_ends_the_recorder_promptly() {
    let name = "a_chatty_agent_s_exit_ends_the_recorder_promptly";
    let mut log = TestLog::new(name);
    let world = World::new();
    let done = world.path("done");

    let mut terminal =
        TestTerminal::start(world.recorder(CHATTY_AGENT, &[("DONE", done.display().to_string())]));
    terminal.watch_for("AGENT-LAST-LINE");
    // Any of its lines: the agent may be thousands of lines in by the time
    // the first frame is read.
    terminal.wait_for(&mut log, "the agent prints", START_TIMEOUT, |screen| {
        screen.contains("line 0") || screen.contains("AGENT-LAST-LINE")
    });

    // The agent prints for eight seconds; with backpressure it may take
    // longer, as its writes wait for the recorder.
    let deadline = Instant::now() + Duration::from_secs(300);
    while !done.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        done.exists(),
        "the agent never finished printing; log: {}",
        log.path.display()
    );
    let agent_done = Instant::now();

    // The recorder ends with its agent. A recorder behind its agent's output
    // handles the exit only after everything queued before it.
    const EXIT_TIMEOUT: Duration = Duration::from_secs(60);
    let mut status = None;
    while agent_done.elapsed() < EXIT_TIMEOUT {
        if let Ok(Some(exited)) = terminal.child.try_wait() {
            status = Some(exited);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let lag = agent_done.elapsed();
    let last_line_drawn = terminal.watched_seen();
    log.line(format!(
        "recorder exit {status:?} {lag:?} after the agent; last line drawn: {last_line_drawn}; \
         {} bytes received",
        terminal.received_len()
    ));
    assert!(
        status.is_some(),
        "the recorder was still running {lag:?} after its agent exited: it fell behind \
         the agent's output; log: {}",
        log.path.display()
    );
    assert!(
        last_line_drawn,
        "the screen never showed the agent's last line; log: {}",
        log.path.display()
    );
}
