// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The command supervisor's stop channel end to end, on Linux and macOS: the
//! real supervisor re-exec (`ah-plugin-host-fixture`, whose `main` runs it),
//! a real FIFO and real signals; nothing is mocked. `sh` and `sleep` stand in
//! for the agent, because only their process lifetimes matter here.
//!
//! The supervisor runs in a process group of its own, so the signals its
//! tree sends its group never reach the test.
#![cfg(unix)]

use ah_proc_contain::command_supervisor::{ARGUMENT, GRACE, STOP_CHANNEL_ENV, StopChannel};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Start the supervisor for `script` (`sh -c`, with `$1` a scratch file),
/// handing it `channel`.
fn supervise(channel: &StopChannel, script: &str, scratch: &Path) -> Child {
    let (key, path) = channel.env();
    Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"))
        .args([ARGUMENT, "/bin/sh", "-c", script, "sh"])
        .arg(scratch)
        .env(key, path)
        .process_group(0)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start the command supervisor")
}

/// Wait until `path` holds a complete line, and return it.
fn line_of(path: &Path, supervisor: &mut Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Some(line) = text.strip_suffix('\n') {
            return line.to_owned();
        }
        assert!(
            supervisor.try_wait().expect("poll supervisor").is_none(),
            "the supervisor exited before its command wrote {}",
            path.display()
        );
        assert!(
            Instant::now() < deadline,
            "{} never written",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The supervisor's exit code, waiting at most `limit` (then kill it: this
/// test's own child, so nothing is left behind, and fail).
fn exit_code_within(supervisor: &mut Child, limit: Duration) -> i32 {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = supervisor.try_wait().expect("poll supervisor") {
            return status.code().expect("the supervisor exits with a code");
        }
        if Instant::now() >= deadline {
            let _ = supervisor.kill();
            let _ = supervisor.wait();
            panic!("the supervisor did not exit within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Send `signal` to `target` from a process that is not the supervisor's
/// parent: the sender Darwin can report for the parent's own signal when it
/// waited while the supervisor's signals were blocked.
fn signal_from_another_process(target: u32, signal: libc::c_int) {
    // SAFETY: fork(2); the child only calls kill(2) and _exit(2).
    let sender = unsafe { libc::fork() };
    assert_ne!(sender, -1, "fork: {}", std::io::Error::last_os_error());
    if sender == 0 {
        // SAFETY: as above.
        unsafe { libc::_exit(i32::from(libc::kill(target as libc::pid_t, signal) != 0)) }
    }
    let mut status = 0;
    // SAFETY: waits for the sender forked above.
    unsafe { libc::waitpid(sender, &mut status, 0) };
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "the sender could not signal {target}"
    );
}

/// The recorder's stop reaches the tree through the channel even when the
/// signal that wakes the supervisor reads as another process's; the command
/// is not handed the channel, and the supervisor has removed the channel's
/// directory by the time its command runs.
#[test]
fn a_requested_stop_retires_the_tree_whoever_rang() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let seen = scratch.path().join("seen");
    let channel = StopChannel::new().expect("stop channel");
    let script =
        format!("printf '%s\\n' \"${{{STOP_CHANNEL_ENV}-unset}}\" > \"$1\"; exec sleep 60");
    let mut supervisor = supervise(&channel, &script, &seen);
    assert_eq!(
        line_of(&seen, &mut supervisor),
        "unset",
        "the command was handed the stop channel"
    );
    let directory = channel.env().1.parent().expect("the FIFO has a directory").to_path_buf();
    assert!(
        !directory.exists(),
        "the supervisor left the channel's directory {}",
        directory.display()
    );
    channel.request(libc::SIGTERM).expect("request a stop");
    signal_from_another_process(supervisor.id(), libc::SIGTERM);
    // `sleep` dies by the supervisor's SIGTERM: 128 + 15.
    assert_eq!(
        exit_code_within(&mut supervisor, GRACE + Duration::from_secs(10)),
        128 + libc::SIGTERM
    );
}

/// With a channel, the stop signals a process of the tree sends its own
/// process group (which the supervisor shares) retire nothing: the command
/// ends by itself, with its own code. (This supervisor has no terminal; the
/// `SIGHUP` on a live one is
/// `a_stray_group_hangup_while_the_supervisor_is_stopped_retires_nothing`.)
#[test]
fn the_trees_own_group_signals_do_not_stop_the_supervisor() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let sent = scratch.path().join("sent");
    let channel = StopChannel::new().expect("stop channel");
    // The shell ignores its own copies of the signals, then takes the
    // default actions again: a retirement begun by a stray signal would kill
    // it (143 or 129, or 137 when hurried) instead of letting it exit 23.
    let script = "trap '' TERM USR1 HUP; kill -TERM 0; kill -USR1 0; kill -HUP 0; \
                  trap - TERM USR1 HUP; echo sent > \"$1\"; read line; exit 23";
    let mut supervisor = supervise(&channel, script, &sent);
    assert_eq!(line_of(&sent, &mut supervisor), "sent");
    // Longer than the macOS supervisor's 250 ms wake, so a stray signal
    // taken for a request would have begun the retirement.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        supervisor.try_wait().expect("poll supervisor").is_none(),
        "a stray group signal stopped the supervisor"
    );
    supervisor
        .stdin
        .as_mut()
        .expect("supervisor stdin")
        .write_all(b"go\n")
        .expect("let the command finish");
    assert_eq!(
        exit_code_within(&mut supervisor, Duration::from_secs(20)),
        23
    );
}

/// A PTY whose slave is the supervisor's controlling terminal and standard
/// streams, as the recorder's is; the test holds the master.
struct Pty {
    master: std::fs::File,
    slave: std::fs::File,
}

impl Pty {
    /// Read what the tree writes to the terminal, so that nothing blocks on
    /// a full one, into the returned buffer (shown when a test fails). The
    /// reader holds a duplicate of the master: a test that hangs the terminal
    /// up does not use it.
    fn drain(&self) -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
        let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut reader = self.master.try_clone().expect("duplicate the master");
        let sink = std::sync::Arc::clone(&output);
        // Ends at the terminal's hangup (EIO) or the end of the test process.
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buffer = [0u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                sink.lock().expect("output").extend_from_slice(&buffer[..read]);
            }
        });
        output
    }

    fn open() -> Self {
        use std::os::fd::FromRawFd;
        // SAFETY: posix_openpt(3) and friends on a descriptor owned below;
        // ptsname(3) is not thread-safe, which only matters to other users of
        // it in this test process (none).
        unsafe {
            let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            assert!(
                master >= 0,
                "posix_openpt: {}",
                std::io::Error::last_os_error()
            );
            let master = std::fs::File::from_raw_fd(master);
            use std::os::fd::AsRawFd;
            assert_eq!(libc::grantpt(master.as_raw_fd()), 0, "grantpt");
            assert_eq!(libc::unlockpt(master.as_raw_fd()), 0, "unlockpt");
            let name = libc::ptsname(master.as_raw_fd());
            assert!(!name.is_null(), "ptsname");
            let name = std::ffi::CStr::from_ptr(name).to_owned();
            let slave = libc::open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            );
            assert!(
                slave >= 0,
                "open the slave: {}",
                std::io::Error::last_os_error()
            );
            Self {
                master,
                slave: std::fs::File::from_raw_fd(slave),
            }
        }
    }
}

