// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The relay against real processes: what a command run under
//! `ah-command-relay` sees and does is what it would without it — exit codes
//! and signal deaths, output content and order, input, terminals, the types
//! of its standard descriptors (but a regular file, which becomes a pipe) —
//! a harness's kills still kill it, and a takeover releases the waiting
//! parent with the block and exit 119 while the command keeps running, owned
//! by the recorder's side (the test plays the recorder, with the real
//! [`TakeoverServer`]).
//!
//! Every process is started in a session of its own, as the surveyed
//! harnesses start a command (Node.js `detached`, Codex's new session), and
//! adopted by an `ah-test-process-tree`, so whatever a test leaves running —
//! a kept command, a lingering keeper — is torn down however the test ends.
//!
//! @tag anti-halting
//! @tag agent-notification-channel
//! @tag integration

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_command_relay::{DetachedIo, Detachment, TakeoverServer};
use ah_command_trace_proto::command_relay::TAKEOVER_SOCKET_ENV;
use ah_test_process_tree::ProcessTree;

const RELAY: &str = env!("CARGO_BIN_EXE_ah-command-relay");

/// Per-test log file, named (with its size) in assertion messages.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-command-relay-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }

    /// Where the relays of this test log (`AH_COMMAND_RELAY_LOG`).
    fn relay_log(&self) -> PathBuf {
        self.path.with_extension("relay.log")
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let relay = std::fs::read_to_string(self.relay_log()).unwrap_or_default();
        write!(
            f,
            "log={} ({size} bytes)\n--- relay log ---\n{relay}",
            self.path.display()
        )
    }
}

/// The recorder's side: a takeover socket in a temporary directory.
struct Recorder {
    server: TakeoverServer,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Recorder {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("socket dir");
        let socket = dir.path().join("takeover.sock");
        let server = TakeoverServer::bind(&socket).expect("bind the takeover socket");
        Self {
            server,
            socket,
            _dir: dir,
        }
    }

    /// The relayed command that starts registering next (the first pid not in
    /// `before`).
    fn wait_for_command(&self, before: &[u32], log: &TestLog) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(pid) =
                self.server.registered().into_iter().find(|pid| !before.contains(pid))
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no relayed command registered: {log}");
    }
}

/// `program argv…` run under the relay (`socket`: the recorder's takeover
/// socket; without one the relay runs the command in its own place).
fn relayed(socket: Option<&Path>, program: &str, argv: &[&str], log: &TestLog) -> Command {
    let mut command = Command::new(RELAY);
    command.args(["--exec", program, "--"]).args(argv);
    command.env_remove(TAKEOVER_SOCKET_ENV);
    // A test run from a Claude Code Bash-tool shell inherits its tag; each
    // test sets the agent it plays itself.
    command.env_remove("AI_AGENT");
    if let Some(socket) = socket {
        command.env(TAKEOVER_SOCKET_ENV, socket);
    }
    command.env("AH_COMMAND_RELAY_LOG", log.relay_log());
    command
}

/// Spawn `command` the way the surveyed harnesses spawn a command (Node.js
/// `detached`, Codex's new session): in a session of its own, which it leads
/// (so it is also its process group's leader). Adopted by `tree`.
fn spawn_detached(tree: &mut ProcessTree, command: &mut Command) -> std::process::Child {
    command.env(tree.marker(), "relay");
    // SAFETY: setsid in the forked child before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().expect("spawn a detached process");
    tree.adopt(child.id());
    child
}

/// [`spawn_detached`] to completion, its output collected (standard input
/// from `/dev/null`).
fn output_detached(tree: &mut ProcessTree, command: &mut Command) -> std::process::Output {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    spawn_detached(tree, command)
        .reliable_wait_with_output()
        .expect("wait for the output")
}

/// The first `name` on `PATH` outside the system directories: the development
/// shell's build, so the probe is the same program for every run.
fn tool_from_path(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| {
            candidate.is_file()
                && !["/bin", "/usr/bin", "/sbin", "/usr/sbin", "/System"]
                    .iter()
                    .any(|system| candidate.starts_with(system))
        })
        .unwrap_or_else(|| {
            panic!("no {name} outside the system directories is on PATH; run inside the development shell")
        })
}

/// `program argv…` run directly (`argv[0]` kept).
fn direct(program: &str, argv: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.arg0(argv[0]).args(&argv[1..]).env_remove("AI_AGENT");
    command
}

/// Whether `pid` is gone (or a zombie).
///
/// Read from the process table directly, never through a `ps` subprocess: a
/// `ps` that cannot be run is no evidence of death, and on NixOS there is no
/// `/bin/ps` to run (`ah_test_process_tree::state`).
fn gone(pid: u32) -> bool {
    ah_test_process_tree::pid_terminated(pid)
}

fn poll_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done()
}

/// Wait at most `timeout` for `child`'s exit.
fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A pipe, both ends close-on-exec as a harness makes them: `(read, write)`.
///
/// Close-on-exec from creation where the platform can (`pipe2`): the tests
/// run in parallel threads that spawn relays, and a pipe marked in a second
/// step leaks into a relay another test forks in between, which then holds
/// it open (no end-of-file where this test waits for one).
fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: room for two descriptors.
    unsafe {
        assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
    }
    // macOS has no `pipe2`.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    // SAFETY: room for two descriptors; then marking them close-on-exec.
    unsafe {
        assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    // SAFETY: freshly created, owned here.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

/// Everything readable from `fd` until end-of-file.
fn read_all(fd: OwnedFd) -> Vec<u8> {
    let mut file = File::from(fd);
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    bytes
}

/// What [`Recorder::wait_for_command`]'s caller hands `take_over` when the
/// test keeps the command's I/O itself.
fn keep_io(
    block: &str,
) -> impl FnOnce(Detachment) -> Result<(Detachment, String, i32), String> + '_ {
    move |detachment| Ok((detachment, block.to_owned(), 119))
}

/// The process group of `pid`.
fn process_group(pid: u32) -> libc::pid_t {
    // SAFETY: getpgid only queries.
    unsafe { libc::getpgid(pid as libc::pid_t) }
}

/// The session of `pid`.
fn session(pid: u32) -> libc::pid_t {
    // SAFETY: getsid only queries.
    unsafe { libc::getsid(pid as libc::pid_t) }
}

