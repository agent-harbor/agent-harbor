// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connection the **shim** opens to the recorder gets a send buffer that
//! holds a whole `CommandStart`, so a stalled or oversubscribed recorder
//! cannot stall the traced process.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "2. Fail-Open Connection
//! Strategy". Issue #701, commit `0c2a60a669`.
//!
//! A `CommandStart` carries the traced process's whole environment — about
//! 190 KB in a Nix development shell. macOS gives a unix stream socket an
//! 8 KiB send buffer (`net.local.stream.sendspace`), and on a unix socket it
//! is the **sender's** buffer that bounds a write, not the reader's: with the
//! default, one `CommandStart` becomes dozens of partial writes that each
//! wait for the recorder to drain the one before. So
//! `CommandTraceClient::connect` asks for `DEFAULT_SEND_BUFFER_BYTES` (1 MiB)
//! before it sends anything.
//!
//! That is **insurance against a stalled recorder**, not a saving on every
//! exec: a traced process start costs about 2 ms at the median (issue #701;
//! the earlier 0.3–0.5 s and 130 ms figures were withdrawn as artifacts of a
//! swap-thrashing host). What it buys is bounded: a 187 KB send against a
//! receiver stalled 3 s blocks for the whole 3050 ms at the 8 KiB default and
//! for 0.1 ms at 1 MiB.
//!
//! `ah-command-trace-client` covers this from the client's side, against a
//! test double (`a_large_command_start_does_not_wait_for_the_recorder`,
//! `a_message_is_written_as_one_frame`). Nothing covered it from the
//! **shim's** side, which is where the property is actually needed and where
//! it can be lost without any of those tests noticing: a new `connect` call
//! site in the shim, a `.send_buffer_bytes(None)` on one of the existing
//! ones, or a `ShimIO::set_send_buffer` that stops delegating to
//! `request_send_buffer` would each leave the client's tests green. Both
//! cases here therefore observe the **real** socket the shim's own path
//! opened, with the real artifact loaded by the real dynamic loader:
//!
//! - [`the_shims_recorder_connection_holds_a_full_environment_command_start`]
//!   reads `SO_SNDBUF` off that socket from inside the shimmed process and
//!   requires it to hold a full-environment `CommandStart` frame, and to be
//!   larger than the send buffer this kernel gives a fresh unix socket.
//!   Observed on macOS 26.5: 1048576 bytes on the shim's connection, against
//!   a default of 8192 and a 197438-byte frame. The second half is what bites
//!   on a platform whose default is already large (Linux's
//!   `net.core.wmem_max` is 212992 bytes by default, which a 192 KB frame
//!   fits). Observed on Linux with `wmem_max` raised to 4194304: 2097152
//!   bytes (Linux doubles the request), against a default of 212992.
//! - [`a_full_environment_start_does_not_wait_for_a_stalled_recorder`] proves
//!   the consequence end to end, and without a wall-clock threshold: the
//!   recorder answers the handshake and then reads nothing for
//!   [`RECORDER_STALL`], and the shimmed process must have **exited before
//!   the recorder read its first byte** — which it cannot do while blocked
//!   mid-`CommandStart`. Observed: the helper exited 5.997 s before the first
//!   read, and the recorder then took the whole 197 KB start; with
//!   `.send_buffer_bytes(None)` at the shim's call sites it exited after it.
//!   On a platform whose default buffer already holds the frame this case
//!   passes either way, so it corroborates the first rather than replacing
//!   it.
//!
//! Each case writes its full trail to a unique log under
//! `target/test-logs/ah-command-trace-shim-trace-connection-send-buffer/`,
//! prints nothing on success, and names the log on failure.

#![cfg(unix)]

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_command_trace_proto::{CommandStart, HandshakeResponse, Response, encode_ssz};

/// Selects the helper, and which case it is running.
const HELPER_ENV: &str = "AH_TEST_SENDBUF_HELPER";
/// Where the helper writes what it observed.
const REPORT_ENV: &str = "AH_TEST_SENDBUF_REPORT";
/// The variables `<prefix><n>` carry the padding that makes the helper's
/// environment as large as a development shell's, so the `CommandStart` the
/// shim self-reports is the size the issue is about.
const PADDING_ENV_PREFIX: &str = "AH_TEST_SENDBUF_PADDING_";
/// Over how many variables the padding is spread. Linux refuses an exec with
/// one environment string over 32 pages (`MAX_ARG_STRLEN`, execve(2)): 128 KiB
/// with 4 KiB pages, less than the padding as a whole.
const PADDING_VARIABLES: usize = 4;

