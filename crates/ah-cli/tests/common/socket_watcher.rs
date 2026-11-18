// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: watch the processes a test started for non-loopback sockets.
//!
//! # Why
//!
//! A real-agent cell of the remote agent matrix must not reach a real host
//! (`specs/SSH-Remote-Sessions.md` SRS-AREQ1: "a poller on the cell's process
//! tree sees no non-loopback socket"). The primary guard is the fail-closed
//! connect redirect (`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED`), which
//! refuses a non-redirected connect inside the process. It covers only the
//! calls its hooks see, though: a static binary, an image that drops the
//! preload (a SIP-protected macOS binary), a direct system call or UDP all
//! pass it by. This watcher is the backstop that looks from the outside, at
//! what the kernel says each process has open.
//!
//! # What it watches
//!
//! Only the processes the test started: the root PIDs it is given and their
//! descendants, found by walking the process table's parent links from those
//! roots on every sample. A process is never selected by its name. A process
//! that detached before the watch began (a daemon an ssh session started in
//! the background, reparented to `launchd`/`init` at once) is not below the
//! test's command, so the caller passes it as a root of its own (see
//! [`output_with_socket_watch`]). Each
//! process is tracked by its PID *and* its start time, so a PID the kernel
//! reuses for an unrelated process after one of ours exits is not mistaken
//! for ours, and a descendant whose parent has exited (reparented to
//! `launchd`/`init`) stays watched once it has been seen.
//!
//! # What counts as a violation
//!
//! An internet (TCP or UDP, IPv4 or IPv6) socket either of whose endpoints is
//! an address that is neither loopback (`127.0.0.0/8`, `::1`, and their
//! IPv4-mapped forms) nor unspecified (`0.0.0.0`, `::`, lsof's `*`). Unix
//! domain sockets are not internet sockets and are never reported. A
//! violation names the process (PID and, for the reader only, its name), the
//! socket's endpoints, the remote one first, and when it was seen.
//!
//! # What outlives the command
//!
//! [`output_with_socket_watch`] also keeps the descendants of the command it
//! runs apart from the extra roots, and once the command has exited it ends
//! every one of them still running ([`terminate_outlived`]): by the PID and
//! start time the watch recorded, `SIGTERM` first and `SIGKILL` after
//! [`OUTLIVED_GRACE`]. A test then tears down what those processes used (its
//! throwaway home) only after they are gone. The polling limits below apply:
//! a process that left the tree before any sample saw it below the command is
//! not ended here.
//!
//! # How it samples
//!
//! - macOS: the process table comes from libproc (`proc_listallpids`,
//!   `proc_pidinfo(PROC_PIDTBSDINFO)`), the sockets from
//!   `lsof -a -n -P -w -i -p <pids> -F pcfPnT`
//!   (<https://man7.org/linux/man-pages/man8/lsof.8.html>, "OUTPUT FOR OTHER
//!   PROGRAMS"), `/usr/sbin/lsof` when present, otherwise the `lsof` on
//!   `PATH`.
//! - Linux: the process table comes from `/proc/<pid>/stat`, the sockets
//!   from the `socket:[<inode>]` links in `/proc/<pid>/fd` matched against
//!   `/proc/<pid>/net/{tcp,tcp6,udp,udp6}` of the process's own network
//!   namespace (<https://www.kernel.org/doc/html/latest/networking/proc_net_tcp.html>).
//!
//! # Limits — read before relying on a clean report
//!
//! The watcher **polls**. A connection opened and closed between two samples,
//! or a process that starts, connects and exits between them, is not seen.
//! A clean report therefore means "no non-loopback socket was open at any of
//! the sampled instants", not "no non-loopback traffic happened". An
//! unconnected UDP socket that `sendto`s a remote host shows only its local
//! wildcard address, so it is not reported either. A process that leaves the
//! tree by double-forking *before* its first sample saw it is missed, as is
//! anything the watched processes ask another, pre-existing process (a
//! system daemon) to do for them. A process running as another user (a
//! setuid helper) cannot be inspected: libproc leaves it out of the table, so
//! nothing below it is adopted, and `lsof` lists nothing for it without an
//! error. The in-process fail-closed shim is the
//! primary guard; this is a backstop that catches what lingers long enough
//! to be sampled.

#![allow(dead_code)] // Each test binary uses the part it needs.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often the watcher samples by default. Short enough to see a connection
/// that stays open for a fraction of a second, long enough that `lsof` (tens
/// of milliseconds per call) does not keep a core busy.
pub const DEFAULT_SAMPLE_INTERVAL: Duration = Duration::from_millis(200);

/// How long one `lsof` call may take before it is killed and the sample
/// counted as failed. Generous, because a loaded host slows it down.
const LSOF_TIMEOUT: Duration = Duration::from_secs(20);

// ── Addresses and sockets ────────────────────────────────────────────────

/// One end of an internet socket. `ip == None` is a wildcard (`*`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint {
    pub ip: Option<IpAddr>,
    pub port: Option<u16>,
}

impl Endpoint {
    /// Whether this endpoint names an address off the loopback interface:
    /// neither loopback nor unspecified, IPv4-mapped IPv6 forms included.
    pub fn is_off_loopback(&self) -> bool {
        self.ip.is_some_and(|ip| !ip_is_loopback_or_unspecified(ip))
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let port = self.port.map_or_else(|| "*".to_string(), |p| p.to_string());
        match self.ip {
            None => write!(f, "*:{port}"),
            Some(IpAddr::V4(ip)) => write!(f, "{ip}:{port}"),
            Some(IpAddr::V6(ip)) => write!(f, "[{ip}]:{port}"),
        }
    }
}

fn ip_is_loopback_or_unspecified(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
    }
}

/// An internet socket a process holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InetSocket {
    /// `TCP` or `UDP`.
    pub protocol: String,
    pub local: Endpoint,
    /// `None` for a socket that is not connected (a listener, an unconnected
    /// UDP socket).
    pub remote: Option<Endpoint>,
    /// The TCP state (`ESTABLISHED`, `SYN_SENT`, ...), when known.
    pub state: Option<String>,
}

impl InetSocket {
    /// The endpoint that makes this socket a violation, remote first, or
    /// `None` when the socket stays on loopback/unspecified addresses.
    pub fn off_loopback_endpoint(&self) -> Option<&Endpoint> {
        self.remote
            .as_ref()
            .filter(|remote| remote.is_off_loopback())
            .or_else(|| Some(&self.local).filter(|local| local.is_off_loopback()))
    }
}

impl fmt::Display for InetSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.protocol, self.local)?;
        if let Some(remote) = &self.remote {
            write!(f, "->{remote}")?;
        }
        if let Some(state) = &self.state {
            write!(f, " ({state})")?;
        }
        Ok(())
    }
}

// ── lsof field output (macOS) ────────────────────────────────────────────