/// Start the supervisor for `script` as [`supervise`] does, but in a session
/// of its own whose controlling terminal is `pty`'s slave (its standard
/// streams too), as the recorder starts it.
fn supervise_on_pty(channel: &StopChannel, script: &str, scratch: &Path, pty: &Pty) -> Child {
    let (key, path) = channel.env();
    let stream = || Stdio::from(pty.slave.try_clone().expect("duplicate the slave"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"));
    command
        .args([ARGUMENT, "/bin/sh", "-c", script, "sh"])
        .arg(scratch)
        .env(key, path)
        .stdin(stream())
        .stdout(stream())
        .stderr(stream());
    // SAFETY: setsid(2) and ioctl(2) only, between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().expect("start the command supervisor")
}

/// `ah_proc_contain::command_supervisor` § Stop requests: a `SIGHUP` a
/// process of the tree sends its own group retires nothing; only the
/// recorder's request or the terminal's hangup does. The supervisor runs on a
/// live terminal, as under the recorder, and its signals are held back the
/// way job control holds them (it is stopped, then continued) while the
/// tree's `kill -HUP 0` arrives, so the `SIGHUP` is delivered pending (Darwin
/// then reports `si_pid` 0, as for a kernel signal). A retirement begun by the
/// stray signal would end the shell with `SIGHUP` (129) instead of letting it
/// exit 23.
#[test]
fn a_stray_group_hangup_while_the_supervisor_is_stopped_retires_nothing() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let ready = scratch.path().join("ready");
    // `$1.sent` in the script.
    let sent = scratch.path().join("ready.sent");
    let channel = StopChannel::new().expect("stop channel");
    let pty = Pty::open();
    let script = "trap '' HUP; echo ready > \"$1\"; read go; kill -HUP 0; trap - HUP; \
                  echo sent > \"$1.sent\"; read line; exit 23";
    let output = pty.drain();
    let mut supervisor = supervise_on_pty(&channel, script, &ready, &pty);
    assert_eq!(line_of(&ready, &mut supervisor), "ready");
    let pid = supervisor.id() as libc::pid_t;
    let shown = || String::from_utf8_lossy(&output.lock().expect("output")).into_owned();
    // SAFETY: stops this test's own child, and waits until it has stopped
    // (WUNTRACED reports it without reaping it).
    unsafe {
        assert_eq!(libc::kill(pid, libc::SIGSTOP), 0);
        let mut status = 0;
        assert_eq!(libc::waitpid(pid, &mut status, libc::WUNTRACED), pid);
        assert!(
            libc::WIFSTOPPED(status),
            "the supervisor stopped: {status:#x}; terminal: {}",
            shown()
        );
    }
    (&pty.master).write_all(b"go\n").expect("let the command send");
    assert_eq!(line_of(&sent, &mut supervisor), "sent");
    // `fg`: another process continues the supervisor.
    signal_from_another_process(supervisor.id(), libc::SIGCONT);
    // Longer than the macOS supervisor's 250 ms wake.
    std::thread::sleep(Duration::from_secs(1));
    let early = supervisor.try_wait().expect("poll supervisor");
    if early.is_none() {
        (&pty.master).write_all(b"done\n").expect("let the command finish");
    }
    assert_eq!(
        early
            .and_then(|status| status.code())
            .unwrap_or_else(|| exit_code_within(&mut supervisor, Duration::from_secs(20))),
        23,
        "a stray group SIGHUP retired the tree; terminal: {}",
        shown()
    );
}

/// The terminal's hangup still retires the tree: the recorder's PTY master
/// is closed under a running command, and the supervisor retires the tree
/// with `SIGHUP`. The command ignores `SIGHUP` (it was told to survive it, as
/// a `nohup` tool would be), so only the retirement's `SIGKILL` after
/// [`GRACE`] ends it (137); a supervisor that took the hangup for a stray
/// signal would leave it running, and the wait would time out.
#[test]
fn a_terminal_hangup_retires_the_tree() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let ready = scratch.path().join("ready");
    let channel = StopChannel::new().expect("stop channel");
    let pty = Pty::open();
    let script = "trap '' HUP; echo ready > \"$1\"; while :; do sleep 0.05; done";
    let mut supervisor = supervise_on_pty(&channel, script, &ready, &pty);
    assert_eq!(line_of(&ready, &mut supervisor), "ready");
    let Pty { master, slave } = pty;
    drop(slave);
    // The hangup.
    drop(master);
    assert_eq!(
        exit_code_within(&mut supervisor, GRACE + Duration::from_secs(10)),
        128 + libc::SIGKILL,
        "the terminal's hangup retired the tree"
    );
}