/// `stackable_hooks::auto_propagation::LEAVE_MARKER`, spelled here because
/// this test does not link `stackable-hooks` (the shim is a `cdylib`); the
/// shim crate's own `the_disable_variable_is_the_hooks_leave_marker` keeps the
/// two names equal.
///
/// Without it this test measures **the wrong shim**. These cases are often run
/// from inside a recorded Agent Harbor session, whose own shim is already
/// inserted into the test runner; its propagation hooks put that copy into
/// every child, `env_clear` included, and the copy that loads first is the one
/// the election makes active (`specs/Command-Execution-Tracing.md` § "Several
/// copies of the shim"). The helper then reports the *session's* packaged shim
/// and not the artifact just built — which, measured against a packaged
/// `agent-harbor-cli` 0.6.17, reports an 8 KiB send buffer and makes both
/// cases here fail on a tree that is perfectly fine. The marker makes the
/// parent's propagation hooks strip their own libraries from this child
/// instead, which leaves the inserted artifact as the only copy.
const LEAVE_MARKER: &str = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION";

/// How large the helper's environment is made. The same 192 KiB
/// `ah-command-trace-client`'s own tests use, and about what a Nix
/// development shell has (187 KB measured).
const ENVIRONMENT_BYTES: usize = 192 * 1024;

/// How long the stalling recorder refuses to read. Nothing is compared
/// against this as a wall-clock budget — the assertion is that the helper
/// exited before the first read — so it only has to be longer than a
/// process start on a loaded host.
const RECORDER_STALL: Duration = Duration::from_secs(6);

/// How long the recorder waits for the shimmed process to connect before it
/// reports that nothing did.
const ACCEPT_LIMIT: Duration = Duration::from_secs(30);

/// Wall-clock bound for one case, after which the helper is killed and the
/// case fails. Generous: it is a hang detector, not a measurement.
const CASE_LIMIT: Duration = Duration::from_secs(60);

/// `const` mirror of `posix.rs`'s `RECORDER_FD_FLOOR`, which the shim
/// relocates its connection to (`ClientConfigBuilder::descriptor_floor`).
/// Only a hint for where the helper looks first; it scans the low
/// descriptors too, so a shim that stopped relocating is still found.
const RECORDER_FD_FLOOR: i32 = 1000;
/// The highest descriptor the helper scans for the recorder connection.
const FD_SCAN_CEILING: i32 = RECORDER_FD_FLOOR + 200;

/// Exit codes the helper reports a failed precondition with, so a failure
/// says whether the shim never connected or the observation itself broke.
const EXIT_NO_RECORDER_FD: i32 = 91;
const EXIT_BAD_ENV: i32 = 92;
const EXIT_SETUP_FAILED: i32 = 93;

#[ctor::ctor]
fn send_buffer_helper() {
    let Some(mode) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = helper::run(&mode.to_string_lossy());
    // SAFETY: ends the helper process. `exit` is one of the shim's hooked
    // libc calls, so this process's end is reported exactly as a real
    // program's would be — which, in the stalling case, is the write that
    // must not wait.
    unsafe { libc::exit(code) };
}