/// A relayed command's exit code or death by signal is the command's own:
/// the relay exits with the same code, or dies by the same signal, as the
/// shell run without it.
#[test]
fn test_relay_mirrors_exit_codes_and_signal_deaths() {
    let mut log = TestLog::new("relay_mirrors_exit_codes");
    let mut tree = ProcessTree::new("relay_exit_codes");
    let recorder = Recorder::new();
    let describe = |status: ExitStatus| (status.code(), status.signal());
    for script in [
        "exit 0",
        "exit 3",
        "exit 255",
        "kill -TERM $$",
        "kill -INT $$",
        "kill -HUP $$",
        "kill -USR1 $$",
        "kill -KILL $$",
    ] {
        let argv = ["sh", "-c", script];
        let expected = output_detached(&mut tree, &mut direct("/bin/sh", &argv)).status;
        let actual = output_detached(
            &mut tree,
            &mut relayed(Some(&recorder.socket), "/bin/sh", &argv, &log),
        )
        .status;
        log.line(format!("{script}: direct {expected:?}, relayed {actual:?}"));
        assert_eq!(
            describe(actual),
            describe(expected),
            "{script}: the relay ends as the command does: {log}"
        );
    }
    let relay_log = std::fs::read_to_string(log.relay_log()).unwrap_or_default();
    assert_eq!(
        relay_log.matches("\"event\":\"interpose\"").count(),
        8,
        "every command was interposed on, not run in place: {log}"
    );
}

/// What a relayed command reads and writes, and the descriptors it is given,
/// are what it would have without the relay: separate outputs keep their
/// content, a shared output keeps its interleaving, input reaches it whole,
/// pipes stay pipes, sockets stay sockets and `/dev/null` stays a device. A
/// regular file becomes a pipe (the documented residual: a command kept after
/// a takeover must never write into the agent's file again).
#[test]
fn test_relay_is_transparent_for_streams_and_descriptor_types() {
    let mut log = TestLog::new("relay_streams");
    let mut tree = ProcessTree::new("relay_streams");
    let recorder = Recorder::new();
    let socket = Some(recorder.socket.as_path());

    // Separate outputs: content per stream.
    let argv = [
        "sh",
        "-c",
        "printf 'out1\\n'; printf 'err1\\n' >&2; printf 'out2'",
    ];
    let expected = output_detached(&mut tree, &mut direct("/bin/sh", &argv));
    let actual = output_detached(&mut tree, &mut relayed(socket, "/bin/sh", &argv, &log));
    assert_eq!(actual.stdout, expected.stdout, "{log}");
    assert_eq!(actual.stderr, expected.stderr, "{log}");
    assert_eq!(actual.stdout, b"out1\nout2");

    // One object for both outputs (`2>&1`, Claude Code's output file): the
    // command's own interleaving.
    let interleaved = "i=0; while [ $i -lt 200 ]; do echo out$i; echo err$i >&2; i=$((i+1)); done";
    let shared = |command: &mut Command, tree: &mut ProcessTree| {
        let (read, write) = pipe();
        let write2 = write.try_clone().expect("dup");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(write))
            .stderr(Stdio::from(write2));
        let mut child = spawn_detached(tree, command);
        // The command's copies of the pipe's write end go with its stdio.
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let _ = child.wait();
        read_all(read)
    };
    let argv = ["sh", "-c", interleaved];
    let expected = shared(&mut direct("/bin/sh", &argv), &mut tree);
    let actual = shared(&mut relayed(socket, "/bin/sh", &argv, &log), &mut tree);
    assert_eq!(
        String::from_utf8_lossy(&actual),
        String::from_utf8_lossy(&expected),
        "a shared output keeps the command's order: {log}"
    );

    // Input: a megabyte through `cat`, end-of-file included.
    let input: Vec<u8> = (0..1_048_576u32).map(|i| (i % 251) as u8).collect();
    let cat = |command: &mut Command, tree: &mut ProcessTree| {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = spawn_detached(tree, command);
        let mut stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let reader = std::thread::spawn(move || read_all(stdout.into()));
        let feed = input.clone();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&feed);
        });
        let _ = writer.join();
        let output = reader.join().expect("reader");
        let status = child.wait().expect("wait");
        (output, status.code())
    };
    let (output, code) = cat(
        &mut relayed(socket, "/bin/sh", &["sh", "-c", "cat"], &log),
        &mut tree,
    );
    assert_eq!(code, Some(0), "{log}");
    assert!(
        output == input,
        "cat through the relay returned {} of {} bytes: {log}",
        output.len(),
        input.len()
    );

    // Descriptor types, as the command sees them.
    // Reports on descriptor 3, leaving 0, 1 and 2 as the command got them.
    let probe = "perl -e 'open(my $report, \">&=\", 3) or die; for my $fd (0..2) { \
                 open(my $h, \"<&=\", $fd) or do { print $report \"closed \"; next }; \
                 print $report (-t $h ? \"tty \" : -S $h ? \"socket \" : -p $h ? \"fifo \" \
                 : -f $h ? \"file \" : -c $h ? \"device \" : \"other \") } print $report \"\\n\"'";
    let types = |command: &mut Command, tree: &mut ProcessTree, setup: &dyn Fn(&mut Command)| {
        let (read, write) = pipe();
        setup(command);
        // The probe reports on fd 3 (inherited as is through the relay).
        let report = write.as_raw_fd();
        // SAFETY: making the report pipe's write end inheritable in the child.
        unsafe {
            command.pre_exec(move || {
                libc::dup2(report, 3);
                Ok(())
            });
        }
        let mut child = spawn_detached(tree, command);
        drop(write);
        let _ = child.wait();
        String::from_utf8_lossy(&read_all(read)).trim().to_owned()
    };
    let argv = ["sh", "-c", probe];
    let sockets = |command: &mut Command| {
        let (a, _b) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let (c, _d) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(OwnedFd::from(a)))
            .stderr(Stdio::from(OwnedFd::from(c)));
    };
    let pipes = |command: &mut Command| {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    };
    for (name, setup) in [
        ("sockets", &sockets as &dyn Fn(&mut Command)),
        ("pipes", &pipes),
    ] {
        let expected = types(&mut direct("/bin/sh", &argv), &mut tree, setup);
        let actual = types(
            &mut relayed(socket, "/bin/sh", &argv, &log),
            &mut tree,
            setup,
        );
        log.line(format!("{name}: direct {expected:?}, relayed {actual:?}"));
        assert_eq!(actual, expected, "{name}: {log}");
    }
    let file = tempfile::NamedTempFile::new().expect("output file");
    let to_file = |command: &mut Command| {
        let out = file.reopen().expect("reopen");
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::from(out.try_clone().expect("dup")))
            .stderr(Stdio::from(out));
    };
    let expected = types(&mut direct("/bin/sh", &argv), &mut tree, &to_file);
    let actual = types(
        &mut relayed(socket, "/bin/sh", &argv, &log),
        &mut tree,
        &to_file,
    );
    log.line(format!("file: direct {expected:?}, relayed {actual:?}"));
    assert_eq!(expected, "fifo file file", "{log}");
    assert_eq!(
        actual, "fifo fifo fifo",
        "a regular file becomes a pipe: {log}"
    );
}

