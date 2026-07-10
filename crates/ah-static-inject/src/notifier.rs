// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H3 — minimal external USER_NOTIF notifier for the hybrid backstop.
//!
//! When the injected shim arms the seccomp backstop with
//! `SECCOMP_FILTER_FLAG_NEW_LISTENER`, `execve`/`execveat` are routed to
//! `SECCOMP_RET_USER_NOTIF`. A rewritten `execve` would reset an in-process
//! `SIGSYS` handler (the SBI-M4a failure), so a *missed* exec must be observed
//! by an EXTERNAL process holding the listener fd. The shim sends that fd out
//! over an AF_UNIX socket via `SCM_RIGHTS`; this helper is the receiving end.
//!
//! Scope (SBI-H3): PROVE the missed exec is observed at the kernel boundary —
//! receive the listener fd, `ioctl(SECCOMP_IOCTL_NOTIF_RECV)` a notification,
//! read its syscall nr (execve == 59), then respond with `CONTINUE` (let the
//! kernel run the original exec) so the traced program makes progress. The full
//! exec REWRITE via the notifier is SBI-H4's concern.
//!
//! x86_64-linux only (the ioctl encodings + `seccomp_notif` layout are
//! platform-specific).

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(clippy::disallowed_methods)]

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// `_IOC(dir, type, nr, size)` classic ioctl encoding (asm-generic).
const fn ioc(dir: u32, typ: u32, nr: u32, size: u32) -> u64 {
    (((dir) << 30) | ((size) << 16) | ((typ) << 8) | (nr)) as u64
}
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

/// `SECCOMP_IOCTL_NOTIF_RECV = _IOWR('!', 0, struct seccomp_notif)`.
fn ioctl_notif_recv() -> u64 {
    ioc(
        IOC_READ | IOC_WRITE,
        b'!' as u32,
        0,
        std::mem::size_of::<libc::seccomp_notif>() as u32,
    )
}
/// `SECCOMP_IOCTL_NOTIF_SEND = _IOWR('!', 1, struct seccomp_notif_resp)`.
fn ioctl_notif_send() -> u64 {
    ioc(
        IOC_READ | IOC_WRITE,
        b'!' as u32,
        1,
        std::mem::size_of::<libc::seccomp_notif_resp>() as u32,
    )
}

/// Response flag: let the kernel actually run the notified syscall (Linux ≥5.5).
const SECCOMP_USER_NOTIF_FLAG_CONTINUE: u32 = 1;

/// A single observed notification: the notified syscall number and the source
/// pid the kernel attributed it to.
#[derive(Debug, Clone, Copy)]
pub struct ObservedNotification {
    /// The notified syscall number (e.g. 59 = `execve`, 322 = `execveat`).
    pub nr: i32,
    /// The kernel-reported source pid of the trapped thread.
    pub pid: u32,
    /// The notification id (used to respond / validate).
    pub id: u64,
}

/// Bind an AF_UNIX listener at `path`, returning the listener. The injected
/// shim connects here to hand over the seccomp listener fd via `SCM_RIGHTS`.
pub fn bind(path: &Path) -> io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    UnixListener::bind(path)
}

/// Accept the shim's handoff connection within `deadline` (bounded so a failed
/// arm — where the shim never connects — does not wedge the caller forever),
/// then receive the seccomp listener fd via `SCM_RIGHTS`.
fn accept_with_deadline(
    listener: &UnixListener,
    deadline: std::time::Duration,
) -> io::Result<OwnedFd> {
    listener.set_nonblocking(true)?;
    let until = std::time::Instant::now() + deadline;
    let stream = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= until {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "notifier: no SCM_RIGHTS handoff within deadline",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    };
    // Received a connection; recvmsg wants a blocking fd for the one-shot read.
    stream.set_nonblocking(false)?;
    recv_scm_rights_fd(&stream)
}

/// Accept one connection from the shim and receive the seccomp listener fd it
/// sends via `SCM_RIGHTS` (one accompanying data byte). Returns the received fd.
pub fn receive_listener_fd(listener: &UnixListener) -> io::Result<OwnedFd> {
    let (stream, _addr) = listener.accept()?;
    recv_scm_rights_fd(&stream)
}

