// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a desktop session's Appium server is launched so that only Agent
//! Harbor can drive it (`specs/Computer-Use/Computer-Use.md` § "Appium
//! Topology", issue SEC-498).
//!
//! An Appium server is an unauthenticated WebDriver endpoint: whoever can send
//! it `POST /session` drives every application in the login session it runs in,
//! Terminal included. On macOS that server runs in the operator's own login
//! session, so the endpoint has to be closed to everybody else. Three measures
//! do that, and this module is where each one lives:
//!
//! * **A per-server secret base path.** Appium serves its WebDriver routes only
//!   under `--base-path`; any other path answers 404 (measured against the
//!   store's Appium 3.3.0: `/status` and `POST /session` 404 without the path,
//!   200 with it; only a static `/welcome` page answers). [`new_base_path`] is
//!   256 random bits, and the endpoint a session records is the origin *plus*
//!   that path ([`endpoint_with_base_path`]). The path never travels in argv
//!   (other users read argv with `ps`): it reaches Appium through a
//!   pipe it reads once (`--config /dev/fd/3`, [`server_config`], SEC-764),
//!   never through a file; its log lives in a directory only the operator can
//!   enter ([`ensure_private_dir`]).
//! * **A reserved port range** ([`RESERVED_APPIUM_PORTS`]) instead of an
//!   arbitrary ephemeral port, so the macOS sandbox can deny the whole range to
//!   sandboxed agents ([`sandbox_denied_loopback_ports`]) even when they are
//!   allowed the network; an agent in the operator's own uid could otherwise
//!   read the secret from the registry and use it.
//! * **WebDriverAgent on a random reserved port** ([`RESERVED_WDA_PORTS`],
//!   SEC-764). WebDriverAgentMac, which the Mac2 driver starts, has no secret
//!   at all and listens on 10100 unless told otherwise. Each server is given a
//!   random free port of its own reserved range ([`allocate_wda_port`]), set as
//!   the `appium:systemPort` default capability in its config file, and the
//!   sandbox denies that range too.
//! * **A host-death guard** ([`spawn_guarded`]). The server is detached so
//!   another `ah` process can restart it, which also meant it outlived a
//!   lifecycle host that died without running its teardown (SIGKILL, a crash):
//!   nothing ever stopped it. The launcher now leaves a watcher beside it that
//!   stops the server once the host process is gone.

use std::ops::RangeInclusive;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail};

/// Loopback ports a session's Appium server may listen on. Sixteen is more
/// than the number of concurrent current-user sessions a host can have (macOS
/// admits one GUI login per user), and few enough that the sandbox profile
/// lists each port as its own rule (SBPL has no port ranges).
pub const RESERVED_APPIUM_PORTS: RangeInclusive<u16> = 47230..=47245;

/// Loopback ports WebDriverAgentMac may listen on (SEC-764). WebDriverAgent
/// authenticates no caller, so each desktop session's Appium server is given
/// one of these at random ([`allocate_wda_port`]) as its `appium:systemPort`
/// instead of the fixed default. Sixteen, one per concurrent session like
/// [`RESERVED_APPIUM_PORTS`], because the sandbox profile needs one rule per
/// port (SBPL has no port ranges).
pub const RESERVED_WDA_PORTS: RangeInclusive<u16> = 47250..=47265;

/// The port WebDriverAgentMac, which the Mac2 driver starts, listens on unless
/// a session asks for another one (`appium:systemPort`, default 10100). Agent
/// Harbor always asks for a port of [`RESERVED_WDA_PORTS`]; the sandbox denies
/// this one as well, in case a session reaches the driver without that
/// capability (a server started by an older build, an external endpoint).
pub const MAC2_DEFAULT_SYSTEM_PORT: u16 = 10100;

/// Loopback TCP ports a sandboxed agent must not reach even when it is allowed
/// the network: every port an Appium server of a desktop session can listen
/// on, every port its WebDriverAgentMac can be given, and WebDriverAgent's
/// default port.
pub fn sandbox_denied_loopback_ports() -> Vec<u16> {
    let mut ports: Vec<u16> = RESERVED_APPIUM_PORTS.collect();
    ports.extend(RESERVED_WDA_PORTS);
    ports.push(MAC2_DEFAULT_SYSTEM_PORT);
    ports
}

/// Does nothing listen on loopback `port`? Probed by binding a fresh socket to
/// it, without `SO_REUSEADDR` and without listening, on 127.0.0.1, on 0.0.0.0
/// and on [::1]. On macOS `SO_REUSEADDR` lets a 127.0.0.1 bind succeed beside
/// a listener on the wildcard or on IPv6, so a single reusing probe would call
/// such a port free; never listening keeps the wildcard probe from reaching
/// the firewall. A host without IPv6 is judged by the IPv4 probes.
fn loopback_port_is_free(port: u16) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let bindable = |address: SocketAddr| match bind_probe(address) {
        Ok(()) => true,
        Err(error) => {
            let no_ipv6 = address.is_ipv6()
                && (error.kind() == std::io::ErrorKind::AddrNotAvailable
                    || error.raw_os_error() == Some(libc::EAFNOSUPPORT));
            if !no_ipv6 && error.kind() != std::io::ErrorKind::AddrInUse {
                // Unexpected, and still treated as busy (fail closed).
                tracing::warn!(%address, port, %error, "loopback port probe failed");
            }
            no_ipv6
        }
    };
    bindable((Ipv4Addr::LOCALHOST, port).into())
        && bindable((Ipv4Addr::UNSPECIFIED, port).into())
        && bindable((Ipv6Addr::LOCALHOST, port).into())
}

/// Bind a new TCP socket to `address` and close it again.
fn bind_probe(address: std::net::SocketAddr) -> std::io::Result<()> {
    use std::mem::size_of;
    use std::os::fd::{FromRawFd, OwnedFd};

    let domain = if address.is_ipv6() {
        libc::AF_INET6
    } else {
        libc::AF_INET
    };
    // Close-on-exec from the start where the kernel allows it, so a child
    // another thread spawns meanwhile does not inherit a socket bound to a
    // reserved port.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let kind = libc::SOCK_STREAM;
    // SAFETY: plain socket creation with constant arguments; the descriptor is
    // owned (and closed) below.
    let fd = unsafe { libc::socket(domain, kind, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor nothing else owns; `OwnedFd` closes
    // it on every return path below.
    let _socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // macOS and the BSDs have no `SOCK_CLOEXEC`: set it right away. A narrow
    // window remains between `socket` and this call.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        // SAFETY: `fd` is a valid descriptor owned by `_socket`; F_SETFD only
        // changes its descriptor flags.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            // `_socket` closes `fd` as this returns.
            return Err(std::io::Error::last_os_error());
        }
    }
    let rc = match address {
        std::net::SocketAddr::V4(v4) => {
            // SAFETY: all-zero is a valid `sockaddr_in`.
            let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_port = v4.port().to_be();
            sin.sin_addr = libc::in_addr {
                s_addr: u32::from(*v4.ip()).to_be(),
            };
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            {
                sin.sin_len = size_of::<libc::sockaddr_in>() as u8;
            }
            // SAFETY: `sin` is a valid, fully initialised `sockaddr_in`.
            unsafe {
                libc::bind(
                    fd,
                    &sin as *const libc::sockaddr_in as *const libc::sockaddr,
                    size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            }
        }
        std::net::SocketAddr::V6(v6) => {
            // SAFETY: all-zero is a valid `sockaddr_in6`.
            let mut sin6: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_port = v6.port().to_be();
            sin6.sin6_addr = libc::in6_addr {
                s6_addr: v6.ip().octets(),
            };
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            {
                sin6.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
            }
            // SAFETY: `sin6` is a valid, fully initialised `sockaddr_in6`.
            unsafe {
                libc::bind(
                    fd,
                    &sin6 as *const libc::sockaddr_in6 as *const libc::sockaddr,
                    size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                )
            }
        }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The first port of [`RESERVED_APPIUM_PORTS`] nothing listens on, as an
/// `http://127.0.0.1:<port>` endpoint with no path yet.
///
/// The probe binds and releases the port, so a race with another process
/// binding it in between remains; [`super::macos_appium::start_server`] then
/// fails on the busy port rather than serving somewhere unexpected.
pub fn allocate_reserved_endpoint() -> Result<String> {
    for port in RESERVED_APPIUM_PORTS {
        if loopback_port_is_free(port) {
            return Ok(format!("http://127.0.0.1:{port}"));
        }
    }
    bail!(
        "every port Agent Harbor reserves for desktop-session Appium servers ({}-{}) is in use; \
         stop a desktop session (`ah desktop session kill`) and try again",
        RESERVED_APPIUM_PORTS.start(),
        RESERVED_APPIUM_PORTS.end()
    )
}

/// A random port of [`RESERVED_WDA_PORTS`] for a new server's
/// WebDriverAgentMac: not in `taken` (the ports other sessions' servers were
/// given; WebDriverAgent binds only at a server's first WebDriver session, so
/// a probe alone would not see them) and free now.
///
/// Random rather than first-free so the port of a session is not predictable
/// from the number of sessions. Like [`allocate_reserved_endpoint`], the probe
/// races with another process binding the port before WebDriverAgent does; the
/// Mac2 driver then fails the WebDriver session on the busy port.
pub fn allocate_wda_port(taken: &[u16]) -> Result<u16> {
    pick_random_port(&RESERVED_WDA_PORTS, |port| {
        !taken.contains(&port) && loopback_port_is_free(port)
    })
    .ok_or_else(|| {
        anyhow!(
            "every port Agent Harbor reserves for the macOS WebDriverAgent ({}-{}) is in use; \
             stop a desktop session (`ah desktop session kill`) and try again",
            RESERVED_WDA_PORTS.start(),
            RESERVED_WDA_PORTS.end()
        )
    })
}

/// A port of `range`, tried in an order drawn from the OS random source, for
/// which `usable` holds; `None` when it holds for none. Only ports of `range`
/// are ever offered to `usable`.
fn pick_random_port(
    range: &RangeInclusive<u16>,
    mut usable: impl FnMut(u16) -> bool,
) -> Option<u16> {
    use rand::seq::SliceRandom;
    let mut order: Vec<u16> = range.clone().collect();
    order.shuffle(&mut rand::rngs::OsRng);
    order.into_iter().find(|&port| usable(port))
}

/// What a desktop session knows about its Appium server.
///
/// Persisted next to the session's `DesktopSession` metadata rather than inside
/// it. The domain type is a cross-platform contract with several struct-literal
/// construction sites, and this is a macOS-substrate detail: only the macOS
/// current-user path owns an Appium process it has to be able to find again
/// from a *different* `ah` process. Keeping it in a sidecar means no
/// cross-platform schema churn for a platform-local fact.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppiumServerRecord {
    /// Process id of the running `appium server`.
    pub pid: u32,
    /// Where it listens, including the secret base path; the same value as
    /// `DesktopSession::appium_endpoint` (SEC-498).
    pub endpoint: String,
    /// How many times this session's server has been restarted. Preserved
    /// across restarts, which is how a caller can tell recovery apart from a
    /// server that never died.
    pub restart_count: u32,
    /// The port of [`RESERVED_WDA_PORTS`] this server's
    /// WebDriverAgentMac listens on (SEC-764). `None` in a record written by an
    /// older build, whose server leaves WebDriverAgent on its default port.
    ///
    /// The record is a file in the metadata directory, so it is data, not a
    /// capability: a port outside the range reads back as `None`
    /// ([`reserved_wda_port_or_none`]), so no reader — the WebDriverAgent
    /// cleanup, the port allocator — ever acts on it; no client sends it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "reserved_wda_port_or_none"
    )]
    pub wda_port: Option<u16>,
    /// The server's start time as
    /// [`ah_domain_types::owned_process::process_start_time`] reported it at
    /// launch, so a recycled pid is never signalled. `None` in a record
    /// written by an older build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_start_time: Option<u64>,
}