/// Open a pseudo-terminal pair `(master, slave)`, both close-on-exec from
/// creation where the platform can (see [`pipe`]).
fn open_pty() -> (OwnedFd, OwnedFd) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    // macOS's `posix_openpt` is documented for O_RDWR and O_NOCTTY only.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = libc::O_RDWR | libc::O_NOCTTY;
    // SAFETY: the POSIX pseudo-terminal calls on fresh descriptors.
    unsafe {
        let master = libc::posix_openpt(flags);
        assert!(master >= 0, "posix_openpt");
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
        assert_eq!(libc::grantpt(master), 0);
        assert_eq!(libc::unlockpt(master), 0);
        let name = libc::ptsname(master);
        assert!(!name.is_null());
        let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(slave >= 0);
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    }
}

/// Spawn `command` on a pseudo-terminal of its own as node-pty and Codex do:
/// a new session whose controlling terminal is the slave, on all three
/// standard descriptors. Adopted by `tree`.
fn spawn_on_terminal(
    command: &mut Command,
    tree: &mut ProcessTree,
    slave: &OwnedFd,
) -> std::process::Child {
    let slave = slave.as_raw_fd();
    command.env(tree.marker(), "relay_terminal");
    // SAFETY: async-signal-safe calls in the forked child before exec.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(slave, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            for target in 0..3 {
                libc::dup2(slave, target);
            }
            Ok(())
        });
    }
    let child = command.spawn().expect("spawn on the terminal");
    tree.adopt(child.id());
    child
}

/// Read from a terminal master until `done` says so or `timeout` passes.
fn read_master_until(master: &OwnedFd, timeout: Duration, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    while Instant::now() < deadline && !done(&seen) {
        let mut pollfd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut pollfd, 1, 50) } <= 0 {
            continue;
        }
        let mut buffer = [0u8; 4096];
        // SAFETY: reading into a stack buffer.
        let read =
            unsafe { libc::read(master.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            break;
        }
        seen.extend_from_slice(&buffer[..read as usize]);
    }
    seen
}

/// A command run on its own terminal (node-pty, Codex `tty: true`) sees a
/// terminal of the same size and settings through the relay, and the agent
/// sees the same bytes: one echo of what it types (the agent's terminal is
/// made raw while the command's does the echoing), the command's output with
/// the terminal's newline translation once.
#[test]
fn test_relay_is_transparent_on_a_terminal() {
    let mut log = TestLog::new("relay_terminal");
    let mut tree = ProcessTree::new("relay_terminal");
    let recorder = Recorder::new();
    let script = "[ -t 0 ] && [ -t 1 ] && [ -t 2 ] && echo on-a-terminal; stty size; \
                  IFS= read -r line; echo \"got:$line\"; exit 4";
    let argv = ["sh", "-c", script];
    let run = |command: &mut Command, tree: &mut ProcessTree, log: &mut TestLog| {
        let (master, slave) = open_pty();
        let size = libc::winsize {
            ws_row: 33,
            ws_col: 101,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: setting the size of an open terminal.
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
        let mut child = spawn_on_terminal(command, tree, &slave);
        drop(slave);
        let before = read_master_until(&master, Duration::from_secs(10), |seen| {
            String::from_utf8_lossy(seen).contains("33 101")
        });
        // SAFETY: typing a line into the terminal.
        unsafe { libc::write(master.as_raw_fd(), b"hello\r".as_ptr().cast(), 6) };
        let after = read_master_until(&master, Duration::from_secs(10), |seen| {
            String::from_utf8_lossy(seen).contains("got:hello")
        });
        let status = wait_with_timeout(&mut child, Duration::from_secs(10));
        let mut seen = before;
        seen.extend(after);
        // The tail of the output, after the exit.
        seen.extend(read_master_until(
            &master,
            Duration::from_millis(300),
            |_| false,
        ));
        log.line(format!(
            "terminal output: {:?} status {status:?}",
            String::from_utf8_lossy(&seen)
        ));
        (
            String::from_utf8_lossy(&seen).into_owned(),
            status.and_then(|status| status.code()),
        )
    };
    let expected = run(&mut direct("/bin/sh", &argv), &mut tree, &mut log);
    let actual = run(
        &mut relayed(Some(&recorder.socket), "/bin/sh", &argv, &log),
        &mut tree,
        &mut log,
    );
    assert_eq!(expected.1, Some(4), "{log}");
    assert_eq!(
        actual, expected,
        "the agent sees the same terminal session: {log}"
    );
    assert_eq!(
        actual.0.matches("hello").count(),
        2,
        "one echo of the typed line, and the command's answer: {log}"
    );
}

/// Runs `/bin/sh -c 'echo $$ > pidfile; exec sleep 1000'` under the relay as
/// a root of `tree` (its own process group, like a harness's detached spawn)
/// and returns the relay and the command's pid.
fn sleeper(recorder: &Recorder, tree: &mut ProcessTree, dir: &Path, log: &TestLog) -> (u32, u32) {
    let pidfile = dir.join(format!("pid-{}", Instant::now().elapsed().as_nanos()));
    let script = format!("echo $$ > '{}'; exec sleep 1000", pidfile.display());
    let before = recorder.server.registered();
    let mut command = relayed(
        Some(&recorder.socket),
        "/bin/sh",
        &["sh", "-c", &script],
        log,
    );
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let relay = spawn_detached(tree, &mut command).id();
    let command = recorder.wait_for_command(&before, log);
    assert!(
        poll_until(Duration::from_secs(5), || pidfile.exists()),
        "{log}"
    );
    (relay, command)
}

/// The kills harnesses use still kill a relayed command: a `SIGKILL` of the
/// harness's process group (Codex after every call; the relay and its keeper
/// die, the recorder kills the command), a `SIGKILL` of the relay alone
/// (Goose's timeout: the keeper kills the command), and a group `SIGTERM`
/// (opencode's and Gemini CLI's timeouts: forwarded, the relay dies by the
/// same signal).
#[test]
fn test_harness_kills_still_kill_a_relayed_command() {
    let mut log = TestLog::new("relay_harness_kills");
    let mut tree = ProcessTree::new("relay_harness_kills");
    let recorder = Recorder::new();
    let dir = tempfile::tempdir().expect("dir");

    // Codex: SIGKILL to the group.
    let (relay, command) = sleeper(&recorder, &mut tree, dir.path(), &log);
    assert_ne!(process_group(command), process_group(relay), "{log}");
    // SAFETY: SIGKILL to the relay's process group (a root of the tree).
    unsafe { libc::kill(-(relay as libc::pid_t), libc::SIGKILL) };
    let killed = poll_until(Duration::from_secs(10), || gone(command));
    log.line(format!("group SIGKILL: command {command} gone {killed}"));
    assert!(
        killed,
        "a group SIGKILL of the relay kills the command too: {log}"
    );

    // Goose: SIGKILL to the relay alone.
    let (relay, command) = sleeper(&recorder, &mut tree, dir.path(), &log);
    // SAFETY: SIGKILL to the relay process.
    unsafe { libc::kill(relay as libc::pid_t, libc::SIGKILL) };
    let killed = poll_until(Duration::from_secs(10), || gone(command));
    log.line(format!("relay SIGKILL: command {command} gone {killed}"));
    assert!(
        killed,
        "a SIGKILL of the relay alone kills the command: {log}"
    );

    // opencode / Gemini CLI: SIGTERM to the group, forwarded.
    let pidfile = dir.path().join("term");
    let script = format!("echo $$ > '{}'; exec sleep 1000", pidfile.display());
    let before = recorder.server.registered();
    let mut command = relayed(
        Some(&recorder.socket),
        "/bin/sh",
        &["sh", "-c", &script],
        &log,
    );
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = spawn_detached(&mut tree, &mut command);
    let relay = child.id();
    let command_pid = recorder.wait_for_command(&before, &log);
    assert!(
        poll_until(Duration::from_secs(5), || pidfile.exists()),
        "{log}"
    );
    // SAFETY: SIGTERM to the relay's process group.
    unsafe { libc::kill(-(relay as libc::pid_t), libc::SIGTERM) };
    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    log.line(format!("group SIGTERM: relay {status:?}"));
    assert_eq!(
        status.and_then(|status| status.signal()),
        Some(libc::SIGTERM),
        "the relay dies by the signal that killed the command: {log}"
    );
    assert!(
        poll_until(Duration::from_secs(5), || gone(command_pid)),
        "{log}"
    );
}

/// Waits for `prompt` on a descriptor the test reads (`fd`), at most 10 s.
fn read_until(fd: &OwnedFd, prompt: &str) -> String {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !String::from_utf8_lossy(&seen).contains(prompt) {
        let mut pollfd = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut pollfd, 1, 50) } <= 0 {
            continue;
        }
        let mut buffer = [0u8; 4096];
        // SAFETY: reading into a stack buffer.
        let read = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            if read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
            {
                continue;
            }
            break;
        }
        seen.extend_from_slice(&buffer[..read as usize]);
    }
    String::from_utf8_lossy(&seen).into_owned()
}