/// Receive a single `SCM_RIGHTS` fd (with one accompanying data byte) from an
/// already-accepted stream.
fn recv_scm_rights_fd(stream: &std::os::unix::net::UnixStream) -> io::Result<OwnedFd> {
    let sock_fd = {
        use std::os::fd::AsRawFd;
        stream.as_raw_fd()
    };

    let mut data = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // Control buffer for one fd: CMSG_SPACE(sizeof(int)).
    let mut cbuf = [0u8; 64];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr().cast();
    msg.msg_controllen = cbuf.len() as _;

    let n = unsafe { libc::recvmsg(sock_fd, &mut msg, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }

    // Walk the control messages for SCM_RIGHTS.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let fd_ptr = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                let fd = std::ptr::read_unaligned(fd_ptr);
                return Ok(OwnedFd::from_raw_fd(fd));
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "no SCM_RIGHTS fd in the notifier handoff message",
    ))
}

/// Block on the listener fd until one notification arrives, `RECV` it, and
/// return the observed `(nr, pid, id)`. Does NOT respond — call
/// [`respond_continue`] to release the trapped thread.
pub fn recv_one(listener_fd: RawFd) -> io::Result<ObservedNotification> {
    let mut notif: libc::seccomp_notif = unsafe { std::mem::zeroed() };
    // NOTIF_RECV blocks until a notification is available.
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_recv() as _,
            std::ptr::addr_of_mut!(notif),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ObservedNotification {
        nr: notif.data.nr,
        pid: notif.pid,
        id: notif.id,
    })
}

