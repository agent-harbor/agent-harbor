// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MACSB-AREQ5: a sandboxed workload can set the modes of the terminal it
//! inherits, and of no other terminal
//! (`specs/Sandboxing/Local-Sandboxing-on-macOS.md`).
//!
//! The profile's `(deny default)` covers Seatbelt's `file-ioctl` operation,
//! and `tcsetattr(3)` is an ioctl. Before the terminal allowance, Claude Code
//! under `ah claude --sandbox-profile local` could not leave canonical mode:
//! its terminal kept echo and line editing, so the operator's mouse reports
//! showed up as `^[[<35;…M` text and keys never reached it
//! (`issues/2026-12-07-a-recorded-claude-codes-terminal-turns-canonical-…`).
//!
//! Each case runs `/bin/stty raw -echo` under the real Seatbelt profile
//! (`sandbox-exec`, through `stand_in_command`) on a real pseudo-terminal
//! this test opens, then reads the terminal's modes from outside the
//! sandbox. Nothing is mocked. The cases that are refused are the negative
//! controls: the same command, without the allowance or against another
//! terminal, leaves canonical mode on.

#![cfg(target_os = "macos")]

use std::ffi::CStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};

use ah_macos_launcher::{LauncherConfig, MmapExecPolicy, inherited_terminal_paths};
use ah_process_output::ReliableOutput;

/// A pseudo-terminal pair, fresh: canonical mode with echo, as the kernel
/// makes every new one.
struct Pty {
    _master: OwnedFd,
    slave: OwnedFd,
    path: String,
}

fn open_pty() -> Pty {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: both out-pointers are valid; name, termios and winsize are
    // optional and passed as null.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: `openpty` returned two descriptors this test now owns.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // `openpty` leaves both inheritable; tests run in parallel, and another
    // test's sandboxed child must not inherit this one's terminal.
    for fd in [&master, &slave] {
        // SAFETY: a valid descriptor this test owns.
        let rc = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        assert_eq!(rc, 0, "FD_CLOEXEC: {}", std::io::Error::last_os_error());
    }
    let mut name = [0 as libc::c_char; 256];
    // SAFETY: `name` is writable for its whole length.
    let rc = unsafe { libc::ttyname_r(slave.as_raw_fd(), name.as_mut_ptr(), name.len()) };
    assert_eq!(rc, 0, "ttyname_r");
    // SAFETY: `ttyname_r` wrote a NUL-terminated string.
    let path = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
    Pty {
        _master: master,
        slave,
        path,
    }
}

/// The terminal's slave side, opened afresh by its path.
///
/// When a child that made the terminal its controlling terminal (a session
/// leader) exits, macOS revokes every descriptor open on it, `pty.slave`
/// included, while the open master keeps the terminal and its modes. Each use
/// therefore opens its own descriptor. `O_NOCTTY`: opening it must not make
/// it this test process's controlling terminal.
fn reopen(pty: &Pty) -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(&pty.path)
        .expect("reopen the terminal")
}

/// `(icanon, echo)` of the terminal, read from outside the sandbox.
fn modes(pty: &Pty) -> (bool, bool) {
    let terminal = reopen(pty);
    // SAFETY: zeroed `termios` is a valid out-parameter for `tcgetattr`.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor and out-pointer.
    let rc = unsafe { libc::tcgetattr(terminal.as_raw_fd(), &mut termios) };
    assert_eq!(rc, 0, "tcgetattr: {}", std::io::Error::last_os_error());
    (
        termios.c_lflag & libc::ICANON != 0,
        termios.c_lflag & libc::ECHO != 0,
    )
}

/// Turn the terminal's echo and canonical mode off from outside the sandbox,
/// for the `TIOCSTI` probe: in canonical mode `FIONREAD` counts only complete
/// lines, so an injected byte would read as nothing pending.
fn uncooked(pty: &Pty) {
    let terminal = reopen(pty);
    // SAFETY: zeroed `termios` is a valid out-parameter for `tcgetattr`.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor and out-pointer.
    assert_eq!(
        unsafe { libc::tcgetattr(terminal.as_raw_fd(), &mut termios) },
        0,
        "tcgetattr"
    );
    termios.c_lflag &= !(libc::ECHO | libc::ICANON);
    // SAFETY: a valid descriptor and the `termios` just read.
    let rc = unsafe { libc::tcsetattr(terminal.as_raw_fd(), libc::TCSANOW, &termios) };
    assert_eq!(rc, 0, "tcsetattr: {}", std::io::Error::last_os_error());
}