/// The core of the takeover, Claude Code's Bash-tool shape (standard output
/// and error to one regular file, standard input a pipe): the parent waiting
/// on the relay is released with exit 119 and the block after the command's
/// own output (on a new line), the command keeps running in a session of its
/// own, and the recorder's side holds its I/O — what it types reaches the
/// command, what the command answers reaches it, never the agent's file.
#[test]
fn test_a_takeover_releases_the_waiting_parent_with_the_block() {
    let mut log = TestLog::new("relay_takeover");
    let mut tree = ProcessTree::new("relay_takeover");
    let recorder = Recorder::new();
    let output = tempfile::NamedTempFile::new().expect("output file");
    let file = output.reopen().expect("reopen");
    let script = "printf 'Proceed? [y/N] '; IFS= read -r answer; echo \"answered $answer\"; \
                  exec sleep 1000";
    let before = recorder.server.registered();
    let mut command = relayed(
        Some(&recorder.socket),
        "/bin/sh",
        &["sh", "-c", script],
        &log,
    );
    command
        .env("AI_AGENT", "claude-code_2-1-272_agent")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(file.try_clone().expect("dup")))
        .stderr(Stdio::from(file));
    let mut child = spawn_detached(&mut tree, &mut command);
    let relay = child.id();
    let _agent_stdin = child.stdin.take();
    let command_pid = recorder.wait_for_command(&before, &log);
    assert!(
        poll_until(Duration::from_secs(5), || {
            std::fs::read_to_string(output.path()).unwrap_or_default().contains("Proceed?")
        }),
        "{log}"
    );

    let block = "[AH-ANTI-HALT] Command detached - still running, not a failure\nExit code: 119 (detached - still running, not a failure; do not re-run)\n";
    let detachment = recorder
        .server
        .take_over(command_pid, keep_io(block))
        .unwrap_or_else(|error| panic!("the takeover completes: {error}: {log}"));
    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    log.line(format!("relay {relay} after the takeover: {status:?}"));
    assert_eq!(
        status.and_then(|status| status.code()),
        Some(119),
        "the waiting parent is released with exit 119, a normal exit: {log}"
    );
    let text = std::fs::read_to_string(output.path()).unwrap_or_default();
    log.line(format!("agent's output file: {text:?}"));
    assert_eq!(
        text,
        format!("Proceed? [y/N] \n{block}"),
        "the block follows the command's output, on a line of its own: {log}"
    );
    assert!(!gone(command_pid), "the command keeps running: {log}");
    assert_eq!(
        session(command_pid),
        command_pid as libc::pid_t,
        "in a session of its own: {log}"
    );
    assert_ne!(process_group(command_pid), relay as libc::pid_t, "{log}");
    assert_eq!(detachment.command_pid, command_pid);
    assert!(
        matches!(
            detachment.io,
            DetachedIo::Pipes {
                stdin: true,
                outputs: 1
            }
        ),
        "{:?}",
        detachment.io
    );
    assert_eq!(detachment.tail, b"Proceed? [y/N] ", "{log}");

    // The recorder's side drives the command.
    let mut fds = detachment.fds.into_iter();
    let stdin = fds.next().expect("stdin");
    let stdout = fds.next().expect("stdout");
    // SAFETY: writing a line to the command's standard input.
    assert_eq!(
        unsafe { libc::write(stdin.as_raw_fd(), b"y\n".as_ptr().cast(), 2) },
        2
    );
    let answer = read_until(&stdout, "answered y");
    log.line(format!(
        "after the takeover the command answered {answer:?}"
    ));
    assert!(answer.contains("answered y"), "{log}");
    assert_eq!(
        std::fs::read_to_string(output.path()).unwrap_or_default(),
        text,
        "nothing reaches the agent's file after the block: {log}"
    );
    assert!(
        matches!(
            recorder.server.take_over(command_pid, keep_io(block)),
            Err(ah_command_relay::TakeoverRefused::Refused(_)
                | ah_command_relay::TakeoverRefused::NotRegistered(_))
        ),
        "a command taken over is not taken over twice: {log}"
    );
    // SAFETY: ending the kept command's group (the recorder's session end).
    unsafe { libc::kill(-(command_pid as libc::pid_t), libc::SIGKILL) };
    assert!(
        poll_until(Duration::from_secs(5), || gone(command_pid)),
        "{log}"
    );
}