/// Why a record's server pid is not signalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerRefusal {
    /// The record carries no start time (written by an older build, or
    /// forged): the pid cannot be tied to the process that was started.
    NoStartTime,
    /// [`ah_domain_types::owned_process::validate_owned_pid`] refused it.
    Pid(ah_domain_types::owned_process::PidRefusal),
    /// The process is not this session's Appium server: its command line does
    /// not run Appium's `server` with the session's own directory as `--tmp`.
    NotOurServer,
}

/// The `pid_t` of `record`'s server, admitted for signalling only when the
/// record carries a start time, `validate` (in production
/// [`ah_domain_types::owned_process::validate_owned_pid`]) admits the pid with
/// it, and `command_line` shows the process running Appium's `server` the
/// way [`spawn_guarded`] starts it, with `session_dir` as `--tmp` (SEC-764).
/// The record is a file anyone with this uid can write, so all three are
/// required.
pub fn our_server_pid(
    record: &AppiumServerRecord,
    session_dir: &str,
    validate: impl Fn(u32, Option<u64>) -> Result<i32, ah_domain_types::owned_process::PidRefusal>,
    command_line: impl Fn(u32) -> Option<String>,
) -> Result<i32, ServerRefusal> {
    let start = record.pid_start_time.ok_or(ServerRefusal::NoStartTime)?;
    let pid = validate(record.pid, Some(start)).map_err(ServerRefusal::Pid)?;
    let expected = server_argv_marker(session_dir);
    if !command_line(record.pid).is_some_and(|args| names_path(&args, &expected)) {
        return Err(ServerRefusal::NotOurServer);
    }
    Ok(pid)
}

/// [`our_server_pid`] against the running system.
#[cfg(unix)]
pub fn our_running_server_pid(
    record: &AppiumServerRecord,
    session_dir: &str,
) -> Result<i32, ServerRefusal> {
    our_server_pid(
        record,
        session_dir,
        ah_domain_types::owned_process::validate_owned_pid,
        process_command_line,
    )
}

/// The servers to stop for a session, as (pid, start time to admit it with):
/// every pid of `snapshot` that runs this session's Appium server
/// ([`server_pids_in_snapshot`], admitted with its own start time from
/// `start_of`), and `record`'s pid with the record's start time when the
/// snapshot does not already name it (an incomplete snapshot: `None`).
///
/// The snapshot is always consulted, not only when the record is refused: a
/// forged record can name a decoy that is admitted as well (a process of this
/// user started with the server's argv), and stopping only that would leave
/// the real server running (SEC-764).
pub fn server_candidates(
    record: Option<&AppiumServerRecord>,
    snapshot: Option<&[(u32, String)]>,
    session_dir: &str,
    start_of: impl Fn(u32) -> Option<u64>,
) -> Vec<(u32, Option<u64>)> {
    let mut candidates: Vec<(u32, Option<u64>)> = snapshot
        .map(|processes| server_pids_in_snapshot(processes, session_dir))
        .unwrap_or_default()
        .into_iter()
        .map(|pid| (pid, start_of(pid)))
        .collect();
    if let Some(record) = record {
        if !candidates.iter().any(|(pid, _)| *pid == record.pid) {
            candidates.push((record.pid, record.pid_start_time));
        }
    }
    candidates
}

/// Stop servers: SIGTERM to every candidate `admitted` admits, up to `polls`
/// pauses (one shared deadline) for them to go, then SIGKILL to each one
/// still admitted. Every signal goes to the pid `admitted` answers for that
/// candidate at that moment, and none when it answers `None`
/// ([`our_running_server_pid`] in production), so a pid that stops being our
/// server — gone, reused — is never signalled. Answers the candidates that
/// were sent SIGTERM.
pub fn stop_admitted_servers<C: Copy>(
    candidates: &[C],
    mut admitted: impl FnMut(C) -> Option<i32>,
    mut send: impl FnMut(i32, i32),
    mut pause: impl FnMut(),
    polls: u32,
) -> Vec<C> {
    let mut signalled = Vec::new();
    for &candidate in candidates {
        if let Some(pid) = admitted(candidate) {
            send(pid, libc::SIGTERM);
            signalled.push(candidate);
        }
    }
    for _ in 0..polls {
        if signalled.iter().all(|&candidate| admitted(candidate).is_none()) {
            return signalled;
        }
        pause();
    }
    for &candidate in &signalled {
        if let Some(survivor) = admitted(candidate) {
            send(survivor, libc::SIGKILL);
        }
    }
    signalled
}

/// What the argv of the Appium server [`spawn_guarded`] starts for
/// `session_dir` contains. The `--address` and `--port` that follow it are not
/// part of the marker.
pub fn server_argv_marker(session_dir: &str) -> String {
    format!("server --config /dev/fd/3 --tmp {session_dir}")
}

/// Whether any of `processes` (pid, command line) names `session_dir` as a
/// whole path argument: the test of a session's server running, whatever pid
/// its record claims. The launcher shell, the Appium server and its
/// host-death watcher all carry the directory in their argv from the moment
/// the server is spawned.
///
/// Any process of this user that names the directory counts, so a process
/// started for the purpose (or one tailing the log) makes the session look
/// running. That only keeps its port counted as in use — it can delay or
/// refuse a new session — and never makes anything be stopped.
pub fn session_server_running(processes: &[(u32, String)], session_dir: &str) -> bool {
    processes.iter().any(|(_, args)| names_path(args, session_dir))
}

/// Whether `args` contains `path` as a whole path or as the parent of one
/// (`…/d-1/appium` and `…/d-1/appium/appium.log`, never `…/d-12/appium`).
fn names_path(args: &str, path: &str) -> bool {
    args.match_indices(path).any(|(at, _)| {
        let before = &args[..at];
        let after = &args[at + path.len()..];
        (before.is_empty() || before.ends_with(' '))
            && (after.is_empty() || after.starts_with(' ') || after.starts_with('/'))
    })
}

/// How long one `ps` or `lsof` may take; one that takes longer is treated as
/// having answered nothing (unknown).
const TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Run `command` with stdin and stderr closed, answering its stdout if it
/// exits successfully within `timeout`; `None` when it cannot start, fails or
/// takes longer (then it is killed).
#[cfg(unix)]
fn stdout_within(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::io::Read;
    use wait_timeout::ChildExt;

    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = ah_process_output::spawn(command).ok()?;
    let mut stdout = child.stdout.take()?;
    // Read on a thread, so a long listing never fills the pipe and stalls the
    // child while this one waits.
    let reader = std::thread::Builder::new().name("ah-tool-stdout".into()).spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let Ok(reader) = reader else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    match child.wait_timeout(timeout) {
        Ok(Some(status)) if status.success() => reader.join().ok(),
        Ok(Some(_)) => {
            let _ = reader.join();
            None
        }
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            None
        }
    }
}

/// The pids among `processes` that run this session's Appium server itself
/// (their argv carries [`server_argv_marker`]), not its launcher or watcher.
pub fn server_pids_in_snapshot(processes: &[(u32, String)], session_dir: &str) -> Vec<u32> {
    let marker = server_argv_marker(session_dir);
    processes
        .iter()
        .filter(|(_, args)| names_path(args, &marker))
        .map(|(pid, _)| *pid)
        .collect()
}

/// A snapshot of this user's processes that can be trusted to be complete:
/// one that was read at all and that contains `own_pid` (this process). A
/// listing that failed (`ps` refused to start, say, with the uid at its
/// process limit) or came back partial is unknown, and every decision that
/// reads "not running" from it is skipped.
pub fn complete_snapshot(
    processes: Option<Vec<(u32, String)>>,
    own_pid: u32,
) -> Option<Vec<(u32, String)>> {
    processes.filter(|processes| processes.iter().any(|(pid, _)| *pid == own_pid))
}

/// Every process of this user, as (pid, command line with arguments joined by
/// spaces): `/proc` on Linux, `ps` elsewhere; `None` when the listing is not
/// known to be complete ([`complete_snapshot`]).
#[cfg(unix)]
pub fn processes_of_this_user() -> Option<Vec<(u32, String)>> {
    // SAFETY: geteuid cannot fail.
    let me = unsafe { libc::geteuid() };
    let processes = all_processes().map(|all| {
        all.into_iter()
            .filter(|(_, uid, _)| *uid == me)
            .map(|(pid, _, args)| (pid, args))
            .collect()
    });
    complete_snapshot(processes, std::process::id())
}

/// Every process, as (pid, real uid on Linux / effective uid elsewhere,
/// command line); `None` when the listing failed.
#[cfg(target_os = "linux")]
fn all_processes() -> Option<Vec<(u32, u32, String)>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let processes: Vec<(u32, u32, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let status = std::fs::read_to_string(entry.path().join("status")).ok()?;
            let uid = status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))?
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            Some((pid, uid, process_command_line(pid).unwrap_or_default()))
        })
        .collect();
    Some(processes)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn all_processes() -> Option<Vec<(u32, u32, String)>> {
    let out = stdout_within(
        std::process::Command::new("/bin/ps").args(["-axww", "-o", "pid=,uid=,args="]),
        TOOL_TIMEOUT,
    )?;
    let processes: Vec<(u32, u32, String)> = String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, rest) = line.split_once(char::is_whitespace)?;
            let rest = rest.trim_start();
            let (uid, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            Some((
                pid.parse().ok()?,
                uid.parse().ok()?,
                args.trim().to_string(),
            ))
        })
        .collect();
    Some(processes)
}

/// The largest server record [`read_record_file`] reads.
const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// How many record names (`*.appium.json`) one read of the metadata
/// directory accepts; more is treated as unknown.
pub const MAX_RECORD_ENTRIES: usize = 256;