/// Parse one side of an lsof internet name: `127.0.0.1:80`, `[::1]:80`,
/// `*:80`, `*:*`.
fn parse_lsof_endpoint(text: &str) -> Option<Endpoint> {
    let (host, port) = text.rsplit_once(':')?;
    let port = if port == "*" {
        None
    } else {
        Some(port.parse().ok()?)
    };
    let ip = if host == "*" {
        None
    } else if let Some(v6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        // A scoped link-local address carries `%<zone>`; the zone does not
        // change whether the address is loopback.
        let v6 = v6.split('%').next().unwrap_or(v6);
        Some(IpAddr::V6(v6.parse().ok()?))
    } else {
        Some(host.parse().ok()?)
    };
    Some(Endpoint { ip, port })
}

/// Parse `lsof -F pcfPnT` output into `(pid, command, socket)` triples.
/// Lines are `<field letter><value>`; a `p` line starts a process set, an
/// `f` line a file set within it (lsof(8), "OUTPUT FOR OTHER PROGRAMS").
/// Entries whose name is not an internet address are skipped.
pub fn parse_lsof_fields(text: &str) -> Vec<(u32, String, InetSocket)> {
    struct Pending {
        protocol: Option<String>,
        name: Option<String>,
        state: Option<String>,
    }
    fn flush(
        out: &mut Vec<(u32, String, InetSocket)>,
        pid: Option<u32>,
        command: &str,
        file: Option<Pending>,
    ) {
        let (Some(pid), Some(file)) = (pid, file) else {
            return;
        };
        let (Some(protocol), Some(name)) = (file.protocol, file.name) else {
            return;
        };
        let (local, remote) = match name.split_once("->") {
            Some((local, remote)) => (parse_lsof_endpoint(local), parse_lsof_endpoint(remote)),
            None => (parse_lsof_endpoint(&name), None),
        };
        let Some(local) = local else {
            return;
        };
        out.push((
            pid,
            command.to_string(),
            InetSocket {
                protocol,
                local,
                remote,
                state: file.state,
            },
        ));
    }

    let mut out = Vec::new();
    let mut pid = None;
    let mut command = String::new();
    let mut file: Option<Pending> = None;
    for line in text.lines() {
        let mut chars = line.chars();
        let Some(tag) = chars.next() else {
            continue;
        };
        let value = chars.as_str();
        match tag {
            'p' => {
                flush(&mut out, pid, &command, file.take());
                pid = value.parse().ok();
                command.clear();
            }
            'c' => command = value.to_string(),
            'f' => {
                flush(&mut out, pid, &command, file.take());
                file = Some(Pending {
                    protocol: None,
                    name: None,
                    state: None,
                });
            }
            'P' => {
                if let Some(file) = file.as_mut() {
                    file.protocol = Some(value.to_string());
                }
            }
            'n' => {
                if let Some(file) = file.as_mut() {
                    file.name = Some(value.to_string());
                }
            }
            'T' => {
                if let (Some(file), Some(state)) = (file.as_mut(), value.strip_prefix("ST=")) {
                    file.state = Some(state.to_string());
                }
            }
            _ => {}
        }
    }
    flush(&mut out, pid, &command, file.take());
    out
}

// ── /proc/net/{tcp,udp}[6] (Linux) ───────────────────────────────────────

/// Decode a `/proc/net/tcp` address, `<hex ip>:<hex port>`. The kernel
/// prints each 32-bit word of the address with `%08X` in host byte order
/// (`tcp4_seq_show`/`tcp6_seq_show`), so each word is parsed as a `u32` and
/// turned back into its in-memory, network-ordered bytes with `to_ne_bytes`.
fn parse_proc_net_endpoint(text: &str) -> Option<Endpoint> {
    let (ip_hex, port_hex) = text.split_once(':')?;
    let port = u16::from_str_radix(port_hex, 16).ok()?;
    let word = |chunk: &str| u32::from_str_radix(chunk, 16).ok().map(u32::to_ne_bytes);
    let ip = match ip_hex.len() {
        8 => IpAddr::V4(Ipv4Addr::from(word(ip_hex)?)),
        32 => {
            let mut bytes = [0u8; 16];
            for (i, out) in bytes.chunks_exact_mut(4).enumerate() {
                out.copy_from_slice(&word(ip_hex.get(i * 8..i * 8 + 8)?)?);
            }
            IpAddr::V6(Ipv6Addr::from(bytes))
        }
        _ => return None,
    };
    Some(Endpoint {
        ip: Some(ip),
        port: Some(port),
    })
}

/// The TCP state names of `include/net/tcp_states.h`, by their number.
fn tcp_state_name(code: u8) -> &'static str {
    match code {
        1 => "ESTABLISHED",
        2 => "SYN_SENT",
        3 => "SYN_RECV",
        4 => "FIN_WAIT1",
        5 => "FIN_WAIT2",
        6 => "TIME_WAIT",
        7 => "CLOSE",
        8 => "CLOSE_WAIT",
        9 => "LAST_ACK",
        10 => "LISTEN",
        11 => "CLOSING",
        12 => "NEW_SYN_RECV",
        _ => "UNKNOWN",
    }
}

/// Parse a `/proc/<pid>/net/{tcp,tcp6,udp,udp6}` table into sockets keyed by
/// inode. `protocol` is `TCP` or `UDP`. The header line and malformed lines
/// are skipped. A remote of `0.0.0.0:0`/`[::]:0` means "not connected".
pub fn parse_proc_net_table(text: &str, protocol: &str) -> HashMap<u64, InetSocket> {
    let mut sockets = HashMap::new();
    for line in text.lines().skip(1) {
        // sl local rem st tx:rx tr:when retrnsmt uid timeout inode ...
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 {
            continue;
        }
        let (Some(local), Some(remote), Ok(state), Ok(inode)) = (
            parse_proc_net_endpoint(fields[1]),
            parse_proc_net_endpoint(fields[2]),
            u8::from_str_radix(fields[3], 16),
            fields[9].parse::<u64>(),
        ) else {
            continue;
        };
        let connected = remote.port != Some(0) || remote.ip.is_some_and(|ip| !ip.is_unspecified());
        sockets.insert(
            inode,
            InetSocket {
                protocol: protocol.to_string(),
                local,
                remote: connected.then_some(remote),
                state: (protocol == "TCP").then(|| tcp_state_name(state).to_string()),
            },
        );
    }
    sockets
}

// ── Process table and tree ───────────────────────────────────────────────

/// What the watcher needs about one process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcInfo {
    pub ppid: u32,
    /// Start time in a platform unit (µs since the epoch on macOS, clock
    /// ticks since boot on Linux); only compared for equality and order.
    pub start: u64,
    /// For reports only; never used to select a process.
    pub name: String,
    /// Exited and not yet waited for by its parent: it runs nothing, so it
    /// does not count as a process that outlived its command.
    pub zombie: bool,
}

/// Every process on the host, by PID.
pub type ProcessTable = HashMap<u32, ProcInfo>;

/// A process of a watched tree, by the identity the watcher tracks it by:
/// its PID and its start time, so a PID the kernel has since given to an
/// unrelated process is never taken for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedProcess {
    pub pid: u32,
    /// As [`ProcInfo::start`].
    pub start: u64,
    /// For reports only.
    pub name: String,
}