/// Runs inside the shimmed process, before libtest's `main`, like the top of
/// a C program's `main`.
mod helper {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    pub(super) fn run(mode: &str) -> i32 {
        let (Some(socket), Some(report)) = (
            std::env::var_os("AH_CMDTRACE_SOCKET"),
            std::env::var_os(REPORT_ENV),
        ) else {
            return EXIT_BAD_ENV;
        };
        match mode {
            // Observe the real socket, then leave.
            "sndbuf" => {
                // One traced call first: the shim opens its connection
                // lazily, on the first event it reports (`with_client`), so
                // without this there may be nothing to look at yet. stdout is
                // `/dev/null` for the helper, so the bytes go nowhere; the
                // `CommandChunk` they produce is what forces the connect.
                //
                // SAFETY: a one-byte write to the inherited stdout.
                unsafe {
                    libc::write(1, b"-".as_ptr() as *const libc::c_void, 1);
                }
                let Some(fd) = recorder_fd(Path::new(&socket)) else {
                    return EXIT_NO_RECORDER_FD;
                };
                let Some(observed) = send_buffer(fd) else {
                    return EXIT_SETUP_FAILED;
                };
                let Some(default) = default_send_buffer() else {
                    return EXIT_SETUP_FAILED;
                };
                let text = format!(
                    "fd={fd}\nsndbuf={observed}\ndefault_sndbuf={default}\n{}",
                    common_fields()
                );
                if std::fs::write(Path::new(&report), text).is_err() {
                    return EXIT_SETUP_FAILED;
                }
                0
            }
            // Nothing to observe: the point is when this process exits
            // relative to the recorder's first read. The `libc::exit` in the
            // constructor above sends the `CommandEnd` that opens the
            // connection and self-reports the full-environment
            // `CommandStart` before it.
            "exit" => {
                if std::fs::write(Path::new(&report), common_fields()).is_err() {
                    return EXIT_SETUP_FAILED;
                }
                0
            }
            _ => EXIT_BAD_ENV,
        }
    }

    /// What every mode reports: how large this process's environment is, and
    /// the injection variable it was started with — the latter so the case can
    /// refuse to draw a conclusion from a shim it did not insert.
    fn common_fields() -> String {
        let environment: usize = std::env::vars_os().map(|(k, v)| k.len() + v.len() + 1).sum();
        let preload = std::env::var(ah_safety_harness::preload_variable()).unwrap_or_default();
        format!("environment_bytes={environment}\npreload={preload}\n")
    }

    /// `SO_SNDBUF` on `fd`.
    fn send_buffer(fd: i32) -> Option<i32> {
        // SAFETY: getsockopt writes a c_int through `value`, whose length is
        // passed and returned in `len`.
        unsafe {
            let mut value: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            if libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                &mut value as *mut libc::c_int as *mut libc::c_void,
                &mut len,
            ) != 0
            {
                return None;
            }
            Some(value)
        }
    }

    /// What this kernel gives a unix stream socket nobody has sized: the
    /// baseline the shim's connection has to beat. Measured in the same
    /// process so no sysctl has to be read or guessed.
    fn default_send_buffer() -> Option<i32> {
        // SAFETY: creates and closes a socket this function owns. It is
        // never connected, and `SO_SNDBUF` is set at creation.
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
            if fd < 0 {
                return None;
            }
            let value = send_buffer(fd);
            libc::close(fd);
            value
        }
    }

    /// The descriptor connected to the recorder's socket, found by its peer
    /// address. `/proc/self/fd` is Linux-only, so this scans instead —
    /// starting at the floor the shim relocates to, which is where it is in
    /// practice.
    fn recorder_fd(socket: &Path) -> Option<i32> {
        (RECORDER_FD_FLOOR..=FD_SCAN_CEILING)
            .chain(3..RECORDER_FD_FLOOR)
            .find(|&fd| peer_path(fd).as_deref() == Some(socket))
    }

    fn peer_path(fd: i32) -> Option<PathBuf> {
        // SAFETY: getpeername into a zeroed sockaddr_un of the right size; a
        // descriptor that is not a connected socket fails cleanly.
        unsafe {
            let mut addr: libc::sockaddr_un = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
            if libc::getpeername(fd, &mut addr as *mut _ as *mut libc::sockaddr, &mut len) != 0
                || addr.sun_family != libc::AF_UNIX as libc::sa_family_t
            {
                return None;
            }
            // `c_char` is `i8` on some targets and `u8` on others (Linux
            // aarch64), where `c as u8` is an `unnecessary_cast` lint error;
            // `to_ne_bytes` gives the byte on both.
            let bytes: Vec<u8> = addr
                .sun_path
                .iter()
                .take_while(|&&c| c != 0)
                .map(|&c| c.to_ne_bytes()[0])
                .collect();
            Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
        }
    }
}