/// A takeover on a terminal (Codex `tty: true`, Gemini CLI's node-pty path):
/// the agent's terminal gets the block and is handed back with its own
/// settings, the relay exits 119, and the recorder's side gets the command's
/// own terminal, whose line discipline still turns Ctrl-C into `SIGINT`.
#[test]
fn test_a_takeover_on_a_terminal_hands_over_the_command_s_terminal() {
    let mut log = TestLog::new("relay_terminal_takeover");
    let mut tree = ProcessTree::new("relay_terminal_takeover");
    let recorder = Recorder::new();
    let (master, slave) = open_pty();
    // SAFETY: reading the agent's terminal settings.
    let original = unsafe {
        let mut settings: libc::termios = std::mem::zeroed();
        libc::tcgetattr(slave.as_raw_fd(), &mut settings);
        settings
    };
    let before = recorder.server.registered();
    let script = "printf 'password: '; IFS= read -r secret; echo \"never $secret\"";
    let mut child = spawn_on_terminal(
        &mut relayed(
            Some(&recorder.socket),
            "/bin/sh",
            &["sh", "-c", script],
            &log,
        ),
        &mut tree,
        &slave,
    );
    let command_pid = recorder.wait_for_command(&before, &log);
    let prompt = read_master_until(&master, Duration::from_secs(10), |seen| {
        String::from_utf8_lossy(seen).contains("password: ")
    });
    log.line(format!("before: {:?}", String::from_utf8_lossy(&prompt)));
    let detachment = recorder
        .server
        .take_over(command_pid, keep_io("BLOCK\n"))
        .unwrap_or_else(|error| panic!("the takeover completes: {error}: {log}"));
    let after = read_master_until(&master, Duration::from_secs(5), |seen| {
        String::from_utf8_lossy(seen).contains("BLOCK\r\n")
    });
    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    if status.is_none() {
        let ps = Command::new(ah_test_process_tree::ps_program())
            .args([
                "-o",
                "pid,ppid,pgid,stat,wchan,command",
                "-g",
                &child.id().to_string(),
            ])
            .reliable_output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        log.line(format!("the relay did not exit: {ps}"));
    }
    log.line(format!(
        "relay {status:?}; agent's terminal after: {:?}",
        String::from_utf8_lossy(&after)
    ));
    assert_eq!(status.and_then(|status| status.code()), Some(119), "{log}");
    assert!(
        String::from_utf8_lossy(&after).contains("\r\nBLOCK\r\n"),
        "the block, on a new line, with the agent's terminal settings back: {log}"
    );
    // SAFETY: reading the agent's terminal settings again (through the
    // master: the relay's exit, as its session's leader, revoked the slave
    // descriptors of its session).
    let restored = unsafe {
        let mut settings: libc::termios = std::mem::zeroed();
        assert_eq!(
            libc::tcgetattr(master.as_raw_fd(), &mut settings),
            0,
            "{log}"
        );
        settings
    };
    assert_eq!(
        (restored.c_lflag, restored.c_oflag, restored.c_iflag),
        (original.c_lflag, original.c_oflag, original.c_iflag),
        "the agent's terminal is handed back as the agent set it: {log}"
    );
    assert!(
        matches!(detachment.io, DetachedIo::Terminal { .. }),
        "{log}"
    );
    assert!(!gone(command_pid), "{log}");
    let terminal = detachment.fds.into_iter().next().expect("master");
    // Ctrl-C on the command's own terminal.
    // SAFETY: typing Ctrl-C into the command's terminal.
    let typed = unsafe { libc::write(terminal.as_raw_fd(), b"\x03".as_ptr().cast(), 1) };
    // The terminal is read as the session's terminal reader reads it: an
    // exiting process waits for its terminal's output (the `^C` echo) to be
    // taken.
    let echoed = read_master_until(&terminal, Duration::from_secs(5), |_| gone(command_pid));
    log.line(format!(
        "the command's terminal after Ctrl-C: {:?}",
        String::from_utf8_lossy(&echoed)
    ));
    let interrupted = poll_until(Duration::from_secs(5), || gone(command_pid));
    if !interrupted {
        let ps = Command::new(ah_test_process_tree::ps_program())
            .args([
                "-o",
                "pid,ppid,pgid,sess,tpgid,stat,tty,wchan,command",
                "-p",
                &command_pid.to_string(),
            ])
            .reliable_output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        log.line(format!("typed {typed}; the command after Ctrl-C: {ps}"));
    }
    assert!(
        interrupted,
        "Ctrl-C on the handed-over terminal interrupts the command: {log}"
    );
}

/// A takeover that cannot be prepared changes nothing: the keeper resumes
/// relaying, the command's output and exit reach the agent as if nothing had
/// happened. A takeover of a command that already ended is refused.
#[test]
fn test_a_failed_takeover_leaves_the_command_relayed() {
    let mut log = TestLog::new("relay_failed_takeover");
    let mut tree = ProcessTree::new("relay_failed_takeover");
    let recorder = Recorder::new();
    let script = "printf 'name? '; IFS= read -r name; echo \"hello $name\"; exit 7";
    let before = recorder.server.registered();
    let mut command = relayed(
        Some(&recorder.socket),
        "/bin/sh",
        &["sh", "-c", script],
        &log,
    );
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = spawn_detached(&mut tree, &mut command);
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout: OwnedFd = child.stdout.take().expect("stdout").into();
    let command_pid = recorder.wait_for_command(&before, &log);
    let prompt = read_until(&stdout, "name? ");
    assert!(prompt.contains("name? "), "{log}");

    let refused = recorder.server.take_over::<()>(command_pid, |_| {
        Err("the session's terminal could not be built".into())
    });
    log.line(format!("prepare failure: {refused:?}"));
    assert!(
        matches!(refused, Err(ah_command_relay::TakeoverRefused::Prepare(_))),
        "{log}"
    );
    stdin.write_all(b"world\n").expect("answer");
    drop(stdin);
    let rest = read_all(stdout);
    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    log.line(format!(
        "after: {:?} {status:?}",
        String::from_utf8_lossy(&rest)
    ));
    assert_eq!(String::from_utf8_lossy(&rest), "hello world\n", "{log}");
    assert_eq!(status.and_then(|status| status.code()), Some(7), "{log}");
    let ended = recorder.server.take_over(command_pid, keep_io("x"));
    log.line(format!("taking an ended command over: {ended:?}"));
    assert!(
        ended.is_err(),
        "a command that ended cannot be taken over: {log}"
    );
}

/// A command the relay runs in its own place carries a marker, so a process
/// listing can tell it from any other process once its argv no longer names the
/// relay; a command the relay takes over does not (it runs below the relay,
/// which the listing already recognises by its argv).
#[test]
fn test_a_command_run_in_place_carries_the_in_place_marker() {
    let log = TestLog::new("relay_in_place_marker");
    let mut tree = ProcessTree::new("relay_in_place_marker");
    let recorder = Recorder::new();
    let say = |command: &mut Command, tree: &mut ProcessTree| -> String {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = spawn_detached(tree, command);
        let stdout: OwnedFd = child.stdout.take().expect("stdout").into();
        let _ = child.wait();
        String::from_utf8_lossy(&read_all(stdout)).trim().to_string()
    };
    let argv = [
        "sh",
        "-c",
        "printf %s \"${AH_COMMAND_RELAY_IN_PLACE-unset}\"",
    ];
    assert_eq!(
        say(&mut relayed(None, "/bin/sh", &argv, &log), &mut tree),
        "1",
        "no takeover socket: in place, marked: {log}"
    );
    let mut interposed = relayed(Some(&recorder.socket), "/bin/sh", &argv, &log);
    interposed.env("AI_AGENT", "claude-code_2-1-272_harness");
    assert_eq!(
        say(&mut interposed, &mut tree),
        "unset",
        "a command the relay took over is not marked: {log}"
    );
}