impl fmt::Display for TrackedProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pid {} ({})", self.pid, self.name)
    }
}

/// The set of processes descended from the roots, tracked across samples.
#[derive(Debug, Default)]
pub struct ProcessTree {
    /// PID → (start time, name) of every process known to be ours.
    known: HashMap<u32, (u64, String)>,
    /// How many distinct processes have ever been ours.
    ever: HashSet<(u32, u64)>,
}

impl ProcessTree {
    /// A tree of `roots`, identified by their start times in `table`. A root
    /// missing from `table` (already exited) is left out.
    pub fn new(roots: &[u32], table: &ProcessTable) -> Self {
        let mut tree = Self::default();
        for pid in roots {
            if let Some(info) = table.get(pid) {
                tree.adopt(*pid, info);
            }
        }
        tree
    }

    fn adopt(&mut self, pid: u32, info: &ProcInfo) {
        self.known.insert(pid, (info.start, info.name.clone()));
        self.ever.insert((pid, info.start));
    }

    /// Update the tree from a fresh `table` and return the PIDs of our live
    /// processes. A known PID whose start time changed is a different
    /// process and is dropped; a process whose parent is one of ours and that
    /// started no earlier than it is adopted, to a fixpoint, so a whole new
    /// chain is found in one sample.
    pub fn update(&mut self, table: &ProcessTable) -> Vec<u32> {
        self.known
            .retain(|pid, (start, _)| table.get(pid).is_some_and(|info| info.start == *start));
        loop {
            let adopt: Vec<u32> = table
                .iter()
                .filter(|(pid, info)| {
                    !self.known.contains_key(pid)
                        && self
                            .known
                            .get(&info.ppid)
                            .is_some_and(|(parent_start, _)| info.start >= *parent_start)
                })
                .map(|(pid, _)| *pid)
                .collect();
            if adopt.is_empty() {
                break;
            }
            for pid in adopt {
                let info = &table[&pid];
                self.adopt(pid, info);
            }
        }
        let mut live: Vec<u32> = self.known.keys().copied().collect();
        live.sort_unstable();
        live
    }

    /// A tree of exactly `processes`, as a watch recorded them. Each one is
    /// ours only while its PID still has the recorded start time.
    pub fn of_processes(processes: &[TrackedProcess]) -> Self {
        let mut tree = Self::default();
        for process in processes {
            tree.known.insert(process.pid, (process.start, process.name.clone()));
            tree.ever.insert((process.pid, process.start));
        }
        tree
    }

    /// The processes of the tree that still run in `table`: known (call
    /// [`Self::update`] with the same `table` first) and not zombies.
    pub fn running(&self, table: &ProcessTable) -> Vec<TrackedProcess> {
        let mut running: Vec<TrackedProcess> = self
            .known
            .iter()
            .filter(|(pid, (start, _))| {
                table.get(pid).is_some_and(|info| info.start == *start && !info.zombie)
            })
            .map(|(pid, (start, name))| TrackedProcess {
                pid: *pid,
                start: *start,
                name: name.clone(),
            })
            .collect();
        running.sort_unstable_by_key(|process| process.pid);
        running
    }

    /// The name recorded for a known PID.
    pub fn name(&self, pid: u32) -> Option<&str> {
        self.known.get(&pid).map(|(_, name)| name.as_str())
    }

    /// How many distinct processes have been ours.
    pub fn processes_seen(&self) -> usize {
        self.ever.len()
    }
}

/// `SZOMB` of macOS `<sys/proc.h>`, the `pbi_status` of a zombie.
#[cfg(target_os = "macos")]
const MACOS_SZOMB: u32 = 5;

#[cfg(target_os = "macos")]
fn read_process_table() -> io::Result<ProcessTable> {
    use std::mem::size_of;

    // SAFETY: a null buffer asks only for the number of PIDs.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    // Room for processes started between the two calls.
    let mut pids = vec![0 as libc::pid_t; count as usize + 256];
    let bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
    // SAFETY: `pids` has room for `bytes` bytes.
    let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if filled < 0 {
        return Err(io::Error::last_os_error());
    }
    pids.truncate(filled as usize);

    let mut table = ProcessTable::with_capacity(pids.len());
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        // SAFETY: zeroed is a valid `proc_bsdinfo` (plain integers and arrays).
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is a `proc_bsdinfo` of `size` bytes, what
        // PROC_PIDTBSDINFO fills.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if got != size {
            // Exited since the listing, or not ours to inspect.
            continue;
        }
        // `pbi_name` is the longer name, `pbi_comm` the MAXCOMLEN one; either
        // may be empty.
        let c_name = |chars: &[libc::c_char]| {
            let bytes: Vec<u8> = chars.iter().map(|c| *c as u8).take_while(|b| *b != 0).collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let name = Some(c_name(&info.pbi_name))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| c_name(&info.pbi_comm));
        table.insert(
            pid as u32,
            ProcInfo {
                ppid: info.pbi_ppid,
                start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
                name,
                zombie: info.pbi_status == MACOS_SZOMB,
            },
        );
    }
    Ok(table)
}

/// Parse `/proc/<pid>/stat` (proc(5)): `pid (comm) state ppid ... starttime`,
/// starttime being field 22. `comm` may contain spaces and parentheses, so
/// the fields after it are found from the LAST `)`.
pub fn parse_proc_stat(text: &str) -> Option<ProcInfo> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let name = text.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    // rest[0] is field 3 (state), so field N is rest[N - 3].
    Some(ProcInfo {
        ppid: rest.get(1)?.parse().ok()?,
        start: rest.get(19)?.parse().ok()?,
        name,
        // `Z` (zombie) or `X` (dead): exited, runs nothing (proc_pid_stat(5)).
        zombie: matches!(*rest.first()?, "Z" | "X"),
    })
}

#[cfg(target_os = "linux")]
fn read_process_table() -> io::Result<ProcessTable> {
    let mut table = ProcessTable::new();
    for entry in std::fs::read_dir("/proc")? {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        // A process that exits mid-scan is simply not in this sample.
        if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) {
            if let Some(info) = parse_proc_stat(&stat) {
                table.insert(pid, info);
            }
        }
    }
    Ok(table)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_process_table() -> io::Result<ProcessTable> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the socket watcher supports macOS and Linux",
    ))
}

// ── Socket sampling ──────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
fn lsof_program() -> std::path::PathBuf {
    let system = std::path::Path::new("/usr/sbin/lsof");
    if system.exists() {
        system.to_path_buf()
    } else {
        std::path::PathBuf::from("lsof")
    }
}