/// A profile that lets a shell and `stty` start and read the system.
fn config(script: &str) -> LauncherConfig {
    LauncherConfig::new(vec!["/bin/sh".into(), "-c".into(), script.into()])
        .allow_read("/")
        .allow_exec("/bin")
        .allow_exec("/usr")
        .allow_exec("/System")
        .allow_file_map()
        .mmap_exec_policy(MmapExecPolicy::Allow)
        .harden_process(true)
}

/// Run `config` under its profile with `stdin` as standard input; with
/// `controlling`, the child first makes `stdin`'s terminal its controlling
/// terminal (a new session, then `TIOCSCTTY`), so `/dev/tty` names it.
fn run(config: LauncherConfig, stdin: &Pty, controlling: bool) -> Ran {
    let command = ah_macos_launcher::stand_in_command(config).expect("stand-in command");
    run_command(command, stdin, controlling)
}

/// [`run`] for any command, sandboxed or not.
fn run_command(mut command: Command, stdin: &Pty, controlling: bool) -> Ran {
    command.stdin(Stdio::from(reopen(stdin)));
    if controlling {
        // SAFETY: the closure runs in the forked child before `exec` and
        // calls only async-signal-safe functions.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY.into(), 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let output = command.reliable_output().expect("run the sandboxed shell");
    Ran {
        ok: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// How a sandboxed command ended.
struct Ran {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// The inherited terminal, by its device name: raw mode is set; without the
/// allowance (the negative control) `stty` is refused and the terminal stays
/// canonical with echo.
#[test]
fn the_workload_sets_raw_mode_on_the_terminal_it_inherits() {
    let pty = open_pty();
    assert_eq!(
        modes(&pty),
        (true, true),
        "a fresh terminal starts canonical with echo"
    );

    let Ran { ok, stderr, .. } = run(config("/bin/stty raw -echo"), &pty, false);
    assert!(!ok, "without the allowance the ioctl is refused");
    assert!(
        stderr.contains("Operation not permitted"),
        "refused by the profile: {stderr}"
    );
    assert_eq!(
        modes(&pty),
        (true, true),
        "the refused stty changed nothing"
    );

    let Ran { ok, stderr, .. } = run(
        config("/bin/stty raw -echo").allow_terminal(&pty.path),
        &pty,
        false,
    );
    assert!(ok, "stty under the allowance failed: {stderr}");
    assert_eq!(modes(&pty), (false, false), "raw mode, no echo");
}

/// The controlling terminal opened as `/dev/tty`: Seatbelt checks the ioctl
/// against that name, so the device name alone does not cover it.
///
/// The child reports the modes itself, right after setting them: it leads
/// the session the terminal controls, and once it exits macOS revokes the
/// terminal's descriptors, and the slave opened afresh no longer shows them.
#[test]
fn the_workload_sets_raw_mode_through_dev_tty_when_that_is_allowed_too() {
    let pty = open_pty();
    let script = "/bin/stty raw -echo </dev/tty && /bin/stty -a </dev/tty";

    let Ran { ok, stderr, .. } = run(config(script).allow_terminal(&pty.path), &pty, true);
    assert!(!ok, "the device name alone does not cover /dev/tty");
    assert!(
        stderr.contains("Operation not permitted"),
        "refused by the profile: {stderr}"
    );

    let Ran { ok, stdout, stderr } = run(
        config(script).allow_terminal(&pty.path).allow_terminal("/dev/tty"),
        &pty,
        true,
    );
    assert!(ok, "stty through /dev/tty failed: {stderr}");
    let words: Vec<&str> = stdout.split_whitespace().collect();
    assert!(
        words.contains(&"-icanon") && words.contains(&"-echo"),
        "the terminal, read back through /dev/tty, is raw: {stdout}"
    );
}

/// Another terminal stays out of reach: the workload holds terminal A and is
/// allowed A; changing B, which it can open, is refused.
#[test]
fn another_terminal_stays_refused() {
    let (a, b) = (open_pty(), open_pty());
    let script = format!("/bin/stty raw -echo <{}", b.path);
    let Ran { ok, stderr, .. } = run(config(&script).allow_terminal(&a.path), &a, false);
    assert!(!ok, "changing another terminal must be refused");
    assert!(stderr.contains("Operation not permitted"), "{stderr}");
    assert_eq!(modes(&b), (true, true), "terminal B is unchanged");
}

/// `inherited_terminal_paths` names a terminal descriptor by its device and
/// skips one that is not a terminal.
#[test]
fn inherited_terminal_paths_names_each_terminal_once_and_skips_the_rest() {
    let pty = open_pty();
    let (read, _write) = std::os::unix::net::UnixStream::pair().expect("socket pair");
    let fd = pty.slave.as_raw_fd();
    let paths = inherited_terminal_paths(&[read.as_raw_fd(), fd, fd]);
    let devices: Vec<&String> = paths.iter().filter(|p| *p != "/dev/tty").collect();
    assert_eq!(devices, vec![&pty.path], "{paths:?}");
}

/// The launcher binary's own path (`allow_inherited_terminal` in the child
/// that holds the terminal): run with the pseudo-terminal as its standard
/// input, it sets raw mode on it.
#[test]
fn a_launcher_holding_the_terminal_allows_it_to_its_workload() {
    let pty = open_pty();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah-macos-launcher"));
    command
        .args([
            "--allow-read",
            "/",
            "--allow-exec",
            "/bin",
            "--allow-exec",
            "/usr",
            "--allow-exec",
            "/System",
            "--allow-inherited-terminal",
            "--",
            "/bin/stty",
            "raw",
            "-echo",
        ])
        .stdin(Stdio::from(reopen(&pty)));
    let output = command.reliable_output().expect("run the launcher");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(modes(&pty), (false, false));
}

/// Ioctls outside `TERMINAL_IOCTL_COMMANDS` stay refused on the allowed
/// terminal, while the listed ones work (`FIONREAD` reports what is queued).
///
/// - `TIOCEXCL` (exclusive use: nobody else can open the terminal until it is
///   closed) is what tells the list from a blanket `file-ioctl` allowance,
///   which would let it through.
/// - `TIOCSTI` pushes a byte into the input queue, where the next reader gets
///   it as if typed: when the terminal is the user's own, that is the user's
///   shell, outside the sandbox. On macOS 26.5 Seatbelt refuses it to a
///   sandboxed process even under a blanket `file-ioctl` allowance (measured),
///   so here it guards against a regression rather than tells the two apart.
///
/// The probe needs the terminal as its controlling terminal (XNU requires
/// that for `TIOCSTI`), so it reports the outcome itself, as in the
/// `/dev/tty` case. The unsandboxed run is the positive control: the same
/// probe gets both ioctls through there.
#[test]
fn ioctls_outside_the_list_stay_refused_on_the_allowed_terminal() {
    // <sys/ttycom.h>, <sys/filio.h>: TIOCSTI is _IOW('t', 114, char),
    // TIOCEXCL _IO('t', 13), TIOCNXCL _IO('t', 14), FIONREAD _IOR('f', 127,
    // int). A granted TIOCEXCL is undone with TIOCNXCL at once.
    const PROBE: &str = r#"
        my $c = "X";
        my $sti = ioctl(STDIN, 0x80017472, $c) ? "allowed" : "refused";
        my $excl = ioctl(STDIN, 0x2000740d, 0) ? "allowed" : "refused";
        ioctl(STDIN, 0x2000740e, 0) if $excl eq "allowed";
        my $n = pack("L", 0);
        ioctl(STDIN, 0x4004667f, $n) or die "FIONREAD: $!";
        printf "sti=%s excl=%s pending=%d\n", $sti, $excl, unpack("L", $n);
    "#;
    let argv: Vec<String> = vec!["/usr/bin/perl".into(), "-e".into(), PROBE.into()];

    let pty = open_pty();
    // Without echo: the injected byte would be echoed into the terminal's
    // output, which nothing reads from the master here, and a session
    // leader's exit waits for that output to drain, so the probe would never
    // finish exiting. Without canonical mode: see `uncooked`.
    uncooked(&pty);
    let mut unsandboxed = Command::new(&argv[0]);
    unsandboxed.args(&argv[1..]);
    let Ran { ok, stdout, stderr } = run_command(unsandboxed, &pty, true);
    assert!(ok, "the unsandboxed probe failed: {stderr}");
    assert_eq!(
        stdout.trim(),
        "sti=allowed excl=allowed pending=1",
        "the probe's ioctls work at all"
    );

    let pty = open_pty();
    uncooked(&pty);
    let config = LauncherConfig::new(argv)
        .allow_read("/")
        .allow_exec("/usr")
        .allow_exec("/System")
        .allow_file_map()
        .mmap_exec_policy(MmapExecPolicy::Allow)
        .harden_process(true)
        .allow_terminal(&pty.path);
    let Ran { ok, stdout, stderr } = run(config, &pty, true);
    assert!(ok, "the sandboxed probe failed: {stderr}");
    assert_eq!(
        stdout.trim(),
        "sti=refused excl=refused pending=0",
        "only the listed ioctls are allowed, and nothing was injected"
    );
}