/// The relay runs a command it cannot take over in its own place (the same
/// process, nothing between the agent and the command): no takeover socket;
/// a Claude Code tool shell whose output is not the Bash tool's file (the
/// `Monitor` tool reads its command through pipes); a terminal the command
/// does not own.
#[test]
fn test_a_command_that_cannot_be_taken_over_runs_in_place() {
    let mut log = TestLog::new("relay_in_place");
    let mut tree = ProcessTree::new("relay_in_place");
    let recorder = Recorder::new();
    let pid_of_shell = |command: &mut Command, tree: &mut ProcessTree| {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = spawn_detached(tree, command);
        let relay = child.id();
        let stdout: OwnedFd = child.stdout.take().expect("stdout").into();
        let _ = child.wait();
        let shell: u32 = String::from_utf8_lossy(&read_all(stdout)).trim().parse().unwrap_or(0);
        (relay, shell)
    };
    let argv = ["sh", "-c", "echo $$"];
    let (relay, shell) = pid_of_shell(&mut relayed(None, "/bin/sh", &argv, &log), &mut tree);
    assert_eq!(shell, relay, "no takeover socket: in place: {log}");

    let mut monitor_tool = relayed(Some(&recorder.socket), "/bin/sh", &argv, &log);
    monitor_tool.env("AI_AGENT", "claude-code_2-1-272_agent");
    let (relay, shell) = pid_of_shell(&mut monitor_tool, &mut tree);
    assert_eq!(
        shell, relay,
        "a Claude Code command on pipes (Monitor tool): in place: {log}"
    );

    let mut other = relayed(Some(&recorder.socket), "/bin/sh", &argv, &log);
    other.env("AI_AGENT", "claude-code_2-1-272_harness");
    let (relay, shell) = pid_of_shell(&mut other, &mut tree);
    assert_ne!(
        shell, relay,
        "any other command on pipes is interposed on: {log}"
    );

    // A terminal that is not the command's own: the test's tree roots lead
    // a group in the test's session, so a pseudo-terminal handed to one as
    // its standard streams is not its controlling terminal.
    let (_master, slave) = open_pty();
    let mut command = relayed(Some(&recorder.socket), "/bin/sh", &argv, &log);
    let (read, write) = pipe();
    command
        .stdin(Stdio::from(slave.try_clone().expect("dup")))
        .stdout(Stdio::from(write))
        .stderr(Stdio::from(slave));
    let mut child = spawn_detached(&mut tree, &mut command);
    drop(command);
    let relay = child.id();
    let _ = child.wait();
    let shell: u32 = String::from_utf8_lossy(&read_all(read)).trim().parse().unwrap_or(0);
    assert_eq!(
        shell, relay,
        "a terminal the command does not own: in place: {log}"
    );
    let relay_log = std::fs::read_to_string(log.relay_log()).unwrap_or_default();
    log.line(relay_log);
}

/// A regression guard on what the interposition costs per command: one extra
/// `fork`, one `execve` of a small binary, a socket connection and a
/// handshake.
///
/// **This is not the published figure.** Every spawn here also pays the test
/// harness's own cost — a new session per process, the process tree's
/// identity bookkeeping, piped output — which dwarfs the relay's and inflates
/// both sides (about 50 ms a spawn either way). The number quoted in
/// `specs/Agent-Anti-Halting.md` is measured outside any harness, against the
/// **release** binary that `ah` ships: ≈2–4 ms a command (≈4–5 ms for a debug
/// build), 60–80 runs of `/bin/sh -c :` each way.
///
/// What this test is for is catching a collapse — an overhead far beyond what
/// a fork and an exec can cost, which is what a sleep or a retry in the
/// takeover handshake would look like — without turning load on the host into
/// a failure.
#[test]
fn test_the_relays_per_command_overhead_is_small() {
    const RUNS: u32 = 40;
    /// The per-command overhead that counts as a collapse: more than this and
    /// something is sleeping or retrying rather than forking.
    const BUDGET: Duration = Duration::from_millis(250);

    let mut log = TestLog::new("relay_overhead");
    let mut tree = ProcessTree::new("relay_overhead");
    let recorder = Recorder::new();
    let argv = ["sh", "-c", ":"];
    let measure = |tree: &mut ProcessTree, relayed_run: bool, log: &TestLog| -> Duration {
        // One warm-up run, then the measured ones.
        for _ in 0..=RUNS {
            let mut command = if relayed_run {
                relayed(Some(&recorder.socket), "/bin/sh", &argv, log)
            } else {
                direct("/bin/sh", &argv)
            };
            let output = output_detached(tree, &mut command);
            assert!(output.status.success(), "{}: {log}", relayed_run);
            if !relayed_run {
                continue;
            }
        }
        let started = Instant::now();
        for _ in 0..RUNS {
            let mut command = if relayed_run {
                relayed(Some(&recorder.socket), "/bin/sh", &argv, log)
            } else {
                direct("/bin/sh", &argv)
            };
            let output = output_detached(tree, &mut command);
            assert!(output.status.success(), "{log}");
        }
        started.elapsed() / RUNS
    };

    let plain = measure(&mut tree, false, &log);
    let through_relay = measure(&mut tree, true, &log);
    let overhead = through_relay.saturating_sub(plain);
    log.line(format!(
        "{RUNS} runs of `/bin/sh -c :`: {plain:?} each directly, {through_relay:?} each through \
         the relay — {overhead:?} per command. Both sides include this harness's own per-spawn \
         cost; the published figure is measured outside it against the release binary."
    ));
    // The measurement itself lives in the test's log file, which the
    // assertion below names — tests print nothing on success
    // (`specs/Logging-Guidelines.md`, AGENTS.md's test-writing guidelines).
    assert!(
        overhead < BUDGET,
        "the relay's per-command overhead ({overhead:?}) must stay far below {BUDGET:?}: {log}"
    );
}

/// The signal state a command is started with, as the command itself sees it:
/// which signals were **ignored** when it started (`trap -p` reports a signal
/// a POSIX shell inherited as ignored, and only those) and which were
/// **blocked**. Both survive `execve`, so both are part of what a command is
/// given.
fn signal_state_probe() -> String {
    let python = tool_from_path("python3");
    format!(
        "for s in PIPE HUP INT TERM USR1 QUIT CHLD; do printf '%s=[%s]\\n' \"$s\" \"$(trap -p SIG$s)\"; done; \
         '{}' -c 'import signal; print(\"blocked\", sorted(signal.pthread_sigmask(signal.SIG_BLOCK, [])))'",
        python.display()
    )
}