/// The internet sockets of `pids`, as `(pid, socket)` pairs.
#[cfg(target_os = "macos")]
fn sample_sockets(pids: &[u32]) -> io::Result<Vec<(u32, InetSocket)>> {
    let pid_list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let mut cmd = Command::new(lsof_program());
    // -a: AND the selections (these PIDs AND internet files); -n/-P: no name
    // or port lookups (a DNS lookup would itself be network traffic); -w: no
    // warnings for PIDs that exited since the listing.
    cmd.args([
        "-a", "-n", "-P", "-w", "-i", "-p", &pid_list, "-F", "pcfPnT",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let output = run_bounded(&mut cmd, LSOF_TIMEOUT)?;
    // lsof exits 1 when it found nothing to list (none of the PIDs has an
    // internet socket); anything printed to stderr then is a real error.
    let nothing_found = output.status.code() == Some(1) && output.stderr.is_empty();
    if !output.status.success() && !nothing_found {
        return Err(io::Error::other(format!(
            "lsof failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(parse_lsof_fields(&String::from_utf8_lossy(&output.stdout))
        .into_iter()
        .map(|(pid, _, socket)| (pid, socket))
        .collect())
}

/// The internet sockets of `pids`, as `(pid, socket)` pairs.
#[cfg(target_os = "linux")]
fn sample_sockets(pids: &[u32]) -> io::Result<Vec<(u32, InetSocket)>> {
    // The tables of one network namespace, read once per sample.
    let mut tables: HashMap<std::path::PathBuf, HashMap<u64, InetSocket>> = HashMap::new();
    let mut found = Vec::new();
    for &pid in pids {
        let proc_dir = std::path::PathBuf::from(format!("/proc/{pid}"));
        let Ok(fds) = std::fs::read_dir(proc_dir.join("fd")) else {
            // Exited since the process table was read.
            continue;
        };
        let inodes: Vec<u64> = fds
            .filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
            .filter_map(|target| {
                target.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
            })
            .collect();
        if inodes.is_empty() {
            continue;
        }
        let Ok(netns) = std::fs::read_link(proc_dir.join("ns/net")) else {
            continue;
        };
        let table = match tables.entry(netns) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut merged = HashMap::new();
                for (file, protocol) in [
                    ("tcp", "TCP"),
                    ("tcp6", "TCP"),
                    ("udp", "UDP"),
                    ("udp6", "UDP"),
                ] {
                    // A kernel without IPv6 has no tcp6/udp6.
                    if let Ok(text) = std::fs::read_to_string(proc_dir.join("net").join(file)) {
                        merged.extend(parse_proc_net_table(&text, protocol));
                    }
                }
                entry.insert(merged)
            }
        };
        for inode in inodes {
            if let Some(socket) = table.get(&inode) {
                found.push((pid, socket.clone()));
            }
        }
    }
    Ok(found)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sample_sockets(_pids: &[u32]) -> io::Result<Vec<(u32, InetSocket)>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the socket watcher supports macOS and Linux",
    ))
}

/// Run `cmd` to completion within `timeout`, reading stdout and stderr on
/// threads so a full pipe cannot stall it; kill and reap it on overrun.
fn run_bounded(cmd: &mut Command, timeout: Duration) -> io::Result<Output> {
    let mut child = ah_process_output::spawn(cmd)?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{cmd:?} did not finish within {timeout:?}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

// ── The watcher ──────────────────────────────────────────────────────────

/// A non-loopback socket seen on one of the watched processes.
#[derive(Clone, Debug)]
pub struct SocketViolation {
    pub pid: u32,
    /// The process's name, for the reader.
    pub process: String,
    pub socket: InetSocket,
    /// When it was first seen, from the start of the watch.
    pub since_start: Duration,
    /// When it was first seen, wall clock.
    pub seen_at: SystemTime,
}

impl fmt::Display for SocketViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let endpoint = self
            .socket
            .off_loopback_endpoint()
            .map_or_else(String::new, ToString::to_string);
        let unix_ms = self.seen_at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        write!(
            f,
            "pid {} ({}) at +{:.3}s (unix {unix_ms} ms): non-loopback endpoint {endpoint} on {}",
            self.pid,
            self.process,
            self.since_start.as_secs_f64(),
            self.socket
        )
    }
}

/// What a watch saw.
#[derive(Debug, Default)]
pub struct SocketWatchReport {
    /// Each distinct (process, socket) seen off loopback, first sighting only.
    pub violations: Vec<SocketViolation>,
    /// Samples that read the process table and the sockets successfully.
    pub samples: usize,
    /// Distinct processes that were in the watched tree.
    pub processes_seen: usize,
    /// Failed samples, with why.
    pub errors: Vec<String>,
    /// The processes below the watched command that still ran at the final
    /// sample, taken after the command itself had exited (filled by
    /// [`output_with_socket_watch`] only). The caller must end them before
    /// it removes what they use: [`terminate_outlived`].
    pub outlived: Vec<TrackedProcess>,
}

impl SocketWatchReport {
    /// Panic, naming `what`, when a non-loopback socket was seen, when any
    /// sample failed, or when the watch never took a sample. A failed sample
    /// is a window in which nothing was looked at, so it must not read as
    /// "nothing found" either.
    pub fn assert_clean(&self, what: &str) {
        assert!(
            self.violations.is_empty(),
            "{what}: {} non-loopback socket(s) seen on the processes the test started \
             (SRS-AREQ1):\n{}",
            self.violations.len(),
            self.violations.iter().map(|v| format!("  {v}")).collect::<Vec<_>>().join("\n")
        );
        assert!(
            self.errors.is_empty(),
            "{what}: {} socket watcher sample(s) failed, so part of the run was not \
             watched ({} succeeded):\n{}",
            self.errors.len(),
            self.samples,
            self.errors.iter().map(|e| format!("  {e}")).collect::<Vec<_>>().join("\n")
        );
        assert!(
            self.samples > 0,
            "{what}: the socket watcher took no successful sample of {} process(es); errors: {:?}",
            self.processes_seen,
            self.errors
        );
    }
}

/// A background thread sampling the sockets of a process tree. Start it right
/// after spawning the root, stop it after the root exits.
pub struct SocketWatcher {
    stop: mpsc::Sender<()>,
    samples: Arc<AtomicUsize>,
    thread: JoinHandle<SocketWatchReport>,
}

impl SocketWatcher {
    /// Watch `roots` and their descendants every `interval`. The first sample
    /// is taken at once.
    pub fn start(roots: &[u32], interval: Duration) -> io::Result<Self> {
        Self::start_with_command(None, roots, interval)
    }

    /// [`Self::start`], where `command` (one of `roots`, when given) is the
    /// command the test waits for: the final sample also lists which of its
    /// descendants outlived it ([`SocketWatchReport::outlived`]).
    pub fn start_with_command(
        command: Option<u32>,
        roots: &[u32],
        interval: Duration,
    ) -> io::Result<Self> {
        let roots = roots.to_vec();
        let (stop, stopped) = mpsc::channel::<()>();
        let samples = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&samples);
        let thread = std::thread::Builder::new()
            .name("socket-watcher".into())
            .spawn(move || watch(command, &roots, interval, &stopped, &counter))?;
        Ok(Self {
            stop,
            samples,
            thread,
        })
    }

    /// Successful samples so far.
    pub fn samples(&self) -> usize {
        self.samples.load(Ordering::Acquire)
    }

    /// Take one last sample (descendants that outlived the root are still
    /// ours), stop, and report.
    pub fn stop(self) -> SocketWatchReport {
        let _ = self.stop.send(());
        self.thread.join().unwrap_or_else(|_| SocketWatchReport {
            errors: vec!["the socket watcher thread panicked".into()],
            ..SocketWatchReport::default()
        })
    }
}