/// The contents of the server record at `path`, only if it is a regular file
/// (opened without following a link and without blocking, then `fstat`ed), at
/// most [`MAX_RECORD_BYTES`] of it. A FIFO, a device, a link or anything else
/// planted under a record's name is refused, so no read can hang (SEC-764).
#[cfg(unix)]
pub fn read_record_file(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "skipping an unreadable Appium record");
            return None;
        }
    };
    if !file.metadata().is_ok_and(|meta| meta.file_type().is_file()) {
        tracing::warn!(path = %path.display(), "skipping an Appium record that is not a regular file");
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The server records in `dir`, as (file name, contents): regular
/// `*.appium.json` files only ([`read_record_file`]). `None` — unknown, so no
/// port may be chosen and nothing swept — when the directory cannot be read,
/// or holds more than [`MAX_RECORD_ENTRIES`] record names (other files do not
/// count), since a record left unread would make its port look free. A
/// missing directory holds no records.
#[cfg(unix)]
pub fn read_record_dir(dir: &Path) -> Option<Vec<(String, Vec<u8>)>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "cannot read the Appium records");
            return None;
        }
    };
    let mut records = Vec::new();
    let mut names = 0usize;
    for entry in entries {
        let Ok(entry) = entry else {
            return None;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".appium.json") {
            continue;
        }
        names += 1;
        if names > MAX_RECORD_ENTRIES {
            tracing::warn!(dir = %dir.display(), "too many Appium records to read them all");
            return None;
        }
        if let Some(bytes) = read_record_file(&entry.path()) {
            records.push((name, bytes));
        }
    }
    Some(records)
}

/// The command line of `pid`, arguments joined by spaces.
#[cfg(target_os = "linux")]
fn process_command_line(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = raw
        .split(|&byte| byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    (!args.is_empty()).then(|| args.join(" "))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_command_line(pid: u32) -> Option<String> {
    let out = stdout_within(
        std::process::Command::new("/bin/ps")
            .args(["-ww", "-o", "args=", "-p"])
            .arg(pid.to_string()),
        TOOL_TIMEOUT,
    )?;
    let args = String::from_utf8_lossy(&out).trim().to_string();
    (!args.is_empty()).then_some(args)
}

/// A record's `wdaPort`, kept only when it is a port of
/// [`RESERVED_WDA_PORTS`]; anything else (another port, a number beyond
/// `u16`, a non-number) reads as `None`.
fn reserved_wda_port_or_none<'de, D>(deserializer: D) -> Result<Option<u16>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(serde_json::Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| RESERVED_WDA_PORTS.contains(port)))
}

/// The WebDriverAgent ports held by the servers of sessions other than
/// `own_session_id`, from the session records `records` (file name, contents)
/// of the metadata directory: only `<session>.appium.json` files of another
/// session that parse and whose server `running` says runs. `running` is
/// asked by session id ([`session_server_running`] in production), never by
/// the record's pid, so a forged record cannot hold a port.
pub fn wda_ports_held_by_others(
    own_session_id: &str,
    records: impl IntoIterator<Item = (String, Vec<u8>)>,
    running: impl Fn(&str) -> bool,
) -> Vec<u16> {
    records
        .into_iter()
        .filter_map(|(name, bytes)| {
            let session_id = name.strip_suffix(".appium.json")?.to_string();
            let record = serde_json::from_slice::<AppiumServerRecord>(&bytes).ok()?;
            Some((session_id, record))
        })
        .filter(|(session_id, _)| session_id.as_str() != own_session_id)
        .filter(|(session_id, _)| running(session_id.as_str()))
        .filter_map(|(_, record)| record.wda_port)
        .collect()
}

/// Does `record` still name the server with pid `pid`? A start that failed
/// removes its record only then, so it never removes the record of a
/// replacement server saved in the meantime.
pub fn record_names_pid(record: Option<&AppiumServerRecord>, pid: u32) -> bool {
    record.is_some_and(|record| record.pid == pid)
}

/// Open (creating it `0600`, never through a link) and exclusively `flock`
/// the file at `path`, retrying for up to `timeout` while another process
/// holds it; the lock is released when the returned file is dropped.
#[cfg(unix)]
pub fn lock_exclusive(path: &Path, timeout: std::time::Duration) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open lock file {}", path.display()))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            std::io::ErrorKind::WouldBlock => {
                bail!(
                    "another Agent Harbor process has held {} for over {} s; try again",
                    path.display(),
                    timeout.as_secs()
                )
            }
            _ => return Err(error).with_context(|| format!("lock {}", path.display())),
        }
    }
}