/// One case's unique log.
struct TestLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-command-trace-shim-trace-connection-send-buffer");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(file, "{}", text.as_ref());
    }

    /// What a failure prints instead of the trail itself, so a passing run
    /// leaves nothing in the console and a failing one is one `cat` away.
    fn reference(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.path.display())
    }
}

/// What the recorder thread reports back.
struct RecorderOutcome {
    /// When it first tried to read anything after the handshake.
    read_began: Instant,
    /// How many bytes followed the handshake.
    received: usize,
}

/// A recorder on `socket` that answers one handshake, waits `read_delay`
/// without reading, then reads until EOF.
///
/// The delay stands for a recorder busy elsewhere: the state a traced process
/// start must not have to wait out.
fn recorder_delaying(
    socket: &Path,
    read_delay: Duration,
) -> std::thread::JoinHandle<std::io::Result<RecorderOutcome>> {
    let listener = UnixListener::bind(socket).expect("bind the recorder socket");
    std::thread::spawn(move || {
        // Bounded, so a helper that never connected (no shim loaded, the
        // artifact missing) fails this case instead of wedging it in `accept`
        // until the runner's own timeout fires.
        let (mut stream, _) = accept_before(&listener, ACCEPT_LIMIT)?;
        let mut len = [0u8; 4];
        stream.read_exact(&mut len)?;
        let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
        stream.read_exact(&mut body)?;
        let ack = encode_ssz(&Response::Handshake(HandshakeResponse {
            success: true,
            error_message: None,
        }));
        stream.write_all(&(ack.len() as u32).to_le_bytes())?;
        stream.write_all(&ack)?;
        std::thread::sleep(read_delay);
        let read_began = Instant::now();
        let mut rest = Vec::new();
        // The helper is gone by now in the passing case, so this ends at
        // EOF; a read error is reported rather than hiding the byte count.
        let _ = stream.read_to_end(&mut rest);
        Ok(RecorderOutcome {
            read_began,
            received: rest.len(),
        })
    })
}