fn watch(
    command: Option<u32>,
    roots: &[u32],
    interval: Duration,
    stopped: &mpsc::Receiver<()>,
    counter: &AtomicUsize,
) -> SocketWatchReport {
    let mut state = WatchState {
        started: Instant::now(),
        report: SocketWatchReport::default(),
        seen: HashSet::new(),
        tree: None,
        command,
        command_tree: None,
    };
    loop {
        state.sample(roots);
        counter.store(state.report.samples, Ordering::Release);
        match stopped.recv_timeout(interval) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // Stop requested (or the watcher dropped): one final sample, which
            // sees whatever outlived the root.
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(table) = state.sample(roots) {
                    if let Some(command_tree) = state.command_tree.as_ref() {
                        state.report.outlived = command_tree.running(&table);
                    }
                }
                break;
            }
        }
    }
    state.report.processes_seen = state.tree.as_ref().map_or(0, ProcessTree::processes_seen);
    state.report
}

/// The watcher thread's state between samples.
struct WatchState {
    started: Instant,
    report: SocketWatchReport,
    /// (pid, socket) pairs already reported, so a long-lived socket is
    /// reported once, at its first sighting.
    seen: HashSet<(u32, InetSocket)>,
    tree: Option<ProcessTree>,
    /// The command the test waits for, and its descendants alone (the other
    /// roots run on after it by design).
    command: Option<u32>,
    command_tree: Option<ProcessTree>,
}

impl WatchState {
    /// Take one sample; returns the process table it read, if it read one.
    fn sample(&mut self, roots: &[u32]) -> Option<ProcessTable> {
        let table = match read_process_table() {
            Ok(table) => table,
            Err(error) => {
                self.report.errors.push(format!("+{:?}: {error}", self.started.elapsed()));
                return None;
            }
        };
        if let Some(command) = self.command {
            self.command_tree
                .get_or_insert_with(|| ProcessTree::new(&[command], &table))
                .update(&table);
        }
        match sample_once(roots, &mut self.tree, &table) {
            Ok(sockets) => {
                self.report.samples += 1;
                for (pid, socket) in sockets {
                    if socket.off_loopback_endpoint().is_none()
                        || !self.seen.insert((pid, socket.clone()))
                    {
                        continue;
                    }
                    let process = self
                        .tree
                        .as_ref()
                        .and_then(|tree| tree.name(pid))
                        .unwrap_or("?")
                        .to_string();
                    self.report.violations.push(SocketViolation {
                        pid,
                        process,
                        socket,
                        since_start: self.started.elapsed(),
                        seen_at: SystemTime::now(),
                    });
                }
            }
            Err(error) => {
                self.report.errors.push(format!("+{:?}: {error}", self.started.elapsed()));
            }
        }
        Some(table)
    }
}

/// One sample: refresh the tree from `table` (creating it from the roots on
/// the first call) and list the sockets of its live processes.
fn sample_once(
    roots: &[u32],
    tree: &mut Option<ProcessTree>,
    table: &ProcessTable,
) -> io::Result<Vec<(u32, InetSocket)>> {
    let tree = tree.get_or_insert_with(|| ProcessTree::new(roots, table));
    let live = tree.update(table);
    if live.is_empty() {
        return Ok(Vec::new());
    }
    sample_sockets(&live)
}