/// The same property without stopping anything: the tree sends its group
/// `SIGHUP` many times over a few seconds, so that some arrive while the
/// supervisor walks its tree with its signals blocked (on macOS it wakes every
/// 250 ms to do so). None may retire the tree.
#[test]
fn a_burst_of_stray_group_hangups_retires_nothing() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let sent = scratch.path().join("sent");
    let channel = StopChannel::new().expect("stop channel");
    let script = "trap '' HUP; i=0; while [ $i -lt 400 ]; do kill -HUP 0; sleep 0.005; \
                  i=$((i+1)); done; trap - HUP; echo sent > \"$1\"; read line; exit 23";
    let mut supervisor = supervise(&channel, script, &sent);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if std::fs::read_to_string(&sent).is_ok_and(|text| text == "sent\n") {
            break;
        }
        if let Some(status) = supervisor.try_wait().expect("poll supervisor") {
            panic!("a stray group SIGHUP retired the tree: the supervisor ended {status}");
        }
        assert!(
            Instant::now() < deadline,
            "the command never finished sending"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        supervisor.try_wait().expect("poll supervisor").is_none(),
        "a stray group SIGHUP retired the tree"
    );
    supervisor
        .stdin
        .as_mut()
        .expect("supervisor stdin")
        .write_all(b"done\n")
        .expect("let the command finish");
    assert_eq!(
        exit_code_within(&mut supervisor, Duration::from_secs(20)),
        23
    );
}