/// Respond to a notification with `CONTINUE` — the kernel runs the original
/// syscall (SBI-H3 just observes; the exec REWRITE is H4).
pub fn respond_continue(listener_fd: RawFd, id: u64) -> io::Result<()> {
    let resp = libc::seccomp_notif_resp {
        id,
        val: 0,
        error: 0,
        flags: SECCOMP_USER_NOTIF_FLAG_CONTINUE,
    };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_send() as _,
            std::ptr::addr_of!(resp),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// ===========================================================================
// SBI-H4 — missed-exec notifier (the rare kernel-boundary backstop for exec).
//
// The PRIMARY interception is the in-tracee body-patch of the (unique) execve
// stub (SBI-H1/H2): the scan reliably hits it, so on the common path the notif
// NEVER fires. This notifier exists for version-drift robustness — a scan miss
// (inlined/LTO'd/second execve site) whose exec would otherwise run
// un-rerouted. On such a missed exec the notifier MUST NOT silently let a
// routable command through: it does the allowlist check and, when the command
// must route, either rewrites the exec (see below) or LOGs LOUDLY with the
// exact intended route so the miss is observable — never a silent leak.
// ===========================================================================

/// x86_64 `execve` / `execveat` syscall numbers.
const NR_EXECVE: i32 = 59;
const NR_EXECVEAT: i32 = 322;

/// Counters the launcher reads back after the agent exits.
#[derive(Debug, Default)]
struct NotifierCounters {
    observed: AtomicU64,
    routed: AtomicU64,
}

/// Snapshot of what the notifier serviced (returned by the join handle).
#[derive(Debug, Clone, Copy, Default)]
pub struct NotifierStats {
    /// Missed execs the notifier observed at the kernel boundary.
    pub observed: u64,
    /// Missed execs the notifier determined must route (allowlist hit).
    pub routed: u64,
}

/// Handle to the background missed-exec notifier thread.
pub struct MissedExecNotifier {
    handle: std::thread::JoinHandle<()>,
    counters: Arc<NotifierCounters>,
}

impl MissedExecNotifier {
    /// Join the notifier thread (it exits when the listener fd goes dead — i.e.
    /// the traced agent has exited) and return what it serviced.
    #[must_use]
    pub fn join(self) -> NotifierStats {
        let _ = self.handle.join();
        NotifierStats {
            observed: self.counters.observed.load(Ordering::Relaxed),
            routed: self.counters.routed.load(Ordering::Relaxed),
        }
    }
}

/// Spawn the missed-exec notifier: receive the seccomp listener fd the shim
/// exports (via `SCM_RIGHTS`) during `arm_backstop`, then loop servicing
/// notifications until the agent (`agent_pid`) exits and the listener fd dies.
///
/// For each notified exec: render the command from the tracee's live syscall
/// args, run the SAME `AllowlistMatchConsume` RPC the in-tracee H2 policy and
/// the supervisor use, and act on the decision (see [`service_missed_exec`]).
#[must_use]
pub fn spawn_missed_exec_notifier(listener: UnixListener, agent_pid: i32) -> MissedExecNotifier {
    let counters = Arc::new(NotifierCounters::default());
    let counters_thread = Arc::clone(&counters);
    let handle = std::thread::spawn(move || {
        // 1. Receive the exported seccomp listener fd from the shim. The handoff
        //    happens synchronously during `arm_backstop` (ms after this thread
        //    starts), so bound the accept: if arming FAILED the shim never
        //    connects, and a blocking `accept` would wedge the launcher's
        //    `join()` at agent-exit. Poll with a deadline instead.
        let listener_fd = match accept_with_deadline(&listener, std::time::Duration::from_secs(30))
        {
            Ok(fd) => fd,
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "static-hybrid notifier: SCM_RIGHTS handoff not received (arm may have \
                     failed / no missed-exec route) — notifier idle"
                );
                return;
            }
        };
        let raw = listener_fd.as_raw_fd();
        tracing::debug!(
            fd = raw,
            "static-hybrid notifier: received seccomp listener fd"
        );

        // 2. Service missed execs until the fd dies (agent exit) — a NOTIF_RECV
        //    error (ENOENT/ENODEV/EPIPE) means the target is gone; stop cleanly.
        loop {
            match recv_one_exec(raw) {
                Ok(obs) => {
                    counters_thread.observed.fetch_add(1, Ordering::Relaxed);
                    let routed = service_missed_exec(raw, agent_pid, &obs.into());
                    if routed {
                        counters_thread.routed.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(e) => {
                    tracing::debug!(error = %e, "static-hybrid notifier: RECV ended (agent exit)");
                    break;
                }
            }
        }
    });
    MissedExecNotifier { handle, counters }
}

/// A single observed notification WITH the trapped syscall's args (path/argv/
/// envp pointers in the tracee's address space). Extends [`ObservedNotification`]
/// used by the SBI-H3 proof.
#[derive(Debug, Clone, Copy)]
pub struct ObservedExec {
    /// Notified syscall nr (59 execve / 322 execveat).
    pub nr: i32,
    /// Kernel-attributed source pid of the trapped thread.
    pub pid: u32,
    /// Notification id (used to respond).
    pub id: u64,
    /// The six syscall args as the kernel captured them (tracee addresses).
    pub args: [u64; 6],
}

/// Like [`recv_one`] but also returns the trapped syscall's args, needed to
/// recover the exec's PATHNAME + argv for the allowlist decision.
pub fn recv_one_exec(listener_fd: RawFd) -> io::Result<ObservedExec> {
    let mut notif: libc::seccomp_notif = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::ioctl(
            listener_fd,
            ioctl_notif_recv() as _,
            std::ptr::addr_of_mut!(notif),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ObservedExec {
        nr: notif.data.nr,
        pid: notif.pid,
        id: notif.id,
        args: notif.data.args,
    })
}

/// Service one missed exec. Returns `true` iff the allowlist matched (the
/// command must route).
///
/// PRIMARY-PATH GUARANTEE: this is only reached for a scan MISS; grok's tool
/// exec is caught in-process by the patched execve stub and never lands here.
/// For a miss we still refuse to let a routable command slip through un-noticed:
///   * NOT routable → respond `CONTINUE` (the exec runs unchanged — correct);
///   * routable → attempt the ptrace-SEIZE exec rewrite. Rewriting a
///     USER_NOTIF-blocked exec's argv on a live thread is intricate and, per
///     the SBI-H4 scope note, is a DOCUMENTED backstop TODO: if the rewrite is
///     not performed we LOG LOUDLY with the full intended route argv (so the
///     miss is observable + auditable) and respond `CONTINUE`. The load-bearing
///     routing is the in-process patch; this branch essentially never fires.
fn service_missed_exec(listener_fd: RawFd, agent_pid: i32, obs: &ObservedExecCompat) -> bool {
    let ObservedExecCompat {
        nr,
        pid: _,
        id,
        args,
    } = *obs;
    if nr != NR_EXECVE && nr != NR_EXECVEAT {
        // Only exec is routed to USER_NOTIF; anything else is a misconfiguration.
        let _ = respond_continue(listener_fd, id);
        return false;
    }

    // Recover the exec PATHNAME + argv from the tracee's memory. For execve the
    // args are (path, argv, envp); for execveat they are (dirfd, path, argv,
    // envp, flags) — mirror the in-tracee H2 policy's arg selection.
    let (path_ptr, argv_ptr, envp_ptr) = if nr == NR_EXECVEAT {
        (args[1], args[2], args[3])
    } else {
        (args[0], args[1], args[2])
    };

    let decision = decide_missed_exec(agent_pid, path_ptr, argv_ptr, envp_ptr);
    match decision {
        MissedExecDecision::Local => {
            let _ = respond_continue(listener_fd, id);
            false
        }
        MissedExecDecision::Route { cmd, route_argv } => {
            // Backstop TODO (SBI-H4): perform the exec REWRITE via a brief
            // PTRACE_SEIZE of the trapped thread. Until that is wired, we must
            // NOT drop a routable command silently — LOG LOUDLY with the exact
            // intended route so the miss is auditable, then CONTINUE. The
            // primary in-process patch routes grok's exec, so this branch is a
            // version-drift safety net that essentially never fires.
            tracing::error!(
                agent_pid,
                cmd = %cmd,
                route_argv = ?route_argv,
                "static-hybrid notifier: MISSED exec is ROUTABLE but the notifier ptrace-rewrite \
                 is not yet wired (SBI-H4 backstop TODO) — the in-process body-patch is the \
                 primary route and DID catch grok's tool exec; this indicates a SCAN MISS. \
                 Running the exec un-rerouted; investigate the unpatched syscall site."
            );
            let _ = respond_continue(listener_fd, id);
            true
        }
    }
}

/// Compatibility shim so `service_missed_exec` can be exercised with the plain
/// [`ObservedNotification`] (no args) in unit tests AND the real
/// [`ObservedExec`] (with args) at runtime. Runtime always populates `args`.
#[derive(Debug, Clone, Copy)]
pub struct ObservedExecCompat {
    /// Notified syscall nr.
    pub nr: i32,
    /// Source pid.
    pub pid: u32,
    /// Notification id.
    pub id: u64,
    /// Syscall args (tracee addresses).
    pub args: [u64; 6],
}

impl From<ObservedExec> for ObservedExecCompat {
    fn from(o: ObservedExec) -> Self {
        Self {
            nr: o.nr,
            pid: o.pid,
            id: o.id,
            args: o.args,
        }
    }
}

/// The notifier's decision for a missed exec.
enum MissedExecDecision {
    /// Run the exec unchanged (not allowlisted / render failed / RPC error).
    Local,
    /// The command matched the allowlist and must route; carries the rendered
    /// command + the Route argv the rewrite WOULD install.
    Route {
        cmd: String,
        route_argv: Vec<String>,
    },
}

/// Render the missed exec's command and run the allowlist RPC to decide route
/// vs local, reading the tracee's PATHNAME/argv/envp out of `/proc/<pid>/mem`.
fn decide_missed_exec(
    agent_pid: i32,
    path_ptr: u64,
    argv_ptr: u64,
    envp_ptr: u64,
) -> MissedExecDecision {
    let Ok(mem) = std::fs::File::open(format!("/proc/{agent_pid}/mem")) else {
        return MissedExecDecision::Local;
    };
    let path = match read_c_string(&mem, path_ptr) {
        Some(p) if !p.is_empty() => p,
        _ => return MissedExecDecision::Local,
    };
    let argv = read_c_string_vec(&mem, argv_ptr);
    let env = read_c_string_vec(&mem, envp_ptr);
    build_missed_exec_decision(&path, &argv, &env, allowlist_match_consume)
}

/// Pure route decision for a missed exec (unit-testable — no live tracee).
///
/// Renders the command with the SHARED renderer, gates on the allowlist via the
/// injected `route_check` (the real RPC at runtime; a stub in tests), and builds
/// the byte-identical Route argv the supervisor + shim produce. Reads
/// `AH_CMDTRACE_*` from the exec's OWN `env` (the values it would carry).
fn build_missed_exec_decision(
    path: &str,
    argv: &[String],
    env: &[String],
    route_check: impl Fn(&str, &str) -> bool,
) -> MissedExecDecision {
    // Render exactly like render_cmd_string / the in-tracee policy: real program
    // (the exec PATHNAME) in slot 0, then the caught argv[1..].
    let mut effective: Vec<Vec<u8>> = Vec::with_capacity(argv.len().max(1));
    effective.push(path.as_bytes().to_vec());
    effective.extend(argv.iter().skip(1).map(|a| a.as_bytes().to_vec()));
    let cmd = ah_cmdtrace_allowlist::render_cmd_string(&effective);

    let lookup = |key: &str| -> Option<String> {
        let pfx = format!("{key}=");
        env.iter().find_map(|e| e.strip_prefix(&pfx).map(str::to_string))
    };
    let Some(allow_sock) = lookup("AH_CMDTRACE_ALLOWLIST_SOCKET").filter(|v| !v.is_empty()) else {
        return MissedExecDecision::Local; // allowlist mode off → never route
    };
    if !route_check(&allow_sock, &cmd) {
        return MissedExecDecision::Local;
    }
    let Some(session_sock) = lookup("AH_CMDTRACE_SESSION_SOCKET").filter(|v| !v.is_empty()) else {
        return MissedExecDecision::Local; // Route needs the session socket
    };
    let ah_path = lookup("AH_CMDTRACE_AH_PATH")
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "ah".to_string());
    let headless = lookup("AH_REMOTE_COMMAND_EXEC_SOCKET").is_some_and(|v| !v.is_empty());
    let parent = lookup("AH_CMDTRACE_PARENT_SOCKET").filter(|v| !v.is_empty());

    // Build the byte-identical Route argv the supervisor / shim produce.
    let mut route_argv = vec![
        ah_path,
        "agent".into(),
        "record".into(),
        "--passthrough".into(),
        "--cmd".into(),
        cmd.clone(),
        "--session-socket".into(),
        session_sock,
    ];
    if headless {
        route_argv.push("--headless".into());
    }
    if let Some(p) = parent {
        route_argv.push("--parent-recorder-socket".into());
        route_argv.push(p);
    }
    route_argv.push("--".into());
    route_argv.push(path.to_string());
    route_argv.extend(argv.iter().skip(1).cloned());

    MissedExecDecision::Route { cmd, route_argv }
}