/// A command run through the relay starts with **exactly** the signal state
/// the agent gave it — interposed and run in place alike.
///
/// This is the defect that made `… | head`, `yes | head -1` and every other
/// pipeline misbehave: Rust's runtime sets `SIGPIPE` to `SIG_IGN` before
/// `main`, and `execve` keeps ignored dispositions, so a relay that captured
/// its state in `main` handed every command an ignored `SIGPIPE` the agent
/// never set. The capture therefore happens in a constructor, before the
/// runtime runs (`crates/ah-command-relay/src/signals.rs`).
///
/// Both directions are checked: a signal the agent left alone must reach the
/// command at its default, and a signal the agent **did** ignore must reach
/// the command ignored — a relay that simply reset everything would pass the
/// first half and fail the second.
#[test]
fn test_a_relayed_command_starts_with_the_signal_state_the_agent_gave_it() {
    use std::os::unix::process::CommandExt as _;

    let mut log = TestLog::new("relay_signal_state");
    let mut tree = ProcessTree::new("relay_signal_state");
    let recorder = Recorder::new();
    let bash = tool_from_path("bash");
    let probe = signal_state_probe();
    let argv = ["bash", "-c", probe.as_str()];

    // (a) the agent changed nothing: every signal must arrive at its default.
    let plain = |command: &mut Command| {
        let _ = command;
    };
    // (b) the agent ignores SIGHUP and blocks SIGUSR1 before it spawns: the
    //     command must inherit both, exactly as it would without the relay.
    let inherited = |command: &mut Command| {
        // SAFETY: `signal`/`sigprocmask` in the forked child before exec are
        // async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGUSR1);
                libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                Ok(())
            });
        }
    };

    for (name, setup) in [
        ("nothing inherited", &plain as &dyn Fn(&mut Command)),
        ("SIGHUP ignored, SIGUSR1 blocked", &inherited),
    ] {
        let run = |tree: &mut ProcessTree, command: &mut Command| {
            setup(command);
            let output = output_detached(tree, command);
            assert!(output.status.success(), "{name}: the probe ran: {log}");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let direct_state = run(
            &mut tree,
            &mut direct(bash.to_string_lossy().as_ref(), &argv),
        );
        let interposed = run(
            &mut tree,
            &mut relayed(
                Some(&recorder.socket),
                bash.to_string_lossy().as_ref(),
                &argv,
                &log,
            ),
        );
        let in_place = run(
            &mut tree,
            &mut relayed(None, bash.to_string_lossy().as_ref(), &argv, &log),
        );
        log.line(format!(
            "{name}:\n  direct     {direct_state:?}\n  interposed {interposed:?}\n  in place   {in_place:?}"
        ));
        assert_eq!(
            interposed, direct_state,
            "{name}: an interposed command's signal state is the agent's: {log}"
        );
        assert_eq!(
            in_place, direct_state,
            "{name}: a command run in place is the command the agent would have run: {log}"
        );
    }

    // The first case must actually show a default SIGPIPE, or the comparison
    // above would be satisfied by three identically wrong answers.
    let baseline = output_detached(
        &mut tree,
        &mut direct(bash.to_string_lossy().as_ref(), &argv),
    );
    let baseline = String::from_utf8_lossy(&baseline.stdout).into_owned();
    assert!(
        baseline.contains("PIPE=[]") && baseline.contains("blocked []"),
        "a command started by a plain parent has SIGPIPE at its default and nothing blocked, \
         so the comparison above is not vacuous: {baseline:?} {log}"
    );
}

/// When the agent stops reading a command's output, the command dies the way
/// it would have without the relay — by `SIGPIPE` — instead of writing into a
/// pipe nobody reads.
///
/// Two shapes, both everyday: the agent drops the read end of the command's
/// standard output (the call must end), and a pipeline inside the command
/// (`… | head -1`) whose reader exits first (the writer must die quietly,
/// without a flood of `write error: Broken pipe`).
#[test]
fn test_a_command_whose_reader_goes_away_dies_as_it_would_directly() {
    let mut log = TestLog::new("relay_reader_goes_away");
    let mut tree = ProcessTree::new("relay_reader_goes_away");
    let recorder = Recorder::new();

    // (a) the agent drops the read end of the command's standard output.
    let spill = "i=0; while [ $i -lt 200000 ]; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; \
                 i=$((i+1)); done; echo SURVIVED >&2";
    let dropped = |tree: &mut ProcessTree, command: &mut Command| {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = spawn_detached(tree, command);
        // The agent is gone from the read end at once.
        drop(child.stdout.take());
        let stderr = child.stderr.take().expect("stderr");
        let started = Instant::now();
        let status = wait_with_timeout(&mut child, Duration::from_secs(20));
        let elapsed = started.elapsed();
        let complaints = read_all(stderr.into());
        (
            status,
            elapsed,
            String::from_utf8_lossy(&complaints).into_owned(),
        )
    };
    let argv = ["sh", "-c", spill];
    let (direct_status, direct_time, direct_noise) =
        dropped(&mut tree, &mut direct("/bin/sh", &argv));
    let (relayed_status, relayed_time, relayed_noise) = dropped(
        &mut tree,
        &mut relayed(Some(&recorder.socket), "/bin/sh", &argv, &log),
    );
    log.line(format!(
        "reader dropped: direct {direct_status:?} in {direct_time:?} ({} bytes of noise); \
         relayed {relayed_status:?} in {relayed_time:?} ({} bytes of noise)",
        direct_noise.len(),
        relayed_noise.len()
    ));
    assert_eq!(
        direct_status.and_then(|status| status.signal()),
        Some(libc::SIGPIPE),
        "the baseline: a command whose reader is gone dies by SIGPIPE: {log}"
    );
    assert_eq!(
        relayed_status.and_then(|status| status.signal()),
        Some(libc::SIGPIPE),
        "through the relay it must die the same way, and the call must end: {log}"
    );
    assert!(
        !relayed_noise.contains("SURVIVED"),
        "the command must not run to completion writing into a pipe nobody reads: {log}"
    );
    assert!(
        relayed_noise.len() < 4096,
        "it must not flood the agent with `write error: Broken pipe` ({} bytes): {log}",
        relayed_noise.len()
    );

    // (b) a pipeline inside the command: `… | head -1`.
    let inner_errors = tempfile::NamedTempFile::new().expect("inner stderr");
    let pipeline = format!(
        "i=0; while [ $i -lt 200000 ]; do echo line$i; i=$((i+1)); done 2>'{}' | head -1",
        inner_errors.path().display()
    );
    let argv = ["sh", "-c", pipeline.as_str()];
    let through = |tree: &mut ProcessTree, command: &mut Command| {
        let _ = std::fs::write(inner_errors.path(), b"");
        let started = Instant::now();
        let output = output_detached(tree, command);
        let noise = std::fs::metadata(inner_errors.path()).map(|file| file.len()).unwrap_or(0);
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            started.elapsed(),
            noise,
        )
    };
    let (direct_out, direct_elapsed, direct_bytes) =
        through(&mut tree, &mut direct("/bin/sh", &argv));
    let (relayed_out, relayed_elapsed, relayed_bytes) = through(
        &mut tree,
        &mut relayed(Some(&recorder.socket), "/bin/sh", &argv, &log),
    );
    log.line(format!(
        "`… | head -1`: direct {direct_out:?} in {direct_elapsed:?} ({direct_bytes} bytes of \
         inner stderr); relayed {relayed_out:?} in {relayed_elapsed:?} ({relayed_bytes} bytes)"
    ));
    assert_eq!(direct_out, "line0\n", "{log}");
    assert_eq!(
        relayed_out, direct_out,
        "the pipeline's output is unchanged: {log}"
    );
    assert_eq!(
        relayed_bytes, 0,
        "the writer must die by SIGPIPE when `head` exits, not write 200000 lines into a closed \
         pipe and complain about each ({relayed_bytes} bytes of `write error: Broken pipe`): {log}"
    );
    assert_eq!(direct_bytes, 0, "the baseline is quiet too: {log}");
}