/// Run `cmd` to completion, as `ReliableOutput::reliable_output` does (stdin
/// `/dev/null`, stdout and stderr captured), while a [`SocketWatcher`]
/// watches it and every process it starts, together with `also_watch` and
/// their descendants: processes of the test's topology that already run and
/// are not below `cmd`, such as a loopback sshd and a daemon its session
/// detached. The caller decides what to do with the report, typically
/// [`SocketWatchReport::assert_clean`] once its own clean-up is done.
///
/// Every process below `cmd` that still runs once `cmd` has exited is ended
/// here ([`terminate_outlived`], [`OUTLIVED_GRACE`]) before this returns, so
/// the caller can remove what they used (a throwaway home) without one of them
/// acting on it afterwards; the report names them
/// ([`SocketWatchReport::outlived`]). Ending them failing is an error. The
/// processes of `also_watch` are the caller's to end.
pub fn output_with_socket_watch(
    cmd: &mut Command,
    also_watch: &[u32],
) -> io::Result<(Output, SocketWatchReport)> {
    use ah_process_output::ReliableWaitWithOutput;

    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child: Child = ah_process_output::spawn(cmd)?;
    let mut roots = vec![child.id()];
    roots.extend_from_slice(also_watch);
    let watcher = match SocketWatcher::start_with_command(
        Some(child.id()),
        &roots,
        DEFAULT_SAMPLE_INTERVAL,
    ) {
        Ok(watcher) => watcher,
        Err(error) => {
            // Nothing can watch it, so it must not run unwatched.
            let mut child = child;
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    let output = child.reliable_wait_with_output();
    let report = watcher.stop();
    terminate_outlived(&report.outlived, OUTLIVED_GRACE)?;
    Ok((output?, report))
}

/// How long a process that outlived the watched command is given to exit on
/// `SIGTERM` before it is killed: past the graceful shutdown of an `ah`
/// daemon (15 s, `daemon::shutdown::DEFAULT_SHUTDOWN_DEADLINE`), which a
/// daemon the command started may be in.
pub const OUTLIVED_GRACE: Duration = Duration::from_secs(20);

/// How long [`terminate_outlived`] waits for a `SIGKILL`ed process to be
/// gone from the process table before it reports it.
const KILL_WAIT: Duration = Duration::from_secs(10);

/// End the processes a watch found outliving its command
/// ([`SocketWatchReport::outlived`]), and any process they start meanwhile:
/// each gets `SIGTERM` when first seen and `SIGKILL` once `grace` has passed,
/// and the call returns once none of them runs. A process is signalled only
/// while its PID still has the start time the watch recorded, so a PID the
/// kernel has given to another process is left alone; nothing is selected by
/// name. Fails, naming them, when some still run `grace` + [`KILL_WAIT`]
/// after the call began.
///
/// Why this exists: an `ah` client below a real-agent cell's command that
/// outlived it went on running after the cell had removed its throwaway
/// home, and started a daemon there again, which then outlived the test
/// (`e2e_goose_consent_round_trip` on Linux, 2026-11-18). A cell ends what
/// it started before it tears its home down.
pub fn terminate_outlived(outlived: &[TrackedProcess], grace: Duration) -> io::Result<()> {
    if outlived.is_empty() {
        return Ok(());
    }
    let mut tree = ProcessTree::of_processes(outlived);
    let mut terminated: HashSet<(u32, u64)> = HashSet::new();
    let mut killed: HashSet<(u32, u64)> = HashSet::new();
    let started = Instant::now();
    loop {
        let table = read_process_table()?;
        tree.update(&table);
        let running = tree.running(&table);
        if running.is_empty() {
            return Ok(());
        }
        let elapsed = started.elapsed();
        if elapsed >= grace + KILL_WAIT {
            return Err(io::Error::other(format!(
                "{} process(es) still run {elapsed:?} after SIGTERM and SIGKILL: {}",
                running.len(),
                running.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
            )));
        }
        let (signal, sent) = if elapsed >= grace {
            (libc::SIGKILL, &mut killed)
        } else {
            (libc::SIGTERM, &mut terminated)
        };
        for process in &running {
            if !sent.insert((process.pid, process.start)) {
                continue;
            }
            let Ok(pid) = libc::pid_t::try_from(process.pid) else {
                continue;
            };
            // SAFETY: kill(2) with a PID read from the process table just now
            // and checked against the start time the watch recorded for it.
            // A failure (ESRCH: it exited since) needs no handling: the next
            // round sees it gone.
            unsafe {
                libc::kill(pid, signal);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(a: u8, b: u8, c: u8, d: u8, port: u16) -> Endpoint {
        Endpoint {
            ip: Some(IpAddr::V4(Ipv4Addr::new(a, b, c, d))),
            port: Some(port),
        }
    }

    #[test]
    fn loopback_and_unspecified_endpoints_are_not_violations() {
        for text in [
            "127.0.0.1:80",
            "127.1.2.3:80",
            "[::1]:80",
            "[::]:80",
            "0.0.0.0:80",
            "*:*",
            "*:80",
            "[::ffff:127.0.0.1]:80",
            "[::ffff:0.0.0.0]:80",
        ] {
            let endpoint = parse_lsof_endpoint(text).expect(text);
            assert!(!endpoint.is_off_loopback(), "{text}");
        }
        for text in [
            "192.0.2.1:443",
            "10.0.0.1:22",
            "[2001:db8::1]:443",
            "[fe80::1%en0]:443",
            "[::ffff:192.0.2.1]:443",
        ] {
            let endpoint = parse_lsof_endpoint(text).expect(text);
            assert!(endpoint.is_off_loopback(), "{text}");
        }
    }

    /// Captured from `/usr/sbin/lsof -a -w -n -P -i -p <pid> -F pcfPnT` on
    /// macOS 26 for a process holding a loopback listener and connection
    /// (IPv4 and IPv6), an unconnected UDP socket, a UDP socket connected to
    /// TEST-NET-1 and a TCP connect to it in progress.
    const LSOF_FIXTURE: &str = "p84515\ncPython\nf3\nPTCP\nn127.0.0.1:61372\nTST=LISTEN\nTQR=0\nTQS=0\n\
f4\nPTCP\nn127.0.0.1:61373->127.0.0.1:61372\nTST=ESTABLISHED\nTQR=0\nTQS=0\n\
f5\nPTCP\nn[::1]:61374\nTST=LISTEN\nTQR=0\nTQS=0\n\
f6\nPTCP\nn[::1]:61375->[::1]:61374\nTST=ESTABLISHED\nTQR=0\nTQS=0\n\
f7\nPUDP\nn*:50355\n\
f8\nPUDP\nn192.168.100.162:49433->192.0.2.1:53\n\
f9\nPTCP\nn192.168.100.162:61376->192.0.2.1:443\nTST=SYN_SENT\nTQR=0\nTQS=0\n";

    #[test]
    fn lsof_field_output_is_parsed_and_only_off_loopback_sockets_flagged() {
        let sockets = parse_lsof_fields(LSOF_FIXTURE);
        assert_eq!(sockets.len(), 7, "{sockets:?}");
        assert!(sockets.iter().all(|(pid, cmd, _)| *pid == 84515 && cmd == "Python"));
        let flagged: Vec<(String, Option<String>)> = sockets
            .iter()
            .filter_map(|(_, _, s)| {
                s.off_loopback_endpoint().map(|e| (e.to_string(), s.state.clone()))
            })
            .collect();
        assert_eq!(
            flagged,
            vec![
                ("192.0.2.1:53".to_string(), None),
                ("192.0.2.1:443".to_string(), Some("SYN_SENT".to_string())),
            ]
        );
        let udp_wildcard = &sockets[4].2;
        assert_eq!(udp_wildcard.protocol, "UDP");
        assert_eq!(
            udp_wildcard.local,
            Endpoint {
                ip: None,
                port: Some(50355)
            }
        );
        assert_eq!(udp_wildcard.remote, None);
    }

    #[test]
    fn a_bound_but_unconnected_off_loopback_socket_is_flagged_by_its_local_address() {
        let sockets = parse_lsof_fields("p1\ncx\nf3\nPTCP\nn10.1.2.3:8080\nTST=LISTEN\n");
        assert_eq!(
            sockets[0].2.off_loopback_endpoint(),
            Some(&v4(10, 1, 2, 3, 8080))
        );
    }

    /// The `/proc/net/tcp` and `/proc/net/udp6` layouts of
    /// <https://www.kernel.org/doc/html/latest/networking/proc_net_tcp.html>,
    /// as a little-endian host prints them: a loopback listener on
    /// 127.0.0.1:8080, a connect to 192.0.2.1:443 in SYN_SENT, and a UDP
    /// socket connected to [2001:db8::1]:53.
    #[cfg(target_endian = "little")]
    #[test]
    fn proc_net_tables_are_parsed_by_inode() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1111 1 0000000000000000 100 0 0 10 0\n\
   1: 0A00020F:C350 010200C0:01BB 02 00000001:00000000 01:00000064 00000000  1000        0 2222 2 0000000000000000 200 0 0 10 -1\n";
        let tcp = parse_proc_net_table(tcp, "TCP");
        let listener = &tcp[&1111];
        assert_eq!(listener.local, v4(127, 0, 0, 1, 8080));
        assert_eq!(listener.remote, None);
        assert_eq!(listener.state.as_deref(), Some("LISTEN"));
        assert!(listener.off_loopback_endpoint().is_none());
        let connect = &tcp[&2222];
        assert_eq!(connect.local, v4(15, 2, 0, 10, 50000));
        assert_eq!(connect.remote, Some(v4(192, 0, 2, 1, 443)));
        assert_eq!(connect.state.as_deref(), Some("SYN_SENT"));
        assert_eq!(
            connect.off_loopback_endpoint(),
            Some(&v4(192, 0, 2, 1, 443))
        );

        let udp6 = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n\
  10: 00000000000000000000000001000000:A411 B80D0120000000000000000001000000:0035 01 00000000:00000000 00:00000000 00000000  1000        0 3333 2 0000000000000000 0\n";
        let udp6 = parse_proc_net_table(udp6, "UDP");
        let socket = &udp6[&3333];
        assert_eq!(socket.local.ip, Some("::1".parse().unwrap()));
        assert_eq!(socket.local.port, Some(0xA411));
        let remote = socket.remote.as_ref().expect("connected");
        assert_eq!(remote.ip, Some("2001:db8::1".parse().unwrap()));
        assert_eq!(remote.port, Some(53));
        assert_eq!(socket.state, None);
        assert!(socket.off_loopback_endpoint().is_some());
    }

    #[test]
    fn proc_stat_is_parsed_from_the_last_parenthesis() {
        let stat = "4242 (a (weird) name) S 4241 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10";
        assert_eq!(
            parse_proc_stat(stat),
            Some(ProcInfo {
                ppid: 4241,
                start: 987654,
                name: "a (weird) name".into(),
                zombie: false,
            })
        );
        let zombie =
            "4243 (gone) Z 4241 4243 4243 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987655 0 0";
        assert!(parse_proc_stat(zombie).expect("a zombie's stat").zombie);
        assert_eq!(parse_proc_stat("garbage"), None);
    }

    fn proc(ppid: u32, start: u64) -> ProcInfo {
        ProcInfo {
            ppid,
            start,
            name: format!("p{start}"),
            zombie: false,
        }
    }

    #[test]
    fn the_tree_follows_descendants_survives_reparenting_and_rejects_pid_reuse() {
        // 100 is ours; 200 its child, 300 a grandchild; 400 unrelated.
        let mut table: ProcessTable = [
            (1, proc(0, 1)),
            (100, proc(1, 10)),
            (200, proc(100, 20)),
            (300, proc(200, 30)),
            (400, proc(1, 40)),
        ]
        .into_iter()
        .collect();
        let mut tree = ProcessTree::new(&[100], &table);
        assert_eq!(tree.update(&table), vec![100, 200, 300]);

        // 200 exits; its child 300 is reparented to init and stays ours.
        table.remove(&200);
        table.insert(300, proc(1, 30));
        assert_eq!(tree.update(&table), vec![100, 300]);

        // PID 200 is reused by an unrelated process: not ours.
        table.insert(200, proc(1, 50));
        assert_eq!(tree.update(&table), vec![100, 300]);

        // PID 300 is reused by a new process whose parent is ours: the old
        // identity is dropped and the new child adopted under its own start.
        table.insert(300, proc(100, 60));
        assert_eq!(tree.update(&table), vec![100, 300]);

        // A process whose parent PID is ours but which started before it
        // (the parent's PID was reused) is not adopted.
        table.insert(500, proc(100, 5));
        assert_eq!(tree.update(&table), vec![100, 300]);
        assert_eq!(tree.processes_seen(), 4);
    }

    #[test]
    fn a_report_with_a_violation_fails_and_names_the_endpoint() {
        let report = SocketWatchReport {
            violations: vec![SocketViolation {
                pid: 7,
                process: "agent".into(),
                socket: parse_lsof_fields(
                    "p7\ncagent\nf9\nPTCP\nn10.0.0.2:5->192.0.2.1:443\nTST=SYN_SENT\n",
                )
                .remove(0)
                .2,
                since_start: Duration::from_millis(1500),
                seen_at: UNIX_EPOCH + Duration::from_secs(1),
            }],
            samples: 3,
            processes_seen: 2,
            errors: Vec::new(),
            outlived: Vec::new(),
        };
        let message = std::panic::catch_unwind(|| report.assert_clean("cell"))
            .expect_err("a violation fails")
            .downcast::<String>()
            .expect("a formatted message");
        assert!(message.contains("pid 7 (agent)"), "{message}");
        assert!(message.contains("192.0.2.1:443"), "{message}");
        assert!(message.contains("+1.500s"), "{message}");

        let blind = SocketWatchReport::default();
        assert!(std::panic::catch_unwind(|| blind.assert_clean("cell")).is_err());

        // One failed sample among good ones is an unwatched window: it fails.
        let partly_blind = SocketWatchReport {
            samples: 5,
            processes_seen: 1,
            errors: vec!["+1s: lsof failed".into()],
            ..SocketWatchReport::default()
        };
        let message = std::panic::catch_unwind(|| partly_blind.assert_clean("cell"))
            .expect_err("a failed sample fails")
            .downcast::<String>()
            .expect("a formatted message");
        assert!(message.contains("lsof failed"), "{message}");

        let clean = SocketWatchReport {
            samples: 5,
            processes_seen: 1,
            ..SocketWatchReport::default()
        };
        clean.assert_clean("cell");
    }

    // ── Live: the watcher against processes this test starts ─────────────
    //
    // The helper is this test binary itself, re-run with the filter of
    // `socket_watcher_helper_process` and its mode in the environment, so no
    // tool outside the build is needed. Its non-loopback socket is a UDP
    // socket `connect`ed to TEST-NET-1 (RFC 5737), which sends no packet: a
    // UDP connect only records the peer.

    const HELPER_MODE: &str = "AH_SOCKET_WATCHER_TEST_HELPER";
    const HELPER_DIR: &str = "AH_SOCKET_WATCHER_TEST_DIR";

    /// Not a test of its own: the process the live tests start. Without
    /// `HELPER_MODE` it returns at once.
    #[test]
    fn socket_watcher_helper_process() {
        let Ok(mode) = std::env::var(HELPER_MODE) else {
            return;
        };
        let dir = std::path::PathBuf::from(std::env::var(HELPER_DIR).expect("helper dir"));
        let release = dir.join("release");
        match mode.as_str() {
            // Start a grandchild that holds the socket, and wait for it.
            "parent" => {
                let mut child =
                    helper_command(&dir, "udp-off-loopback").spawn().expect("grandchild");
                child.wait().expect("wait grandchild");
            }
            "udp-off-loopback" | "udp-loopback" => {
                let peer = if mode == "udp-loopback" {
                    "127.0.0.1:9"
                } else {
                    "192.0.2.1:9"
                };
                let socket = std::net::UdpSocket::bind("0.0.0.0:0").expect("bind");
                let ready = match socket.connect(peer) {
                    Ok(()) => format!("ready {}", std::process::id()),
                    Err(error) => format!("unavailable {error}"),
                };
                std::fs::write(dir.join(format!("{mode}.ready")), ready).expect("ready file");
                let deadline = Instant::now() + Duration::from_secs(120);
                while !release.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                drop(socket);
            }
            // Start a grandchild that keeps running, let the watcher see it
            // below this process, and exit without waiting for it: what an
            // `ah` client that outlives its command looks like.
            "orphan-parent" => {
                // Deliberately never waited for: this process exits first,
                // the grandchild is re-parented (and reaped by its new
                // parent once the test ends it), and outliving this process
                // is exactly what the test is about.
                #[allow(clippy::zombie_processes)]
                let _lingering =
                    helper_command(&dir, "linger").spawn().expect("lingering grandchild");
                wait_ready(&dir, "linger");
                // Several samples' worth, with room for a loaded host to
                // delay the watcher thread: the grandchild is found only
                // while this process, its parent, still runs.
                std::thread::sleep(DEFAULT_SAMPLE_INTERVAL * 10);
            }
            "linger" => {
                std::fs::write(
                    dir.join("linger.ready"),
                    format!("ready {}", std::process::id()),
                )
                .expect("ready file");
                let deadline = Instant::now() + Duration::from_secs(120);
                while !release.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            other => panic!("unknown helper mode {other}"),
        }
    }

    fn helper_command(dir: &std::path::Path, mode: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().expect("test executable"));
        cmd.args([
            "--exact",
            "socket_watcher::tests::socket_watcher_helper_process",
            "--nocapture",
        ])
        .env(HELPER_MODE, mode)
        .env(HELPER_DIR, dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        cmd
    }

    /// Wait for `<mode>.ready` and return its content.
    fn wait_ready(dir: &std::path::Path, mode: &str) -> String {
        let path = dir.join(format!("{mode}.ready"));
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if !text.is_empty() {
                    return text;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("helper {mode} never became ready ({})", path.display());
    }

    /// Wait until `watcher` has taken `n` more samples.
    fn wait_samples(watcher: &SocketWatcher, n: usize) {
        let target = watcher.samples() + n;
        let deadline = Instant::now() + Duration::from_secs(120);
        while watcher.samples() < target {
            assert!(Instant::now() < deadline, "the watcher stopped sampling");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_watcher_reports_a_descendants_off_loopback_socket_and_ignores_other_processes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();

        // Not ours: a process holding the same kind of socket, started
        // outside the watched tree.
        let mut outsider = helper_command(dir, "udp-off-loopback").spawn().expect("outsider");
        let outsider_ready = wait_ready(dir, "udp-off-loopback");
        if let Some(reason) = outsider_ready.strip_prefix("unavailable ") {
            std::fs::write(dir.join("release"), "").expect("release");
            let _ = outsider.wait();
            ci_skip_tracker::record_skipped_test(
                &ci_skip_tracker::current_test_name(),
                &format!("this host cannot connect a UDP socket to TEST-NET-1: {reason}"),
            );
            return;
        }

        // Ours, loopback only: the root of the first watch.
        let mut loopback = helper_command(dir, "udp-loopback").spawn().expect("loopback helper");
        wait_ready(dir, "udp-loopback");
        let watcher =
            SocketWatcher::start(&[loopback.id()], Duration::from_millis(50)).expect("watcher");
        wait_samples(&watcher, 3);
        let report = watcher.stop();
        report.assert_clean("a loopback-only root beside an unrelated off-loopback process");
        assert_eq!(report.processes_seen, 1);

        // Ours, off loopback, in a grandchild of the root.
        let pdir = dir.join("tree");
        std::fs::create_dir(&pdir).expect("tree dir");
        let mut parent = helper_command(&pdir, "parent").spawn().expect("parent helper");
        let watcher =
            SocketWatcher::start(&[parent.id()], Duration::from_millis(50)).expect("watcher");
        let ready = wait_ready(&pdir, "udp-off-loopback");
        let grandchild: u32 = ready
            .strip_prefix("ready ")
            .and_then(|pid| pid.trim().parse().ok())
            .unwrap_or_else(|| panic!("grandchild ready line: {ready}"));
        wait_samples(&watcher, 3);
        std::fs::write(pdir.join("release"), "").expect("release tree");
        parent.wait().expect("wait parent");
        let report = watcher.stop();

        // A process outside the command's tree (as a detached daemon is) is
        // watched when it is passed as an extra root: the outsider, beside a
        // command that exits at once (this binary running no test).
        let outsider_pid = outsider.id();
        let mut quick = Command::new(std::env::current_exe().expect("test executable"));
        quick.args([
            "--exact",
            "socket_watcher::tests::socket_watcher_helper_process",
        ]);
        let (quick_output, extra_report) =
            output_with_socket_watch(&mut quick, &[outsider_pid]).expect("watched command");
        assert!(quick_output.status.success(), "{quick_output:?}");
        assert!(
            extra_report.violations.iter().any(|v| v.pid == outsider_pid),
            "an extra root's socket is reported: {extra_report:?}"
        );

        std::fs::write(dir.join("release"), "").expect("release");
        outsider.wait().expect("wait outsider");
        loopback.wait().expect("wait loopback");

        assert!(
            report.violations.iter().all(|v| v.pid != outsider_pid),
            "an unrelated process is never watched: {:?}",
            report.violations
        );
        let violation = report
            .violations
            .iter()
            .find(|v| v.pid == grandchild)
            .unwrap_or_else(|| panic!("the grandchild's socket is reported: {report:?}"));
        assert_eq!(violation.socket.protocol, "UDP");
        assert_eq!(
            violation.socket.remote,
            Some(v4(192, 0, 2, 1, 9)),
            "{violation}"
        );
        assert!(report.processes_seen >= 2, "{report:?}");
        assert!(
            std::panic::catch_unwind(|| report.assert_clean("tree")).is_err(),
            "a violation fails the cell"
        );
    }

    /// Whether `pid` still runs (exists and is not a zombie).
    fn runs(pid: u32) -> bool {
        read_process_table()
            .expect("process table")
            .get(&pid)
            .is_some_and(|info| !info.zombie)
    }

    /// A process below the watched command that outlives it is listed and
    /// ended before `output_with_socket_watch` returns; a process outside the
    /// command's tree, an extra root included, is left running.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_descendant_that_outlives_the_command_is_ended_and_others_are_not() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside_dir = tmp.path().join("outside");
        std::fs::create_dir(&outside_dir).expect("outside dir");
        let mut outsider = helper_command(&outside_dir, "linger").spawn().expect("outsider");
        wait_ready(&outside_dir, "linger");

        let tree_dir = tmp.path().join("tree");
        std::fs::create_dir(&tree_dir).expect("tree dir");
        let mut parent = helper_command(&tree_dir, "orphan-parent");
        let (output, report) =
            output_with_socket_watch(&mut parent, &[outsider.id()]).expect("watched command");
        assert!(output.status.success(), "{output:?}");

        let ready = std::fs::read_to_string(tree_dir.join("linger.ready")).expect("ready line");
        let grandchild: u32 = ready
            .strip_prefix("ready ")
            .and_then(|pid| pid.trim().parse().ok())
            .unwrap_or_else(|| panic!("grandchild ready line: {ready}"));
        assert_eq!(
            report.outlived.iter().map(|process| process.pid).collect::<Vec<_>>(),
            vec![grandchild],
            "the grandchild, and only it, outlived the command: {report:?}"
        );
        assert!(
            !runs(grandchild),
            "the grandchild was ended before the call returned"
        );
        assert!(
            runs(outsider.id()),
            "a process outside the command's tree is left alone"
        );

        std::fs::write(outside_dir.join("release"), "").expect("release");
        outsider.wait().expect("wait outsider");
    }

    /// A recorded process whose PID now has another start time is not
    /// signalled: the PID belongs to someone else.
    #[test]
    fn a_reused_pid_is_not_terminated() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut bystander = helper_command(tmp.path(), "linger").spawn().expect("bystander");
        wait_ready(tmp.path(), "linger");
        let table = read_process_table().expect("process table");
        let info = table.get(&bystander.id()).expect("bystander in the table");
        let stale = TrackedProcess {
            pid: bystander.id(),
            start: info.start.wrapping_sub(1),
            name: info.name.clone(),
        };
        terminate_outlived(&[stale], Duration::from_millis(100)).expect("nothing to end");
        assert!(runs(bystander.id()), "the bystander was not signalled");

        std::fs::write(tmp.path().join("release"), "").expect("release");
        bystander.wait().expect("wait bystander");
    }
}