/// Stop the WebDriverAgentMac left listening on TCP `port` by a server that
/// was killed or crashed (SEC-764), unless `held_by_others` (the ports other
/// live sessions' servers were given) names the port: then the listener is
/// another session's. Only a process of this user whose command names
/// WebDriverAgent is signalled ([`wda_pids_to_stop`]). SIGTERM, then SIGKILL
/// after 3 s. Best effort: it reports nothing.
#[cfg(unix)]
pub fn stop_wda_listeners(port: u16, held_by_others: &[u16]) {
    // SAFETY: getuid cannot fail.
    let me = unsafe { libc::getuid() };
    let candidates = if held_by_others.contains(&port) {
        Vec::new()
    } else {
        listening_pids(port)
    };
    let pids = wda_pids_to_stop(
        port,
        held_by_others,
        &candidates,
        process_owner_and_command,
        me,
    );
    // Each pid is signalled only through `validate_owned_pid`, pinned to the
    // start time it had when selected, so a pid reused in between is never hit.
    use ah_domain_types::owned_process::{
        process_start_time, signal_owned_pid, validate_owned_pid,
    };
    let pids: Vec<(u32, Option<u64>)> =
        pids.into_iter().map(|pid| (pid, process_start_time(pid))).collect();
    for &(pid, start) in &pids {
        let _ = signal_owned_pid(pid, start, libc::SIGTERM);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let alive = |&(pid, start): &(u32, Option<u64>)| validate_owned_pid(pid, start).is_ok();
    while pids.iter().any(alive) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    for &(pid, start) in pids.iter().filter(|entry| alive(entry)) {
        let _ = signal_owned_pid(pid, start, libc::SIGKILL);
    }
}

/// How many records of gone servers one sweep handles, so a sweep (which
/// holds the port lock) stays well inside the lock's 30 s timeout however
/// many records there are; the rest are left to the next sweep.
pub const GONE_RECORDS_PER_SWEEP: usize = 32;

/// The (session id, in-range WebDriverAgent port if any) of the session
/// records in `records` (file name, contents) whose server `running` says is
/// gone, at most [`GONE_RECORDS_PER_SWEEP`]: what a server stopped only by its
/// host-death watcher, or one that crashed, leaves behind (SEC-764). The
/// sweep stops each one's WebDriverAgent and removes the record. `running`
/// is asked by session id, never by the record's pid: a pid written into a
/// running session's record does not make it look gone.
pub fn gone_server_records(
    records: impl IntoIterator<Item = (String, Vec<u8>)>,
    running: impl Fn(&str) -> bool,
) -> Vec<(String, Option<u16>)> {
    records
        .into_iter()
        .filter_map(|(name, bytes)| {
            let session_id = name.strip_suffix(".appium.json")?.to_string();
            let record = serde_json::from_slice::<AppiumServerRecord>(&bytes).ok()?;
            (!running(session_id.as_str())).then_some((session_id, record.wda_port))
        })
        .take(GONE_RECORDS_PER_SWEEP)
        .collect()
}

/// Which of `candidates` (the pids listening on `port`) to stop: none when
/// another live session's server holds `port`; otherwise those `info` (owner
/// uid, command) attributes to `me` with a command naming WebDriverAgent (the
/// runner app, `WebDriverAgentRunner-Runner`), never pid 0, pid 1 or this
/// process, and never one whose owner or command is unknown.
fn wda_pids_to_stop(
    port: u16,
    held_by_others: &[u16],
    candidates: &[u32],
    info: impl Fn(u32) -> Option<(u32, String)>,
    me: u32,
) -> Vec<u32> {
    if held_by_others.contains(&port) {
        return Vec::new();
    }
    let own_pid = std::process::id();
    candidates
        .iter()
        .copied()
        .filter(|&pid| pid > 1 && pid != own_pid)
        .filter(|&pid| {
            info(pid).is_some_and(|(uid, command)| uid == me && command.contains("WebDriverAgent"))
        })
        .collect()
}

/// Pids `lsof` reports listening on TCP `port`.
#[cfg(unix)]
fn listening_pids(port: u16) -> Vec<u32> {
    let lsof = if cfg!(target_os = "macos") {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    // lsof exits 1 when nothing listens; either way, no output is no pids, and
    // a timeout stops nothing.
    let Some(out) = stdout_within(
        std::process::Command::new(lsof)
            .arg("-nP")
            .arg(format!("-iTCP:{port}"))
            .args(["-sTCP:LISTEN", "-t"]),
        TOOL_TIMEOUT,
    ) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// The (effective) uid owning `pid` and its command (full path on macOS),
/// from `ps`.
#[cfg(unix)]
fn process_owner_and_command(pid: u32) -> Option<(u32, String)> {
    let out = stdout_within(
        std::process::Command::new("/bin/ps")
            .args(["-o", "uid=,comm=", "-p"])
            .arg(pid.to_string()),
        TOOL_TIMEOUT,
    )?;
    let line = String::from_utf8_lossy(&out).trim().to_string();
    let (uid, command) = line.split_once(char::is_whitespace)?;
    Some((uid.parse().ok()?, command.trim().to_string()))
}

/// The `alwaysMatch` capabilities of a Mac2 `POST /session`, bound to
/// `bundle_id` when one is given.
///
/// They never carry `appium:systemPort` (SEC-764): WebDriverAgentMac's port is
/// the server's default capability, written at its start
/// ([`server_config`]). The Mac2 driver restarts WebDriverAgent on
/// whatever port a session asks for, so a client that read the port back from
/// the session's record (a file) could be steered off the reserved range.
///
/// `noReset`/`skipAppKill` keep the driver from restarting or terminating the
/// target: a current-user session attaches to the application the operator (or
/// the test) already launched.
pub fn mac2_session_capabilities(bundle_id: Option<&str>) -> serde_json::Value {
    let mut always_match = serde_json::json!({
        "platformName": "mac",
        "appium:automationName": "Mac2",
        "appium:noReset": true,
        "appium:skipAppKill": true,
    });
    if let Some(bundle_id) = bundle_id {
        always_match["appium:bundleId"] = serde_json::Value::String(bundle_id.to_string());
    }
    always_match
}

/// A fresh secret base path: `/ah-` and 64 hex digits (256 bits from the OS
/// random source).
pub fn new_base_path() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("/ah-{hex}")
}

/// An endpoint split into what Appium is configured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
    /// The base path, `None` when the endpoint names none (an endpoint that
    /// still has to be given a secret).
    pub base_path: Option<String>,
}

/// Split `endpoint` into host, port and base path.
pub fn parse_endpoint(endpoint: &str) -> Result<ServerAddress> {
    let url =
        url::Url::parse(endpoint).with_context(|| format!("parse Appium endpoint {endpoint}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("Appium endpoint is missing a host: {endpoint}"))?
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("Appium endpoint is missing a port: {endpoint}"))?;
    let path = url.path().trim_end_matches('/');
    Ok(ServerAddress {
        host,
        port,
        base_path: (!path.is_empty()).then(|| path.to_string()),
    })
}

/// Refuse an address the macOS `start_server` must not listen on: one off loopback,
/// or a port outside [`RESERVED_APPIUM_PORTS`], the
/// range the agent sandbox denies (SEC-764).
pub fn check_server_address(session_id: &str, address: &ServerAddress) -> Result<()> {
    if address.host != "127.0.0.1" && address.host != "localhost" && address.host != "::1" {
        bail!(
            "refusing to start an Appium server for desktop session {session_id} on {}: \
             it drives the operator's login session and must listen on loopback only",
            address.host
        );
    }
    if !RESERVED_APPIUM_PORTS.contains(&address.port) {
        bail!(
            "refusing to start an Appium server for desktop session {session_id} on port {}: \
             it drives the operator's login session and must listen on a port in {}-{}, \
             the range the agent sandbox denies",
            address.port,
            RESERVED_APPIUM_PORTS.start(),
            RESERVED_APPIUM_PORTS.end()
        );
    }
    Ok(())
}

/// `origin` with `base_path` appended: the endpoint a client must use.
pub fn endpoint_with_base_path(address: &ServerAddress, base_path: &str) -> String {
    format!("http://{}:{}{}", address.host, address.port, base_path)
}

/// `endpoint` without its path, for messages: the base path is the
/// credential, and a message may be shown, logged or pasted.
pub fn redacted_endpoint(endpoint: &str) -> String {
    match parse_endpoint(endpoint) {
        Ok(address) => format!(
            "http://{}:{}{}",
            address.host,
            address.port,
            if address.base_path.is_some() {
                "/<secret>"
            } else {
                ""
            }
        ),
        Err(_) => "<unparseable endpoint>".to_string(),
    }
}

/// Create `dir` (`0700`; its parent must exist), or verify an existing one:
/// a real directory (`lstat`) owned by this user with no group or other
/// access. Anything else is refused, never used
/// ([`ah_domain_types::private_dir::ensure_private_dir`]).
#[cfg(unix)]
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    ah_domain_types::private_dir::ensure_private_dir(dir)
        .with_context(|| format!("private directory {}", dir.display()))
}

/// Create `path` exclusively, `0600`, never through a link, holding
/// `contents` ([`ah_domain_types::private_dir::write_new_private_file`]).
#[cfg(unix)]
pub fn write_new_private_file(path: &Path, contents: &[u8]) -> Result<()> {
    ah_domain_types::private_dir::write_new_private_file(path, contents)
        .with_context(|| format!("create {}", path.display()))
}

/// The Appium config that carries the server's address and secret base path.
///
/// It never touches the disk: [`spawn_guarded`] hands it to Appium through a
/// pipe that Appium reads once at start (`--config /dev/fd/3`), so there is no
/// config file anyone could read or swap (SEC-764). Appium's loader (lilconfig)
/// picks the JSON loader for a path without an extension, as `/dev/fd/3` is.
///
/// `wda_port`, when given, becomes the server's `appium:systemPort` default
/// capability: every Mac2 session the server creates then starts
/// WebDriverAgentMac on that port rather than on 10100 (SEC-764), whatever
/// client asked for the session.
pub fn server_config(
    address: &ServerAddress,
    base_path: &str,
    wda_port: Option<u16>,
) -> serde_json::Value {
    let mut config = serde_json::json!({
        "server": {
            "address": address.host,
            "port": address.port,
            "base-path": base_path,
            "log-level": "info",
        }
    });
    // Only a reserved port is ever written (SEC-764).
    if let Some(wda_port) = wda_port.filter(|port| RESERVED_WDA_PORTS.contains(port)) {
        config["server"]["default-capabilities"] =
            serde_json::json!({ "appium:systemPort": wda_port });
    }
    config
}

/// The largest config [`config_pipe`] accepts: well inside the smallest pipe
/// buffer, so writing it whole never waits for a reader.
const MAX_CONFIG_BYTES: usize = 4096;

/// A pipe already holding `config` and closed for writing: its read end,
/// close-on-exec until it becomes the launcher's stdin.
#[cfg(unix)]
fn config_pipe(config: &[u8]) -> Result<std::os::fd::OwnedFd> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    if config.len() > MAX_CONFIG_BYTES {
        bail!(
            "the Appium config is {} bytes, over {MAX_CONFIG_BYTES}",
            config.len()
        );
    }
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` is a writable array of two descriptors, as pipe(2) needs.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("create the Appium config pipe");
    }
    // SAFETY: pipe(2) just returned these two descriptors; nothing else owns them.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    // macOS has no pipe2(2), so close-on-exec is set just after: a child
    // another thread spawns in that window inherits the descriptors. It gets
    // at most a copy of the config pipe, which holds the config only until
    // Appium has read it; the window is a few instructions wide.
    for fd in [&read, &write] {
        // SAFETY: a valid descriptor owned above; F_SETFD only sets its flags.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("configure the Appium config pipe");
        }
    }
    // Non-blocking, so a config the pipe cannot hold fails at once instead of
    // waiting for a reader that does not exist yet.
    // SAFETY: a valid descriptor owned above; F_SETFL only sets its status flags.
    if unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
        return Err(std::io::Error::last_os_error()).context("configure the Appium config pipe");
    }
    let mut writer = std::fs::File::from(write);
    writer.write_all(config).context("write the Appium config into its pipe")?;
    drop(writer);
    Ok(read)
}

/// Open the server's log for appending, creating it `0600` (Appium writes its
/// base path into it).
#[cfg(unix)]
pub fn open_private_log(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open Appium log {}", path.display()))?;
    // An existing log from before this rule may be wider; narrow it.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restrict Appium log {}", path.display()))?;
    Ok(file)
}

/// The launcher script: run Appium in the background with the config it reads
/// from its stdin (moved to descriptor 3, `--config /dev/fd/3`) and the
/// config's own address and port repeated on its command line, leave a
/// watcher that stops it once the host process is gone, and print Appium's
/// pid.
///
/// `$0` the Appium executable, `$1` the session's private Appium directory
/// (Appium's `--tmp`, and the marker by which the session's server is
/// recognised in a process listing), `$2` the log, `$3` the pid of the
/// process whose life bounds the server, `$4` and `$5` the address and port
/// to listen on. Only Appium keeps descriptor 3. The watcher compares the host's
/// start time (`ps -o lstart=`) on every tick, so a pid reused by an unrelated
/// process does not keep the server alive. If the host is already gone when
/// the watcher starts, the server is stopped at once. The watcher ends with
/// the server: it never signals a pid after Appium itself has exited.
const GUARDED_LAUNCHER: &str = r#"exec 3<&0 </dev/null
"$0" server --config /dev/fd/3 --tmp "$1" --address "$4" --port "$5" </dev/null >>"$2" 2>&1 &
apid=$!
exec 3<&-
(
  start=$(ps -o lstart= -p "$3" 2>/dev/null)
  while kill -0 "$apid" 2>/dev/null; do
    if [ -z "$start" ] || [ "$(ps -o lstart= -p "$3" 2>/dev/null)" != "$start" ]; then
      kill "$apid" 2>/dev/null
      exit 0
    fi
    sleep 1
  done
) </dev/null >/dev/null 2>&1 &
printf %s "$apid""#;

/// The address and port `config` ([`server_config`]) tells Appium to listen
/// on. [`spawn_guarded`] also passes them on Appium's command line, so an
/// Appium that read no config from its pipe still listens there, never on its
/// default `0.0.0.0:4723` (SEC-764). Neither is secret; the base path is
/// never taken from here.
pub fn config_listen_address(config: &serde_json::Value) -> Result<(String, u16)> {
    let server = &config["server"];
    let host = server["address"]
        .as_str()
        .ok_or_else(|| anyhow!("the Appium config names no server address"))?;
    let port = server["port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .ok_or_else(|| anyhow!("the Appium config names no server port"))?;
    Ok((host.to_string(), port))
}

/// Start `appium` detached, configured by `config` (handed over through a
/// pipe, never a file: [`server_config`]; its address and port also on the
/// command line, [`config_listen_address`]), with `dir` (the session's private
/// Appium directory) as its `--tmp`, logging to `log`, and bounded by the life
/// of process `host_pid`; return Appium's pid.
///
/// Detached through a launcher shell that exits at once, so the server and its
/// watcher are reparented away from the caller (the reason is on
/// `super::macos_appium::start_server`). The launcher leads its own process
/// group, so a Ctrl-C in the shell that created the session does not reach
/// them.
#[cfg(unix)]
pub fn spawn_guarded(
    appium: &Path,
    config: &serde_json::Value,
    dir: &Path,
    log: &Path,
    host_pid: u32,
) -> Result<u32> {
    use ah_process_output::ReliableOutput;
    use std::os::unix::process::CommandExt;

    if host_pid <= 1 {
        bail!("refusing to bound an Appium server by pid {host_pid}");
    }
    let (host, port) = config_listen_address(config)?;
    ensure_private_dir(dir)?;
    // Create (or narrow) the log before the shell appends to it.
    drop(open_private_log(log)?);
    let config = config_pipe(&serde_json::to_vec(config)?)?;

    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(GUARDED_LAUNCHER)
        .arg(appium)
        .arg(dir)
        .arg(log)
        .arg(host_pid.to_string())
        .arg(host)
        .arg(port.to_string())
        .stdin(Stdio::from(config))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.process_group(0);

    let launcher = command
        .reliable_output()
        .with_context(|| format!("spawn Appium server from {}", appium.display()))?;
    if !launcher.status.success() {
        bail!(
            "the Appium launcher shell exited with {}: {}",
            launcher.status,
            String::from_utf8_lossy(&launcher.stderr).trim()
        );
    }
    String::from_utf8_lossy(&launcher.stdout).trim().parse().with_context(|| {
        format!(
            "the Appium launcher shell did not report a pid (stdout {:?}, stderr {:?})",
            String::from_utf8_lossy(&launcher.stdout),
            String::from_utf8_lossy(&launcher.stderr)
        )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    /// SEC-764: the server listens only on loopback and only on a port the
    /// agent sandbox denies; a user `--endpoint` or a recorded one with any
    /// other port is refused.
    #[test]
    fn the_server_address_must_be_loopback_and_reserved() {
        let check =
            |endpoint: &str| check_server_address("d-1", &parse_endpoint(endpoint).unwrap());
        for port in [*RESERVED_APPIUM_PORTS.start(), *RESERVED_APPIUM_PORTS.end()] {
            assert!(
                check(&format!("http://127.0.0.1:{port}/ah-x")).is_ok(),
                "{port}"
            );
            assert!(check(&format!("http://localhost:{port}")).is_ok(), "{port}");
        }
        for endpoint in [
            "http://127.0.0.1:4723",
            "http://127.0.0.1:47229",
            "http://127.0.0.1:47246",
            "http://localhost:10100",
        ] {
            let error = check(endpoint).unwrap_err().to_string();
            assert!(error.contains("47230-47245"), "{endpoint}: {error}");
        }
        assert!(check("http://0.0.0.0:47230").is_err());
        assert!(check("http://192.168.1.2:47230").is_err());
    }

    fn alive(pid: u32) -> bool {
        // A zombie still answers signal 0; the processes here are reparented
        // away from the test, so they are reaped by init, not left as ours.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    fn wait_gone(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        !alive(pid)
    }

    /// A detached `sleep` standing in for the lifecycle host: its life bounds
    /// the server. Reparented away (the shell backgrounds it and exits), so
    /// killing it does not leave a zombie of ours answering signal 0.
    fn detached_sleep(seconds: u32) -> u32 {
        use ah_process_output::ReliableOutput;
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(
                "sleep {seconds} </dev/null >/dev/null 2>&1 & echo $!"
            ))
            .reliable_output()
            .expect("spawn a detached sleep");
        String::from_utf8_lossy(&out.stdout).trim().parse().expect("its pid")
    }

    /// A stand-in Appium: records its argv and the config it read from its
    /// `--config` (descriptor 3, as Appium does), then runs until signalled,
    /// like the server.
    fn fake_appium(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("fake-appium");
        std::fs::write(
            &path,
            "#!/bin/sh\nhere=$(dirname \"$0\")\ncat \"$3\" > \"$here/config-read\"\n\
             printf '%s\\n' \"$@\" > \"$here/argv\"\nexec sleep 300\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn kill_quietly(pid: u32) {
        if pid > 1 {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
    }

    /// SEC-498: a server whose lifecycle host dies without running its teardown
    /// (SIGKILL) must not keep serving the operator's login session. At the
    /// base the server was detached with nothing watching the host, and lived
    /// on indefinitely.
    #[test]
    fn the_server_stops_when_its_host_dies_without_teardown() {
        let dir = tempfile::tempdir().unwrap();
        let appium = fake_appium(dir.path());
        let private = dir.path().join("private");
        ensure_private_dir(&private).unwrap();
        let address = ServerAddress {
            host: "127.0.0.1".into(),
            port: *RESERVED_APPIUM_PORTS.start(),
            base_path: None,
        };
        let config = server_config(&address, &new_base_path(), None);
        let host = detached_sleep(300);
        let server = spawn_guarded(
            &appium,
            &config,
            &private,
            &private.join("appium.log"),
            host,
        )
        .unwrap();

        // Control: while the host lives, the server keeps running.
        std::thread::sleep(Duration::from_millis(2500));
        let up_with_host = alive(server);

        kill_quietly(host);
        let stopped = wait_gone(server, Duration::from_secs(10));
        kill_quietly(server);

        assert!(
            up_with_host,
            "the guard stopped the server while its host was alive"
        );
        assert!(
            stopped,
            "the Appium server outlived its SIGKILLed lifecycle host"
        );
    }

    /// The secret base path reaches Appium only through a pipe (SEC-498,
    /// SEC-764): argv (readable by other users with `ps`) names
    /// `--config /dev/fd/3`, never the path, and no config file is written
    /// anywhere — the session's directory holds only the log. The address and
    /// port are in argv too, so an Appium that read no config still listens on
    /// the reserved loopback port (SEC-764).
    #[test]
    fn the_base_path_travels_in_a_pipe_not_in_argv_nor_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let appium = fake_appium(dir.path());
        let private = dir.path().join("private");
        ensure_private_dir(&private).unwrap();
        let base = new_base_path();
        let address = ServerAddress {
            host: "127.0.0.1".into(),
            port: 47231,
            base_path: None,
        };
        let config = server_config(&address, &base, Some(47252));
        let host = detached_sleep(60);
        let server = spawn_guarded(
            &appium,
            &config,
            &private,
            &private.join("appium.log"),
            host,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.path().join("argv").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap_or_default();
        let read = std::fs::read(dir.path().join("config-read")).unwrap_or_default();
        kill_quietly(server);
        kill_quietly(host);

        assert!(
            argv.contains("--config\n/dev/fd/3\n"),
            "Appium was not given its config through the pipe: {argv}"
        );
        assert!(
            argv.contains("--address\n127.0.0.1\n--port\n47231\n"),
            "Appium was not given its address and port in argv: {argv}"
        );
        assert!(
            !argv.contains(&base),
            "the secret base path is in argv: {argv}"
        );
        let parsed: serde_json::Value = serde_json::from_slice(&read)
            .unwrap_or_else(|e| panic!("Appium read no config from the pipe ({e}): {read:?}"));
        assert_eq!(parsed["server"]["base-path"], base.as_str());
        assert_eq!(parsed["server"]["port"], 47231);
        assert_eq!(
            parsed["server"]["default-capabilities"]["appium:systemPort"],
            47252
        );
        let left: Vec<_> = std::fs::read_dir(&private)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            left,
            vec!["appium.log".to_string()],
            "something besides the log was written beside the server"
        );
        let log = std::fs::symlink_metadata(private.join("appium.log")).unwrap();
        assert_eq!(
            log.permissions().mode() & 0o777,
            0o600,
            "the log carries the path"
        );
    }

    /// `GET path` over plain HTTP/1.0 to 127.0.0.1:`port`, returning the
    /// status code (0 when nothing answers).
    fn http_status(port: u16, method: &str, path: &str) -> u16 {
        use std::io::Read;
        let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
            return 0;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let body = if method == "POST" { "{}" } else { "" };
        let request = format!(
            "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if stream.write_all(request.as_bytes()).is_err() {
            return 0;
        }
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        response
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    /// SEC-498 against the real server: Appium launched the way a session launches
    /// it answers WebDriver only under the secret base path. Without the path,
    /// `/status` and `POST /session` are 404 — at the base the same server
    /// answered both on the bare origin, to any local process.
    ///
    /// Needs a real Appium: run with `AH_TEST_APPIUM_BIN=<appium> cargo test
    /// ... -- --ignored a_real_appium` (the flake's `appium` package works; no
    /// platform driver is needed for these routes).
    #[test]
    #[ignore = "needs a real Appium binary in AH_TEST_APPIUM_BIN"]
    fn a_real_appium_answers_only_under_its_secret_base_path() {
        let appium = std::path::PathBuf::from(
            std::env::var_os("AH_TEST_APPIUM_BIN").expect("AH_TEST_APPIUM_BIN names an Appium"),
        );
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        let endpoint = allocate_reserved_endpoint().unwrap();
        let address = parse_endpoint(&endpoint).unwrap();
        let base = new_base_path();
        let config = server_config(&address, &base, None);
        let host = detached_sleep(300);
        let server = spawn_guarded(
            &appium,
            &config,
            &private,
            &private.join("appium.log"),
            host,
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(90);
        let mut with_secret = 0;
        while Instant::now() < deadline {
            with_secret = http_status(address.port, "GET", &format!("{base}/status"));
            if with_secret == 200 {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let bare_status = http_status(address.port, "GET", "/status");
        let bare_session = http_status(address.port, "POST", "/session");
        let wrong_secret = http_status(address.port, "GET", &format!("{}/status", new_base_path()));
        kill_quietly(host);
        let stopped = wait_gone(server, Duration::from_secs(15));
        kill_quietly(server);

        // The refusals first: with no base path configured (the base's
        // launch), the bare origin answers and these are what fail.
        assert_eq!(bare_status, 404, "GET /status answered without the secret");
        assert_eq!(
            bare_session, 404,
            "POST /session answered without the secret"
        );
        assert_eq!(wrong_secret, 404, "a different secret was accepted");
        assert_eq!(
            with_secret, 200,
            "control: the server answers under its base path"
        );
        assert!(stopped, "the real Appium outlived its host");
    }

    /// Every loopback TCP listener of this user: (pid, command, address, port),
    /// from `lsof` with full command names.
    #[cfg(target_os = "macos")]
    fn tcp_listeners_of_this_user() -> Vec<(u32, String, String, u16)> {
        use ah_process_output::ReliableOutput;
        let uid = unsafe { libc::getuid() };
        let out = std::process::Command::new("lsof")
            .args(["-nP", "+c", "0", "-a", "-iTCP", "-sTCP:LISTEN", "-u"])
            .arg(uid.to_string())
            .args(["-F", "pcn"])
            .reliable_output()
            .expect("run lsof");
        let mut listeners = Vec::new();
        let (mut pid, mut command) = (0u32, String::new());
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let (tag, value) = line.split_at(line.len().min(1));
            match tag {
                "p" => pid = value.parse().unwrap_or(0),
                "c" => command = value.to_string(),
                "n" => {
                    let parsed = value
                        .rsplit_once(':')
                        .and_then(|(address, port)| Some((address, port.parse::<u16>().ok()?)));
                    if let Some((address, port)) = parsed {
                        listeners.push((pid, command.clone(), address.to_string(), port));
                    }
                }
                _ => {}
            }
        }
        listeners
    }

    /// What `/usr/bin/automationmodetool` reports when macOS Automation Mode
    /// still needs interactive authentication (`None` when it does not, or the
    /// tool cannot run). While it does, the WebDriverAgentMac XCTest runner
    /// cannot enable automation mode: its `xcodebuild` exits with 65 before it
    /// listens, so no Mac2 session can open on this host. The operator lifts it
    /// once with `sudo automationmodetool enable-automationmode-without-authentication`.
    #[cfg(target_os = "macos")]
    fn automation_mode_needs_authentication() -> Option<String> {
        let out = std::process::Command::new("/usr/bin/automationmodetool").output().ok()?;
        let report = String::from_utf8_lossy(&out.stdout).to_string();
        (!report.contains("DOES NOT REQUIRE user authentication")).then_some(report)
    }

    /// SEC-764 against a real Mac2 session: WebDriverAgentMac, started for a
    /// session of a server launched the way a desktop session launches it,
    /// listens only on the port of [`RESERVED_WDA_PORTS`] the server was given
    /// (every TCP listener of every WebDriverAgent process is checked, so a
    /// listener anywhere else fails), only on loopback, never on the driver's
    /// default 10100, and stops when the server does. The session is created
    /// without `appium:systemPort`, so the server's default capability alone
    /// must place it. At the base WebDriverAgent listened on 10100.
    ///
    /// Needs a macOS GUI login with Accessibility granted, Automation Mode
    /// enabled without authentication, Xcode, and an Appium
    /// with the Mac2 driver: `AH_TEST_APPIUM_BIN=<appium> cargo test ... --
    /// --ignored a_real_mac2_session` (the flake's `appium` launcher works).
    /// The first run builds WebDriverAgent (~90 s).
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "needs a macOS GUI session, Xcode and a real Appium with Mac2 in AH_TEST_APPIUM_BIN"]
    async fn a_real_mac2_session_runs_webdriveragent_only_on_its_reserved_port() {
        use super::super::macos_appium::Mac2Client;

        let appium = std::path::PathBuf::from(
            std::env::var_os("AH_TEST_APPIUM_BIN").expect("AH_TEST_APPIUM_BIN names an Appium"),
        );
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", MAC2_DEFAULT_SYSTEM_PORT)).is_err(),
            "precondition: something already listens on {MAC2_DEFAULT_SYSTEM_PORT}; stop it first"
        );
        // Without the grant the test cannot run; it must fail, never pass.
        // macOS attributes the grant to the responsible app (the terminal or
        // IDE that launched the test), which this check also reflects.
        if !super::super::macos_substrate::is_trusted(false) {
            panic!(
                "NOT RUN: precondition: Accessibility not granted to {}; grant it to \
                 the app that runs this test in System Settings > Privacy & Security",
                std::env::current_exe()
                    .map(|exe| exe.display().to_string())
                    .unwrap_or_else(|_| "this test process".into())
            );
        }
        if let Some(report) = automation_mode_needs_authentication() {
            panic!(
                "NOT RUN: precondition: Automation Mode requires authentication, so \
                 WebDriverAgentMac cannot start (its xcodebuild exits with 65); the operator \
                 runs `sudo automationmodetool enable-automationmode-without-authentication`. \
                 automationmodetool reported:\n{report}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        let address = parse_endpoint(&allocate_reserved_endpoint().unwrap()).unwrap();
        let base = new_base_path();
        let wda = allocate_wda_port(&[]).unwrap();
        let mut config = server_config(&address, &base, Some(wda));
        // Test only: have the Mac2 driver copy xcodebuild's output into the
        // Appium log (it drops it by default), so a WebDriverAgentMac that
        // fails to start shows xcodebuild's own reason in the failure message.
        config["server"]["default-capabilities"]["appium:showServerLogs"] = serde_json::json!(true);
        // The driver logs xcodebuild's lines (`[xcodebuild] …`) at debug level.
        config["server"]["log-level"] = serde_json::json!("debug");
        let host = detached_sleep(900);
        let server = spawn_guarded(
            &appium,
            &config,
            &private,
            &private.join("appium.log"),
            host,
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline
            && http_status(address.port, "GET", &format!("{base}/status")) != 200
        {
            std::thread::sleep(Duration::from_millis(500));
        }
        let client = Mac2Client::new(&endpoint_with_base_path(&address, &base));
        let session = client.create_session(None).await;

        let listeners = tcp_listeners_of_this_user();
        let wda_pids: std::collections::BTreeSet<u32> = listeners
            .iter()
            .filter(|(_, command, _, port)| {
                command.contains("WebDriverAgent")
                    || *port == wda
                    || *port == MAC2_DEFAULT_SYSTEM_PORT
            })
            .map(|(pid, ..)| *pid)
            .filter(|pid| *pid != server)
            .collect();
        let wda_listeners: Vec<_> =
            listeners.iter().filter(|(pid, ..)| wda_pids.contains(pid)).cloned().collect();
        let default_open =
            std::net::TcpStream::connect(("127.0.0.1", MAC2_DEFAULT_SYSTEM_PORT)).is_ok();

        if let Ok(id) = &session {
            client.delete_session(id).await;
        }
        kill_quietly(host);
        let stopped = wait_gone(server, Duration::from_secs(30));
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && std::net::TcpStream::connect(("127.0.0.1", wda)).is_ok()
        {
            std::thread::sleep(Duration::from_millis(250));
        }
        let wda_open_after = std::net::TcpStream::connect(("127.0.0.1", wda)).is_ok();
        kill_quietly(server);

        let log = std::fs::read_to_string(private.join("appium.log")).unwrap_or_default();
        let tail: String = log.lines().rev().take(40).collect::<Vec<_>>().join("\n");
        let id = session.unwrap_or_else(|e| {
            let error = format!("{e:#}");
            // NOT RUN only when xcodebuild's own output (the driver's
            // `[xcodebuild]` lines, logged through `showServerLogs`) or the
            // error carries one of XCTest's exact permission failures; any
            // other failure to open a session is a real failure.
            const PERMISSION_FAILURES: [&str; 4] = [
                "Not authorized to perform UI testing",
                "Timed out while enabling automation mode",
                "Failed to enable automation mode",
                "Not authorized to send Apple events",
            ];
            let xcodebuild_lines = log.lines().filter(|line| line.contains("[xcodebuild]"));
            if let Some(line) = xcodebuild_lines
                .chain(error.lines())
                .find(|line| PERMISSION_FAILURES.iter().any(|cause| line.contains(cause)))
            {
                panic!(
                    "NOT RUN: xcodebuild reported a permission cause: {}\nerror: {error}\n\
                     Appium log tail:\n{tail}",
                    line.trim()
                );
            }
            panic!("control: a Mac2 session opens: {error}\nAppium log tail:\n{tail}")
        });
        assert!(!id.is_empty());
        assert!(
            !wda_listeners.is_empty(),
            "control: no WebDriverAgent listener found; listeners: {listeners:?}"
        );
        for (pid, command, addr, port) in &wda_listeners {
            assert!(
                RESERVED_WDA_PORTS.contains(port) && *port == wda,
                "WebDriverAgent ({command}, pid {pid}) listens on {addr}:{port}, outside its \
                 reserved port {wda}: {wda_listeners:?}"
            );
            assert!(
                addr == "127.0.0.1" || addr == "[::1]" || addr == "localhost",
                "WebDriverAgent ({command}, pid {pid}) listens beyond loopback on {addr}:{port}"
            );
        }
        assert!(
            !default_open,
            "something listens on WebDriverAgent's default port {MAC2_DEFAULT_SYSTEM_PORT}"
        );
        assert!(stopped, "the real Appium outlived its host");
        assert!(
            !wda_open_after,
            "WebDriverAgent kept listening on {wda} after its Appium server stopped"
        );
    }

    #[test]
    fn base_paths_are_long_random_and_distinct() {
        let a = new_base_path();
        let b = new_base_path();
        assert_ne!(a, b);
        assert!(a.starts_with("/ah-") && a.len() == 4 + 64, "{a}");
        assert!(a[4..].bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn endpoints_round_trip_and_redact_the_secret() {
        let origin = parse_endpoint("http://127.0.0.1:47230").unwrap();
        assert_eq!(origin.base_path, None);
        let with = endpoint_with_base_path(&origin, "/ah-abc");
        assert_eq!(with, "http://127.0.0.1:47230/ah-abc");
        let parsed = parse_endpoint(&with).unwrap();
        assert_eq!(parsed.base_path.as_deref(), Some("/ah-abc"));
        assert_eq!(parsed.port, 47230);
        let shown = redacted_endpoint(&with);
        assert!(!shown.contains("abc"), "{shown}");
        assert_eq!(
            redacted_endpoint("http://127.0.0.1:47230"),
            "http://127.0.0.1:47230"
        );
    }

    /// The allocators hand out only reserved ports, which is what lets the
    /// sandbox deny them all; the denied list covers both ranges and
    /// WebDriverAgent's default port (SEC-764).
    #[test]
    fn servers_listen_only_on_ports_the_sandbox_denies() {
        let endpoint = allocate_reserved_endpoint().unwrap();
        let port = parse_endpoint(&endpoint).unwrap().port;
        assert!(RESERVED_APPIUM_PORTS.contains(&port), "{endpoint}");
        let wda = allocate_wda_port(&[]).unwrap();
        assert!(RESERVED_WDA_PORTS.contains(&wda), "{wda}");
        let denied = sandbox_denied_loopback_ports();
        assert!(denied.contains(&port));
        assert!(denied.contains(&wda));
        assert!(RESERVED_APPIUM_PORTS.clone().all(|p| denied.contains(&p)));
        assert!(
            RESERVED_WDA_PORTS.clone().all(|p| denied.contains(&p)),
            "a WebDriverAgent port is missing from the sandbox's deny list: {denied:?}"
        );
        assert!(denied.contains(&MAC2_DEFAULT_SYSTEM_PORT));
        assert!(
            !RESERVED_WDA_PORTS.contains(&MAC2_DEFAULT_SYSTEM_PORT)
                && RESERVED_APPIUM_PORTS.end() < RESERVED_WDA_PORTS.start(),
            "the ranges overlap each other or the default"
        );
    }

    /// SEC-764: the WebDriverAgent picker offers the probe only ports of the
    /// reserved range, returns only those, and varies its answer (a fixed
    /// port, like the driver's 10100, would be predictable).
    #[test]
    fn the_wda_picker_stays_in_its_range_and_is_random() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            let mut offered = Vec::new();
            let port = pick_random_port(&RESERVED_WDA_PORTS, |p| {
                offered.push(p);
                true
            })
            .unwrap();
            assert!(RESERVED_WDA_PORTS.contains(&port), "{port}");
            assert!(
                offered.iter().all(|p| RESERVED_WDA_PORTS.contains(p)),
                "probed outside the range: {offered:?}"
            );
            seen.insert(port);
        }
        assert!(
            seen.len() > 1,
            "200 picks all returned {seen:?}: the order is not random"
        );
        // Only the one usable port is ever returned.
        let only = *RESERVED_WDA_PORTS.start() + 7;
        assert_eq!(
            pick_random_port(&RESERVED_WDA_PORTS, |p| p == only),
            Some(only)
        );
    }

    /// SEC-764: a session request never names WebDriverAgent's port; the
    /// server's default capability places it. A request that did would make
    /// the Mac2 driver restart WebDriverAgent on that port.
    #[test]
    fn a_mac2_session_never_asks_for_a_wda_port() {
        for bundle in [None, Some("com.apple.Terminal")] {
            let caps = mac2_session_capabilities(bundle);
            assert!(caps.get("appium:systemPort").is_none(), "{caps}");
            assert_eq!(caps["appium:automationName"], "Mac2");
        }
        assert_eq!(
            mac2_session_capabilities(Some("com.apple.Terminal"))["appium:bundleId"],
            "com.apple.Terminal"
        );
    }

    /// SEC-764: the ports other sessions hold come only from other sessions'
    /// records that parse and whose server is alive.
    #[test]
    fn wda_ports_held_by_others_skips_own_dead_and_unparseable_records() {
        let record = |pid: u32, port: Option<u16>| {
            serde_json::to_vec(&AppiumServerRecord {
                pid,
                endpoint: "http://127.0.0.1:47230/ah-x".into(),
                restart_count: 0,
                wda_port: port,
                pid_start_time: None,
            })
            .unwrap()
        };
        let records = vec![
            ("own.appium.json".to_string(), record(10, Some(47250))),
            ("live.appium.json".to_string(), record(11, Some(47251))),
            ("dead.appium.json".to_string(), record(12, Some(47252))),
            ("old.appium.json".to_string(), record(13, None)),
            ("broken.appium.json".to_string(), b"{not json".to_vec()),
            ("other.json".to_string(), record(14, Some(47254))),
        ];
        // Running is judged by session, not by the record's pid: "dead"
        // claims a live-looking pid but its session runs nothing.
        let ports = wda_ports_held_by_others("own", records, |session| session != "dead");
        assert_eq!(ports, vec![47251]);
    }

    /// A record written before SEC-764 has no `wdaPort` and still loads; one
    /// without a port does not write the key.
    #[test]
    fn a_record_without_a_wda_port_still_loads() {
        let old: AppiumServerRecord = serde_json::from_str(
            r#"{"pid":42,"endpoint":"http://127.0.0.1:47230/ah-x","restartCount":1}"#,
        )
        .unwrap();
        assert_eq!(old.wda_port, None);
        assert_eq!(old.pid, 42);
        assert!(!serde_json::to_string(&old).unwrap().contains("wdaPort"));
        let new: AppiumServerRecord =
            serde_json::from_str(r#"{"pid":42,"endpoint":"e","restartCount":0,"wdaPort":47255}"#)
                .unwrap();
        assert_eq!(new.wda_port, Some(47255));
    }

    /// Only this user's WebDriverAgent processes are signalled, never pid 0/1
    /// or ourselves, and nothing at all on a port another live session holds.
    #[test]
    fn only_this_users_webdriveragent_is_stopped() {
        let me = 501;
        let own = std::process::id();
        let runner = "/Users/u/Library/Developer/Xcode/DerivedData/WebDriverAgentMac-x/Build/\
                      Products/Debug/WebDriverAgentRunner-Runner.app/Contents/MacOS/\
                      WebDriverAgentRunner-Runner";
        let info = |pid: u32| match pid {
            0 | 1 | 100 | 101 => Some((me, runner.to_string())),
            102 => Some((me, "/usr/bin/python3".to_string())),
            200 => Some((0, runner.to_string())),
            _ if pid == own => Some((me, runner.to_string())),
            _ => None,
        };
        let candidates = [0, 1, 100, 101, 102, 200, 300, own];
        assert_eq!(
            wda_pids_to_stop(47251, &[], &candidates, info, me),
            vec![100, 101]
        );
        assert_eq!(
            wda_pids_to_stop(47251, &[47250, 47251], &candidates, info, me),
            Vec::<u32>::new(),
            "another live session's WebDriverAgent was selected"
        );
    }

    /// A failed start removes its record only while the record still names
    /// its own server.
    #[test]
    fn a_failed_start_keeps_a_replacements_record() {
        let record = |pid| AppiumServerRecord {
            pid,
            endpoint: "e".into(),
            restart_count: 0,
            wda_port: Some(47250),
            pid_start_time: None,
        };
        assert!(record_names_pid(Some(&record(7)), 7));
        assert!(!record_names_pid(Some(&record(8)), 7));
        assert!(!record_names_pid(None, 7));
    }

    /// A port something listens on beside loopback IPv4 — the wildcard, or
    /// [::1] — is not free, though a 127.0.0.1 bind alone may succeed.
    #[test]
    fn a_port_held_on_ipv6_or_the_wildcard_is_not_free() {
        for address in [
            std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
            std::net::SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, 0)),
        ] {
            let Ok(listener) = std::net::TcpListener::bind(address) else {
                continue; // no IPv6 on this host
            };
            let port = listener.local_addr().unwrap().port();
            assert!(
                !loopback_port_is_free(port),
                "a port listened on at {address} was judged free"
            );
            drop(listener);
        }
    }

    /// SEC-764: the server record lives where a sandboxed agent may write, so
    /// a forged `wdaPort` outside the reserved range must not load: no reader
    /// (the port allocator, the WebDriverAgent cleanup) may act on it.
    #[test]
    fn a_forged_record_never_moves_webdriveragent_off_the_range() {
        let record_with = |port: serde_json::Value| -> AppiumServerRecord {
            serde_json::from_value(serde_json::json!({
                "pid": 4242,
                "endpoint": "http://127.0.0.1:47230/ah-x",
                "restartCount": 0,
                "wdaPort": port,
            }))
            .expect("a record with a forged port still loads, without the port")
        };
        for forged in [
            serde_json::json!(10100),
            serde_json::json!(8080),
            serde_json::json!(47249),
            serde_json::json!(47266),
            serde_json::json!(70000),
            serde_json::json!(-1),
            serde_json::json!("47250"),
        ] {
            let record = record_with(forged.clone());
            assert_eq!(record.wda_port, None, "forged wdaPort {forged} was kept");
            let bytes = serde_json::to_vec(&serde_json::json!({
                "pid": 4242, "endpoint": "e", "restartCount": 0, "wdaPort": forged,
            }))
            .unwrap();
            assert!(
                wda_ports_held_by_others("own", [("x.appium.json".to_string(), bytes)], |_| true)
                    .is_empty()
            );
        }
        for port in [47250u16, 47265] {
            assert_eq!(record_with(serde_json::json!(port)).wda_port, Some(port));
        }
    }

    /// SEC-764: a record whose server is gone but which still names an
    /// in-range WebDriverAgent port is an orphan to clean up; a live server's,
    /// one without a port, a forged port and anything unparseable are not.
    #[test]
    fn a_gone_servers_webdriveragent_is_found_for_cleanup() {
        let record = |pid: u32, port: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "pid": pid, "endpoint": "e", "restartCount": 0, "wdaPort": port,
            }))
            .unwrap()
        };
        let records = vec![
            (
                "gone.appium.json".to_string(),
                record(10, serde_json::json!(47253)),
            ),
            (
                "live.appium.json".to_string(),
                record(11, serde_json::json!(47254)),
            ),
            (
                "old.appium.json".to_string(),
                record(12, serde_json::Value::Null),
            ),
            (
                "forged.appium.json".to_string(),
                record(13, serde_json::json!(10100)),
            ),
            ("broken.appium.json".to_string(), b"{".to_vec()),
            (
                "gone.json".to_string(),
                record(14, serde_json::json!(47255)),
            ),
        ];
        let gone = gone_server_records(records, |session| session == "live");
        assert_eq!(
            gone,
            vec![
                ("gone".to_string(), Some(47253)),
                ("old".to_string(), None),
                ("forged".to_string(), None),
            ],
            "a gone server's port is cleaned, a forged one never; old and forged records \
             are removed without touching a port"
        );
        // A sweep is bounded, however many records there are.
        let many = (0..100).map(|i| {
            (
                format!("s{i}.appium.json"),
                record(10, serde_json::json!(47250)),
            )
        });
        assert_eq!(
            gone_server_records(many, |_| false).len(),
            GONE_RECORDS_PER_SWEEP
        );
        // A running session's record is never gone, whatever pid it claims.
        let running = vec![(
            "live.appium.json".to_string(),
            record(0, serde_json::json!(47254)),
        )];
        assert!(gone_server_records(running, |session| session == "live").is_empty());
    }

    /// SEC-764: a session's server is recognised by its `--tmp` directory in
    /// any of this user's processes' command lines, as a whole path (never by
    /// a longer session id sharing its prefix); only the server process itself
    /// (not its launcher or watcher, which also name the directory) is ever
    /// picked to be stopped.
    #[test]
    fn a_session_server_is_recognised_by_its_tmp_dir() {
        let dir = "/tmp/ah-desktop-artifacts/d-1/appium";
        let longer = "/tmp/ah-desktop-artifacts/d-12/appium";
        let processes = vec![
            (10, "/bin/zsh".to_string()),
            (
                11,
                format!(
                    "node /nix/store/x/appium {} --address 127.0.0.1 --port 47230",
                    server_argv_marker(dir)
                ),
            ),
            (
                12,
                format!("/bin/sh -c <launcher> /nix/x/appium {dir} {dir}/appium.log 77"),
            ),
            (
                13,
                format!("node /nix/store/x/appium {}", server_argv_marker(longer)),
            ),
        ];
        assert!(session_server_running(&processes, dir));
        assert!(
            session_server_running(&processes[2..3], dir),
            "the watcher names the dir"
        );
        assert!(
            !session_server_running(&processes[3..], dir),
            "d-12's server made d-1 look running"
        );
        let embedded = vec![(14, format!("cat /x{dir}/appium.log"))];
        assert!(
            !session_server_running(&embedded, dir),
            "a path that merely ends in the session dir counted"
        );
        assert!(!session_server_running(
            &processes,
            "/tmp/ah-desktop-artifacts/d-2/appium"
        ));
        assert_eq!(
            server_pids_in_snapshot(&processes, dir),
            vec![11],
            "only d-1's Appium server itself is a candidate to stop"
        );
    }

    /// SEC-764: a process listing that failed or misses this process is
    /// unknown, never "nothing runs".
    #[test]
    #[allow(clippy::disallowed_methods)] // prints a NOT RUN note for a skipped sub-check
    fn an_incomplete_process_snapshot_is_unknown() {
        let own = std::process::id();
        assert_eq!(complete_snapshot(None, own), None);
        assert_eq!(
            complete_snapshot(Some(vec![]), own),
            None,
            "an empty listing was trusted"
        );
        assert_eq!(
            complete_snapshot(Some(vec![(own + 1, "x".into())]), own),
            None
        );
        let full = vec![(own, "ah".to_string()), (own + 1, "x".to_string())];
        assert_eq!(complete_snapshot(Some(full.clone()), own), Some(full));
        if processes_of_this_user().is_none() {
            eprintln!("NOT RUN: this host's process listing is incomplete (control sub-check)");
        }
    }

    /// SEC-764: a FIFO or a link planted under a record's name is skipped
    /// without blocking, and a regular record is read only up to its bound.
    #[test]
    fn planted_records_are_skipped_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo.appium.json");
        let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink("/dev/zero", dir.path().join("zero.appium.json")).unwrap();
        std::fs::write(dir.path().join("real.appium.json"), b"{}").unwrap();
        // A link to a regular record elsewhere: refused, not followed.
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("target.json"), b"{}").unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join("target.json"),
            dir.path().join("link.appium.json"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("huge.appium.json"),
            vec![b' '; MAX_RECORD_BYTES as usize + 10],
        )
        .unwrap();
        let path = dir.path().to_path_buf();
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(read_record_dir(&path));
        });
        let mut records = result
            .recv_timeout(Duration::from_secs(10))
            .expect("reading the records blocked on a planted file")
            .expect("the directory is readable");
        records.sort();
        let names: Vec<&str> = records.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, vec!["huge.appium.json", "real.appium.json"]);
        assert_eq!(records[0].1.len() as u64, MAX_RECORD_BYTES);
        assert!(read_record_file(&dir.path().join("fifo.appium.json")).is_none());
        assert!(read_record_file(&dir.path().join("zero.appium.json")).is_none());
        assert!(
            read_record_file(&dir.path().join("link.appium.json")).is_none(),
            "a link to a regular record was followed"
        );
    }

    /// SEC-764: other files never crowd records out of a read, and more
    /// records than one read accepts is unknown rather than a partial list.
    #[test]
    fn too_many_records_are_unknown_and_junk_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_RECORD_ENTRIES + 50 {
            std::fs::write(dir.path().join(format!("junk-{i}")), b"x").unwrap();
        }
        std::fs::write(dir.path().join("real.appium.json"), b"{}").unwrap();
        let records = read_record_dir(dir.path()).expect("junk made the records unknown");
        assert_eq!(records.len(), 1);

        let full = tempfile::tempdir().unwrap();
        for i in 0..=MAX_RECORD_ENTRIES {
            std::fs::write(full.path().join(format!("s{i}.appium.json")), b"{}").unwrap();
        }
        assert!(
            read_record_dir(full.path()).is_none(),
            "a capped read of the records was returned as complete"
        );
        assert_eq!(
            read_record_dir(&dir.path().join("missing")),
            Some(vec![]),
            "a missing directory holds no records"
        );
    }

    /// A pid of another user: from `/proc` on Linux, `ps` elsewhere.
    fn a_pid_of_another_user() -> Option<u32> {
        // SAFETY: geteuid cannot fail.
        let me = unsafe { libc::geteuid() };
        all_processes()?
            .into_iter()
            .find_map(|(pid, uid, _)| (pid > 1 && uid != me).then_some(pid))
    }

    /// SEC-764: a forged record pid is never admitted: not one without a start
    /// time, not 0, 1 or a value that wraps negative as a `pid_t`, not another
    /// user's process, not a pid whose start time differs from the recorded
    /// one, and not one of ours that is not this session's Appium server.
    #[test]
    #[allow(clippy::disallowed_methods)] // prints a NOT RUN note for a skipped sub-check
    fn a_forged_record_pid_is_never_signalled() {
        use ah_domain_types::owned_process::{PidRefusal, process_start_time, validate_owned_pid};
        let config = "/tmp/ah-desktop-artifacts/d-1/appium";
        let ours = |_: u32| {
            Some(format!(
                "node /nix/x/appium {} --address 127.0.0.1 --port 47230",
                server_argv_marker(config)
            ))
        };
        let record = |pid: u32, start: Option<u64>| AppiumServerRecord {
            pid,
            endpoint: "e".into(),
            restart_count: 0,
            wda_port: None,
            pid_start_time: start,
        };
        let own = std::process::id();
        assert_eq!(
            our_server_pid(&record(own, None), config, validate_owned_pid, ours),
            Err(ServerRefusal::NoStartTime),
            "a record without a start time was admitted"
        );
        for pid in [0, 1, u32::MAX, i32::MAX as u32 + 1] {
            assert_eq!(
                our_server_pid(&record(pid, Some(1)), config, validate_owned_pid, ours),
                Err(ServerRefusal::Pid(PidRefusal::OutOfRange)),
                "pid {pid}"
            );
        }
        let foreign = a_pid_of_another_user();
        if foreign.is_none() {
            // hidepid, a build sandbox, a container: only this sub-check.
            eprintln!("NOT RUN: no other user's process visible (another user's pid sub-check)");
        }
        if let Some(foreign) = foreign {
            let start = process_start_time(foreign).unwrap_or(1);
            assert!(
                matches!(
                    our_server_pid(
                        &record(foreign, Some(start)),
                        config,
                        validate_owned_pid,
                        ours
                    ),
                    Err(ServerRefusal::Pid(PidRefusal::NotOwned | PidRefusal::Gone))
                ),
                "another user's pid {foreign} was admitted"
            );
        }
        if let Some(start) = process_start_time(own) {
            assert_eq!(
                our_server_pid(
                    &record(own, Some(start + 1)),
                    config,
                    validate_owned_pid,
                    ours
                ),
                Err(ServerRefusal::Pid(PidRefusal::Restarted))
            );
            // Our own process, with its start time, but not running Appium
            // with this session's config: the test binary itself.
            assert_eq!(
                our_running_server_pid(&record(own, Some(start)), config),
                Err(ServerRefusal::NotOurServer),
                "a process that is not this session's Appium server was admitted"
            );
            assert_eq!(
                our_server_pid(&record(own, Some(start)), config, validate_owned_pid, ours),
                Ok(own as i32),
                "control: our own pid, its start time and the server's command line"
            );
        }
    }

    /// SEC-764: the stop sequence signals only pids admitted at that moment:
    /// nothing to a refused candidate, no SIGKILL once a server is gone,
    /// SIGKILL only to those still admitted after one shared wait.
    #[test]
    fn a_stop_signals_only_admitted_servers() {
        use std::cell::{Cell, RefCell};
        use std::collections::VecDeque;
        // Each candidate answers from its own script of admissions.
        let run = |scripts: Vec<Vec<Option<i32>>>| {
            let scripts: RefCell<Vec<VecDeque<Option<i32>>>> =
                RefCell::new(scripts.into_iter().map(VecDeque::from).collect());
            let sent = RefCell::new(Vec::new());
            let pauses = Cell::new(0);
            let candidates: Vec<usize> = (0..scripts.borrow().len()).collect();
            let signalled = stop_admitted_servers(
                &candidates,
                |i| scripts.borrow_mut()[i].pop_front().flatten(),
                |pid, signal| sent.borrow_mut().push((pid, signal)),
                || pauses.set(pauses.get() + 1),
                3,
            );
            (signalled, sent.into_inner(), pauses.get())
        };
        assert_eq!(
            run(vec![vec![None]]).1,
            vec![],
            "a refused pid was signalled"
        );
        assert_eq!(
            run(vec![vec![Some(77), None]]).1,
            vec![(77, libc::SIGTERM)],
            "a server gone after SIGTERM was still killed"
        );
        assert_eq!(
            run(vec![vec![Some(77), Some(77), Some(77), Some(77), None]]).1,
            vec![(77, libc::SIGTERM)],
            "a pid no longer admitted at the deadline was killed"
        );
        assert_eq!(
            run(vec![vec![Some(77); 5]]).1,
            vec![(77, libc::SIGTERM), (77, libc::SIGKILL)],
            "control: a server still admitted after the wait is killed"
        );
        // Two that ignore SIGTERM share one wait, not one each.
        let (signalled, sent, pauses) = run(vec![vec![Some(1); 9], vec![Some(2); 9]]);
        assert_eq!(signalled, vec![0, 1]);
        assert_eq!(
            sent,
            vec![
                (1, libc::SIGTERM),
                (2, libc::SIGTERM),
                (1, libc::SIGKILL),
                (2, libc::SIGKILL)
            ]
        );
        assert_eq!(pauses, 3, "each candidate got its own wait");
    }

    /// SEC-764: the servers to stop always include every process the
    /// snapshot shows running this session's server, even when the record
    /// names another one (an admitted decoy); the record's pid is added only
    /// when the snapshot does not name it.
    #[test]
    fn a_decoy_record_does_not_hide_the_real_server() {
        let dir = "/tmp/ah-desktop-artifacts/d-1/appium";
        let server = |pid: u32| (pid, format!("node /x/appium {}", server_argv_marker(dir)));
        let snapshot = vec![
            server(11),
            server(50),
            (
                12,
                format!("/bin/sh -c <launcher> /x/appium {dir} {dir}/appium.log 7"),
            ),
        ];
        let record = |pid: u32| AppiumServerRecord {
            pid,
            endpoint: "e".into(),
            restart_count: 0,
            wda_port: None,
            pid_start_time: Some(5),
        };
        let start_of = |pid: u32| Some(u64::from(pid) * 10);
        let decoy = server_candidates(Some(&record(50)), Some(&snapshot), dir, start_of);
        assert!(
            decoy.contains(&(11, Some(110))),
            "the real server was left out: {decoy:?}"
        );
        assert!(decoy.contains(&(50, Some(500))));
        assert!(
            !decoy.iter().any(|(pid, _)| *pid == 12),
            "the watcher is no server"
        );
        let unseen = server_candidates(Some(&record(99)), Some(&snapshot), dir, start_of);
        assert!(unseen.contains(&(99, Some(5))) && unseen.contains(&(11, Some(110))));
        assert_eq!(
            server_candidates(Some(&record(99)), None, dir, start_of),
            vec![(99, Some(5))],
            "with no snapshot, the record is all there is"
        );
    }

    /// SEC-764: an out-of-range port never reaches the server's config.
    #[test]
    fn the_server_config_never_names_an_out_of_range_port() {
        let address = ServerAddress {
            host: "127.0.0.1".into(),
            port: 47231,
            base_path: None,
        };
        for port in [10100u16, 47249, 47266] {
            let parsed = server_config(&address, "/ah-x", Some(port));
            assert!(
                parsed["server"].get("default-capabilities").is_none(),
                "port {port} reached the config: {parsed}"
            );
        }
    }

    /// SEC-764: the address and port put on Appium's command line are the
    /// config's own, and a config without them starts no server.
    #[test]
    fn the_command_line_address_is_the_configs_own() {
        let address = ServerAddress {
            host: "127.0.0.1".into(),
            port: 47231,
            base_path: None,
        };
        let config = server_config(&address, "/ah-x", None);
        assert_eq!(
            config_listen_address(&config).unwrap(),
            ("127.0.0.1".to_string(), 47231)
        );
        assert!(config_listen_address(&serde_json::json!({})).is_err());
        let mut wide = config.clone();
        wide["server"]["port"] = serde_json::json!(70000);
        assert!(config_listen_address(&wide).is_err());
    }

    /// SEC-764: a full range is an error, never a port outside it; ports
    /// other sessions were given are skipped even while nothing listens on
    /// them yet.
    #[test]
    fn the_wda_picker_fails_when_the_range_is_exhausted() {
        assert_eq!(pick_random_port(&RESERVED_WDA_PORTS, |_| false), None);
        let all: Vec<u16> = RESERVED_WDA_PORTS.collect();
        let error = allocate_wda_port(&all).unwrap_err().to_string();
        assert!(error.contains("47250-47265"), "{error}");
        let mut most = all.clone();
        let spare = most.remove(3);
        // A port nobody else was given but something listens on is skipped
        // too; asserted only when this test is what holds it.
        if let Ok(held) = std::net::TcpListener::bind(("127.0.0.1", spare)) {
            let error = allocate_wda_port(&most).unwrap_err().to_string();
            assert!(error.contains("47250-47265"), "{error}");
            drop(held);
        }
        // Released, it is the only answer. A parallel test may probe it for a
        // moment, so retry briefly; a port held for good by another process on
        // this host proves nothing either way.
        let mut answer = None;
        for _ in 0..50 {
            if let Ok(port) = allocate_wda_port(&most) {
                answer = Some(port);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if answer.is_some() || loopback_port_is_free(spare) {
            assert_eq!(answer, Some(spare));
        }
    }
}