/// Goose's shape, which no other case here covers: the agent runs
/// `bash -c <line>` in **its own process group** — Goose creates neither a
/// session nor a group for a command
/// (`crates/goose/src/agents/platform_extensions/developer/shell.rs:148-157`;
/// `subprocess.rs:47-55`'s `set_no_window` does nothing on Unix) — with stdin
/// null and two pipes, and completes on `wait()` plus an output drain capped
/// at 500 ms.
///
/// Such a command inherits whatever controlling terminal the agent has, so
/// the relay runs it **in place** when Goose runs in a terminal (moving it
/// into a session of its own would take `/dev/tty` away from it — asserted in
/// `ah-cli`'s `test_a_relayed_sessions_ordinary_commands_are_unchanged`).
/// This is the other half: a Goose with **no** controlling terminal — a
/// service, a headless run — whose commands are interposed on and can be
/// taken over. The stand-in is a shell that leads its own session (so it has
/// no terminal) and runs the relay as a child of its own process group, which
/// is exactly what Goose does.
#[test]
fn test_a_goose_shaped_call_without_a_terminal_is_released_by_the_takeover() {
    use std::os::unix::process::CommandExt as _;

    let mut log = TestLog::new("relay_goose_shape");
    let mut tree = ProcessTree::new("relay_goose_shape");
    let recorder = Recorder::new();
    let dir = tempfile::tempdir().expect("dir");
    let pidfile = dir.path().join("command.pid");

    // Goose's own line, run the way Goose runs it. `; exit $?` keeps the
    // shell from exec'ing the relay in place, so the relay is a child in the
    // stand-in's process group — Goose's shape, not a new session.
    let line = format!(
        "'{}' --exec /bin/sh -- sh -c \"echo \\$\\$ > '{}'; sleep 100000\" ; exit $?",
        RELAY,
        pidfile.display()
    );
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(&line)
        .env(TAKEOVER_SOCKET_ENV, &recorder.socket)
        .env("AH_COMMAND_RELAY_LOG", log.relay_log())
        .env_remove("AI_AGENT")
        .env(tree.marker(), "relay_goose")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The stand-in leads its own session, so it has no controlling terminal —
    // a Goose running as a service rather than in a terminal.
    // SAFETY: `setsid` in the forked child before exec is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let before = recorder.server.registered();
    let mut child = command.spawn().expect("spawn the goose stand-in");
    tree.adopt(child.id());
    let stand_in = child.id();
    let stdout: OwnedFd = child.stdout.take().expect("stdout").into();
    let command_pid = recorder.wait_for_command(&before, &log);
    assert!(
        poll_until(Duration::from_secs(10), || pidfile.is_file()),
        "the command started: {log}"
    );
    log.line(format!(
        "goose stand-in {stand_in}, its command {command_pid}; \
         the relay shares the stand-in's process group: {}",
        process_group(command_pid) != process_group(stand_in)
    ));

    let block = "[AH-ANTI-HALT] Command detached - still running, not a failure\nExit code: 119 (detached - still running, not a failure; do not re-run)\n";
    let detachment = recorder
        .server
        .take_over(command_pid, keep_io(block))
        .unwrap_or_else(|error| panic!("the takeover completes: {error}: {log}"));

    // Goose waits, then drains the output for at most 500 ms.
    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    let drained = read_all(stdout);
    let text = String::from_utf8_lossy(&drained).into_owned();
    log.line(format!("goose's tool call: {status:?} output {text:?}"));
    assert_eq!(
        status.and_then(|status| status.code()),
        Some(119),
        "the call Goose waits on ends with the synthetic exit code: {log}"
    );
    assert!(
        text.contains("[AH-ANTI-HALT]"),
        "and its drained output carries the block: {log}"
    );
    assert!(!gone(command_pid), "the command keeps running: {log}");
    assert_eq!(
        session(command_pid),
        command_pid as libc::pid_t,
        "in a session of its own, out of the agent's: {log}"
    );
    drop(detachment);
    // SAFETY: ending the kept command's group (the recorder's session end).
    unsafe { libc::kill(-(command_pid as libc::pid_t), libc::SIGKILL) };
    assert!(
        poll_until(Duration::from_secs(5), || gone(command_pid)),
        "{log}"
    );
}

/// A relay that runs inside a command another relay ran in place inherits the
/// marker; it must not pass that on, or everything below the inner relay would
/// read as inside one command, and exactly one marker reaches a command run in
/// place.
#[test]
fn test_an_inherited_in_place_marker_does_not_reach_the_next_command() {
    let log = TestLog::new("relay_in_place_marker_inherited");
    let mut tree = ProcessTree::new("relay_in_place_marker_inherited");
    let recorder = Recorder::new();
    let count = |command: &mut Command, tree: &mut ProcessTree| -> String {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = spawn_detached(tree, command);
        let stdout: OwnedFd = child.stdout.take().expect("stdout").into();
        let _ = child.wait();
        String::from_utf8_lossy(&read_all(stdout)).trim().to_string()
    };
    let argv = ["sh", "-c", "env | grep -c '^AH_COMMAND_RELAY_IN_PLACE='"];
    let mut in_place = relayed(None, "/bin/sh", &argv, &log);
    in_place.env("AH_COMMAND_RELAY_IN_PLACE", "1");
    assert_eq!(
        count(&mut in_place, &mut tree),
        "1",
        "one marker, not the inherited one and a new one: {log}"
    );
    let mut interposed = relayed(Some(&recorder.socket), "/bin/sh", &argv, &log);
    interposed.env("AI_AGENT", "claude-code_2-1-272_harness");
    interposed.env("AH_COMMAND_RELAY_IN_PLACE", "1");
    assert_eq!(
        count(&mut interposed, &mut tree),
        "0",
        "a command the relay took over does not inherit it either: {log}"
    );
}