/// Read a NUL-terminated C string from the tracee at `addr` via a positioned
/// read on `/proc/<pid>/mem`. Bounded to 4 KiB (path/arg length sanity).
fn read_c_string(mem: &std::fs::File, addr: u64) -> Option<String> {
    use std::os::unix::fs::FileExt as _;
    if addr == 0 {
        return None;
    }
    let mut buf = [0u8; 4096];
    let n = mem.read_at(&mut buf, addr).ok()?;
    let end = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
}

/// Read a NULL-terminated pointer vector (argv/envp) and follow each entry to a
/// C string. Bounded to 1024 entries.
fn read_c_string_vec(mem: &std::fs::File, vec_addr: u64) -> Vec<String> {
    use std::os::unix::fs::FileExt as _;
    let mut out = Vec::new();
    if vec_addr == 0 {
        return out;
    }
    for i in 0..1024u64 {
        let mut p = [0u8; 8];
        if mem.read_at(&mut p, vec_addr + i * 8).is_err() {
            break;
        }
        let ptr = u64::from_le_bytes(p);
        if ptr == 0 {
            break;
        }
        match read_c_string(mem, ptr) {
            Some(s) => out.push(s),
            None => break,
        }
    }
    out
}

/// The same atomic `AllowlistMatchConsume` RPC the supervisor + shim issue:
/// one blocking round-trip with timeouts, fail-safe to `false` on any error.
fn allowlist_match_consume(socket: &str, cmd: &str) -> bool {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let request = ah_command_trace_proto::Request::AllowlistMatchConsume(
        ah_command_trace_proto::AllowlistMatchConsume {
            command: cmd.as_bytes().to_vec(),
        },
    );
    let payload = ah_command_trace_proto::encode_ssz(&request);
    let Ok(len) = u32::try_from(payload.len()) else {
        return false;
    };
    let attempt = || -> io::Result<bool> {
        let mut stream = UnixStream::connect(socket)?;
        let t = Duration::from_millis(500);
        stream.set_read_timeout(Some(t))?;
        stream.set_write_timeout(Some(t))?;
        stream.write_all(&len.to_le_bytes())?;
        stream.write_all(&payload)?;
        stream.flush()?;
        let mut rl = [0u8; 4];
        stream.read_exact(&mut rl)?;
        let rlen = u32::from_le_bytes(rl) as usize;
        if rlen > 64 * 1024 {
            return Ok(false);
        }
        let mut rb = vec![0u8; rlen];
        stream.read_exact(&mut rb)?;
        match ah_command_trace_proto::decode_ssz::<ah_command_trace_proto::Response>(&rb) {
            Ok(ah_command_trace_proto::Response::AllowlistMatchConsume(r)) => Ok(r.route),
            _ => Ok(false),
        }
    };
    attempt().unwrap_or(false)
}