/// `listener.accept()` with a deadline. `TimedOut` when nothing connects,
/// which is the shape of "the shim never reached the recorder".
fn accept_before(
    listener: &UnixListener,
    limit: Duration,
) -> std::io::Result<(
    std::os::unix::net::UnixStream,
    std::os::unix::net::SocketAddr,
)> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + limit;
    loop {
        match listener.accept() {
            Ok((stream, addr)) => {
                listener.set_nonblocking(false)?;
                stream.set_nonblocking(false)?;
                return Ok((stream, addr));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("no shimmed process connected to the recorder within {limit:?}"),
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The framed size of a `CommandStart` carrying an `environment_bytes`
/// environment: the number the shim's send buffer has to hold if the message
/// is to leave in one write that does not wait.
fn full_environment_frame_bytes(environment_bytes: usize) -> usize {
    let entry = vec![b'v'; 1024];
    let start = CommandStart {
        command_id: 1,
        pid: 1,
        ppid: 1,
        cwd: b"/".to_vec(),
        executable: b"/bin/true".to_vec(),
        args: vec![b"true".to_vec()],
        env: vec![entry; environment_bytes / 1024],
        start_time_ns: 0,
    };
    std::mem::size_of::<u32>() + encode_ssz(&start).len()
}

/// What one case's helper did.
struct HelperOutcome {
    /// The artifact the case inserted, which the helper must have run with
    /// and nothing else.
    shim: PathBuf,
    exit_code: Option<i32>,
    exited_at: Instant,
    report: String,
    stderr: String,
}

/// A directory short enough for `sun_path`, holding the socket, the report
/// and the helper's stderr.
fn case_dir() -> tempfile::TempDir {
    let dir = tempfile::Builder::new().prefix("ahsndbuf").tempdir().expect("temp dir");
    let socket = dir.path().join("r.sock");
    // Strictly less than the limit: sun_path must hold the path AND its NUL
    // terminator, which is what the former len() + 1 <= LIMIT spelled.
    assert!(
        socket.as_os_str().len() < ah_safety_harness::veto::UNIX_SOCKET_PATH_LIMIT,
        "the recorder socket path is {} bytes, over what a unix socket allows: {}",
        socket.as_os_str().len(),
        socket.display()
    );
    dir
}

/// Run the helper in `mode` under the real shim, against a recorder on
/// `socket`, and wait for it.
fn run_helper(log: &TestLog, mode: &str, dir: &Path, socket: &Path) -> HelperOutcome {
    let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
    let report = dir.join(format!("{mode}.report"));
    let stderr_path = dir.join(format!("{mode}.stderr"));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("isolated home");
    log.line(format!("shim: {}", shim.display()));
    log.line(format!("socket: {}", socket.display()));
    log.line(format!(
        "{}={}",
        ah_safety_harness::preload_variable(),
        shim.display()
    ));

    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .env_clear()
        .env(HELPER_ENV, mode)
        .env(REPORT_ENV, &report)
        // The environment the shim self-reports has to be the size the issue
        // is about.
        .envs((0..PADDING_VARIABLES).map(|n| {
            (
                format!("{PADDING_ENV_PREFIX}{n}"),
                "v".repeat(ENVIRONMENT_BYTES / PADDING_VARIABLES),
            )
        }))
        .env("AH_CMDTRACE_SOCKET", socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env(ah_safety_harness::preload_variable(), &shim)
        // Keep any outer session's shim out of this child; see LEAVE_MARKER.
        .env(LEAVE_MARKER, "1")
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        .spawn()
        .expect("spawn the helper under the shim");

    let deadline = Instant::now() + CASE_LIMIT;
    let (exit_code, exited_at) = loop {
        if let Some(status) = child.try_wait().expect("wait for the helper") {
            break (status.code(), Instant::now());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            log.line(format!("the helper was killed after {CASE_LIMIT:?}"));
            break (None, Instant::now());
        }
        std::thread::sleep(Duration::from_millis(5));
    };

    let outcome = HelperOutcome {
        shim,
        exit_code,
        exited_at,
        report: std::fs::read_to_string(&report).unwrap_or_default(),
        stderr: String::from_utf8_lossy(&std::fs::read(&stderr_path).unwrap_or_default())
            .into_owned(),
    };
    log.line(format!("helper exit: {:?}", outcome.exit_code));
    log.line(format!("helper report:\n{}", outcome.report.trim_end()));
    log.line(format!("helper stderr:\n{}", outcome.stderr.trim_end()));
    outcome
}

/// A `key=value` line from the helper's report.
fn field(report: &str, key: &str) -> Option<i64> {
    report
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .and_then(|value| value.trim().parse().ok())
}

/// A `key=value` line from the helper's report, unparsed.
fn text_field(report: &str, key: &str) -> Option<String> {
    report
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .map(|value| value.trim().to_string())
}

fn assert_helper_succeeded(log: &TestLog, outcome: &HelperOutcome) {
    assert_eq!(
        outcome.exit_code,
        Some(0),
        "the helper failed ({EXIT_NO_RECORDER_FD}: the shim never connected to the recorder, \
         {EXIT_BAD_ENV}: the case's environment did not reach it, \
         {EXIT_SETUP_FAILED}: the observation itself failed)\n    stderr: {}\n    {}",
        outcome.stderr.trim(),
        log.reference()
    );
    // Everything below is a statement about the artifact this case inserted,
    // so a child carrying another copy as well is not a result at all.
    let preload = text_field(&outcome.report, "preload").unwrap_or_default();
    assert_eq!(
        preload,
        outcome.shim.display().to_string(),
        "the helper ran with {}={preload}, not with the one artifact this case inserted ({}): \
         another shim copy reached it and the copy election may have made that one active, so \
         what the helper observed is not this tree's shim (see LEAVE_MARKER)\n    {}",
        ah_safety_harness::preload_variable(),
        outcome.shim.display(),
        log.reference()
    );
}

/// The socket the shim opened to the recorder has a send buffer that holds a
/// full-environment `CommandStart`, and a larger one than this kernel gives a
/// socket nobody sized.
///
/// Read off the real socket with `getsockopt(SO_SNDBUF)` from inside the
/// shimmed process, so it covers the whole chain the client's own tests
/// cannot: `ClientConfig::builder`'s default, the shim's call sites, and
/// `ShimIO::set_send_buffer`.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn the_shims_recorder_connection_holds_a_full_environment_command_start() {
    let log = TestLog::create("sndbuf");
    let dir = case_dir();
    let socket = dir.path().join("r.sock");
    let recorder = recorder_delaying(&socket, Duration::ZERO);

    let outcome = run_helper(&log, "sndbuf", dir.path(), &socket);
    assert_helper_succeeded(&log, &outcome);

    let observed = field(&outcome.report, "sndbuf").unwrap_or_else(|| {
        panic!(
            "the helper reported no send buffer\n    {}",
            log.reference()
        )
    });
    let default = field(&outcome.report, "default_sndbuf").unwrap_or_else(|| {
        panic!(
            "the helper reported no default send buffer\n    {}",
            log.reference()
        )
    });
    let environment = field(&outcome.report, "environment_bytes").unwrap_or_default();
    let needed = full_environment_frame_bytes(ENVIRONMENT_BYTES) as i64;
    log.line(format!(
        "SO_SNDBUF on the shim's connection: {observed}; this kernel's default for an unsized \
         unix stream socket: {default}; a {ENVIRONMENT_BYTES}-byte-environment CommandStart \
         frame: {needed}; the helper's own environment: {environment} bytes"
    ));

    assert!(
        observed >= needed,
        "the shim's recorder connection has a {observed}-byte send buffer, which does not hold \
         the {needed}-byte frame of a CommandStart carrying a development shell's environment: \
         such a start becomes partial writes that each wait for the recorder (issue #701)\n    {}",
        log.reference()
    );
    assert!(
        observed > default,
        "the shim's recorder connection has the send buffer this kernel hands out by default \
         ({observed} bytes), so nothing asked for a larger one: the shim's connect path has \
         lost DEFAULT_SEND_BUFFER_BYTES (issue #701)\n    {}",
        log.reference()
    );

    let recorded = recorder
        .join()
        .expect("the recorder thread")
        .unwrap_or_else(|e| panic!("the recorder failed: {e}\n    {}", log.reference()));
    log.line(format!(
        "the recorder received {} bytes after the handshake",
        recorded.received
    ));
    assert!(
        recorded.received > 0,
        "the recorder got nothing after the handshake, so the helper's observation was not of a \
         connection in use\n    {}",
        log.reference()
    );
}

/// A shimmed process whose environment is a development shell's exits before
/// a stalled recorder reads its first byte.
///
/// No wall-clock threshold: the recorder answers the handshake, then reads
/// nothing for [`RECORDER_STALL`], and the helper must be gone before that
/// first read. A process blocked part-way through a `CommandStart` cannot be.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_full_environment_start_does_not_wait_for_a_stalled_recorder() {
    let log = TestLog::create("stalled-recorder");
    let dir = case_dir();
    let socket = dir.path().join("r.sock");
    let recorder = recorder_delaying(&socket, RECORDER_STALL);

    let outcome = run_helper(&log, "exit", dir.path(), &socket);
    assert_helper_succeeded(&log, &outcome);

    let recorded = recorder
        .join()
        .expect("the recorder thread")
        .unwrap_or_else(|e| panic!("the recorder failed: {e}\n    {}", log.reference()));
    let environment = field(&outcome.report, "environment_bytes").unwrap_or_default();
    log.line(format!(
        "the helper's environment was {environment} bytes; the recorder received {} bytes after \
         the handshake, starting {:?} after the helper exited (negative means it read first)",
        recorded.received,
        recorded.read_began.saturating_duration_since(outcome.exited_at)
    ));

    assert!(
        recorded.received >= ENVIRONMENT_BYTES,
        "the recorder received {} bytes after the handshake, less than the \
         {ENVIRONMENT_BYTES}-byte environment the helper's CommandStart had to carry, so this \
         case did not measure the send it is about\n    {}",
        recorded.received,
        log.reference()
    );
    assert!(
        outcome.exited_at < recorded.read_began,
        "the shimmed process was still running when the recorder — stalled {RECORDER_STALL:?} — \
         took its first byte, so its full-environment CommandStart waited for the recorder: the \
         connection is not getting a send buffer that holds the frame (issue #701)\n    {}",
        log.reference()
    );
}