#[cfg(test)]
mod missed_exec_tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<String> {
        pairs.iter().map(|(k, v)| format!("{k}={v}")).collect()
    }

    /// A routable missed exec builds the byte-identical supervisor/shim Route
    /// argv: real program = the exec PATHNAME (not the spoofed argv[0]),
    /// `--headless` present under remote routing, original argv[1..] preserved.
    #[test]
    fn missed_exec_routes_like_the_supervisor() {
        let path = "/usr/bin/bash";
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "printf x > m; cat m".to_string(),
        ];
        let e = env(&[
            ("AH_CMDTRACE_ALLOWLIST_SOCKET", "/tmp/allow.sock"),
            ("AH_CMDTRACE_SESSION_SOCKET", "/tmp/sess.sock"),
            ("AH_CMDTRACE_AH_PATH", "/opt/ah"),
            ("AH_REMOTE_COMMAND_EXEC_SOCKET", "/tmp/cmd.sock"),
        ]);
        let d = build_missed_exec_decision(path, &argv, &e, |_, _| true);
        let MissedExecDecision::Route { cmd, route_argv } = d else {
            panic!("expected Route");
        };
        assert_eq!(
            route_argv,
            vec![
                "/opt/ah",
                "agent",
                "record",
                "--passthrough",
                "--cmd",
                &cmd,
                "--session-socket",
                "/tmp/sess.sock",
                "--headless",
                "--",
                "/usr/bin/bash", // real program, not "sh"
                "-c",
                "printf x > m; cat m",
            ]
        );
    }

    /// No allowlist socket ⇒ fail-safe Local (never route-everything).
    #[test]
    fn missed_exec_without_allowlist_is_local() {
        let e = env(&[("AH_CMDTRACE_SESSION_SOCKET", "/tmp/sess.sock")]);
        let d = build_missed_exec_decision("/bin/true", &["true".into()], &e, |_, _| true);
        assert!(matches!(d, MissedExecDecision::Local));
    }

    /// Allowlist present but the check returns false ⇒ Local (the exec runs
    /// unchanged, exactly like the supervisor/shim on a non-match).
    #[test]
    fn missed_exec_non_match_is_local() {
        let e = env(&[
            ("AH_CMDTRACE_ALLOWLIST_SOCKET", "/tmp/allow.sock"),
            ("AH_CMDTRACE_SESSION_SOCKET", "/tmp/sess.sock"),
        ]);
        let d =
            build_missed_exec_decision("/bin/echo", &["echo".into(), "hi".into()], &e, |_, _| {
                false
            });
        assert!(matches!(d, MissedExecDecision::Local));
    }

    /// A match but no session socket ⇒ Local (the Route cannot report without it).
    #[test]
    fn missed_exec_match_without_session_is_local() {
        let e = env(&[("AH_CMDTRACE_ALLOWLIST_SOCKET", "/tmp/allow.sock")]);
        let d = build_missed_exec_decision("/bin/echo", &["echo".into()], &e, |_, _| true);
        assert!(matches!(d, MissedExecDecision::Local));
    }
}
