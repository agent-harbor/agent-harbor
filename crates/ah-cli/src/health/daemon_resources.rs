// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Descriptor and UDP-socket pressure of the daemon (`daemon.fd-pressure`,
//! `daemon.udp-sockets`, `daemon.host-udp-pressure`; `specs/CLI/repo.md` §
//! "Check registry and issues").
//!
//! Why it exists: on 2026-11-13 a daemon's leaked QUIC client sockets took every
//! ephemeral UDP port of a CI host and DNS died with them
//! (`issues/2026-11-14-the-enrollment-pool-leaks-a-quic-udp-socket-per-reconnect.org`).
//! A leak like that is visible in `/proc` for days beforehand.
//!
//! Everything here reads files under a `proc_root` (`/proc` in production) and
//! connects to nothing, so a wedged daemon cannot hang the check. Taking the root
//! as a parameter is what makes the thresholds testable without leaking real
//! sockets: the tests build a small fake `/proc`, plus one test over the real
//! `/proc/self`. Linux only; elsewhere, and when another user's `/proc/<pid>/fd`
//! is unreadable, the readers return `None` and no finding is raised.

use std::collections::HashSet;
use std::path::Path;

use super::checks::{Finding, FixRef, Severity};

/// More than this many descriptors is a warning whatever the limit is.
pub const FD_WARN_COUNT: usize = 4096;
/// Share of the soft `RLIMIT_NOFILE` that is a warning / an error.
pub const FD_WARN_PERCENT: u64 = 50;
pub const FD_ERROR_PERCENT: u64 = 80;
/// A healthy daemon holds a handful of UDP sockets (one QUIC client endpoint,
/// the resolver relay); this many is a leak in progress.
pub const UDP_WARN_COUNT: usize = 64;
pub const UDP_ERROR_COUNT: usize = 1024;
/// Share of the host's ephemeral port range that is a warning / an error.
pub const HOST_UDP_WARN_PERCENT: u64 = 25;
pub const HOST_UDP_ERROR_PERCENT: u64 = 50;

/// What the daemon process holds open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonResources {
    pub open_fds: usize,
    /// The soft `Max open files` limit, `None` when unlimited or unreadable.
    pub fd_limit: Option<u64>,
    pub udp_sockets: usize,
}

/// The host's UDP load against its ephemeral port range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostUdp {
    pub inuse: u64,
    /// Ports available to ephemeral binds (`ip_local_port_range`).
    pub ephemeral_ports: u64,
}

/// Read the descriptor counts of `pid`. `None` when its fd table is unreadable.
pub fn read_daemon_resources(proc_root: &Path, pid: u32) -> Option<DaemonResources> {
    let pid_dir = proc_root.join(pid.to_string());
    let fds = std::fs::read_dir(pid_dir.join("fd")).ok()?;
    let udp_inodes = udp_socket_inodes(proc_root, pid);
    let mut open_fds = 0usize;
    let mut udp_sockets = 0usize;
    for entry in fds.flatten() {
        open_fds += 1;
        let inode = std::fs::read_link(entry.path())
            .ok()
            .and_then(|target| socket_inode(&target.to_string_lossy()));
        if inode.is_some_and(|inode| udp_inodes.contains(&inode)) {
            udp_sockets += 1;
        }
    }
    let fd_limit = std::fs::read_to_string(pid_dir.join("limits"))
        .ok()
        .and_then(|limits| soft_nofile_limit(&limits));
    Some(DaemonResources {
        open_fds,
        fd_limit,
        udp_sockets,
    })
}

/// Read the UDP socket count and ephemeral port range of the network namespace
/// `pid` lives in (`/proc/<pid>/net/*`, not `/proc/net/*`, which is the reader's
/// namespace: a daemon in a container would otherwise be measured against the
/// wrong host).
pub fn read_host_udp(proc_root: &Path, pid: u32) -> Option<HostUdp> {
    let net = proc_root.join(pid.to_string()).join("net");
    let sockstat = std::fs::read_to_string(net.join("sockstat")).ok()?;
    let inuse = sockstat_udp_inuse(&sockstat, "UDP:")?
        // IPv6 sockets are counted in their own file and their own row.
        + std::fs::read_to_string(net.join("sockstat6"))
            .ok()
            .and_then(|text| sockstat_udp_inuse(&text, "UDP6:"))
            .unwrap_or(0);
    let range = std::fs::read_to_string(proc_root.join("sys/net/ipv4/ip_local_port_range")).ok()?;
    let mut ports = range.split_whitespace().map(str::parse::<u64>);
    let (low, high) = (ports.next()?.ok()?, ports.next()?.ok()?);
    Some(HostUdp {
        inuse,
        ephemeral_ports: high.checked_sub(low)?.saturating_add(1),
    })
}

/// `inuse` of the `UDP:` (or `UDP6:`) row of a sockstat file.
fn sockstat_udp_inuse(sockstat: &str, row: &str) -> Option<u64> {
    sockstat.lines().find_map(|line| {
        let mut words = line.strip_prefix(row)?.split_whitespace();
        words.find(|w| *w == "inuse")?;
        words.next()?.parse::<u64>().ok()
    })
}

/// Inodes of every UDP socket in `pid`'s network namespace (IPv4 and IPv6 tables).
fn udp_socket_inodes(proc_root: &Path, pid: u32) -> HashSet<u64> {
    let mut inodes = HashSet::new();
    for table in ["udp", "udp6"] {
        let path = proc_root.join(pid.to_string()).join("net").join(table);
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        // Columns: sl local rem st tx:rx tr:when retrnsmt uid timeout inode ...
        for line in text.lines().skip(1) {
            if let Some(inode) = line.split_whitespace().nth(9).and_then(|w| w.parse().ok()) {
                inodes.insert(inode);
            }
        }
    }
    inodes
}

/// `socket:[12345]` -> `12345`.
fn socket_inode(link_target: &str) -> Option<u64> {
    link_target.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
}

/// The soft limit of the `Max open files` row of `/proc/<pid>/limits`.
fn soft_nofile_limit(limits: &str) -> Option<u64> {
    let row = limits.lines().find(|l| l.starts_with("Max open files"))?;
    let soft = row.strip_prefix("Max open files")?.split_whitespace().next()?;
    soft.parse().ok() // "unlimited" parses to None
}

fn severity(value: u64, warn: u64, error: u64) -> Option<Severity> {
    if value > error {
        Some(Severity::Error)
    } else if value > warn {
        Some(Severity::Warning)
    } else {
        None
    }
}

/// The findings for what was read. A healthy daemon yields none.
pub fn findings(pid: u32, daemon: &DaemonResources, host: Option<&HostUdp>) -> Vec<Finding> {
    let fix = || Some(FixRef::health("fix-daemon", true, false));
    let mut out = Vec::new();

    // Descriptors: the count threshold and the share of the limit, whichever is worse.
    let by_count = (daemon.open_fds > FD_WARN_COUNT).then_some(Severity::Warning);
    let by_limit = daemon.fd_limit.filter(|l| *l > 0).and_then(|limit| {
        // Percent of the limit, rounded down; u128 so a huge limit cannot overflow.
        let pct = (daemon.open_fds as u128 * 100 / u128::from(limit)) as u64;
        severity(pct, FD_WARN_PERCENT, FD_ERROR_PERCENT)
    });
    if let Some(sev) = [by_count, by_limit].into_iter().flatten().max_by_key(rank) {
        out.push(Finding {
            id: "daemon.fd-pressure".to_string(),
            severity: sev,
            summary: format!(
                "The Agent Harbor daemon (pid {pid}) holds {} open file descriptors.",
                daemon.open_fds
            ),
            detail: Some(match daemon.fd_limit {
                Some(limit) => format!("Its soft limit is {limit}. A climbing count is a leak."),
                None => "A climbing count is a leak.".to_string(),
            }),
            fix: fix(),
        });
    }

    if let Some(sev) = severity(
        daemon.udp_sockets as u64,
        UDP_WARN_COUNT as u64,
        UDP_ERROR_COUNT as u64,
    ) {
        out.push(Finding {
            id: "daemon.udp-sockets".to_string(),
            severity: sev,
            summary: format!(
                "The Agent Harbor daemon (pid {pid}) holds {} UDP sockets.",
                daemon.udp_sockets
            ),
            detail: Some(
                "A healthy daemon holds a handful. Each leaked one takes an ephemeral port \
                 from every program on the host."
                    .to_string(),
            ),
            fix: fix(),
        });
    }

    if let Some(host) = host.filter(|h| h.ephemeral_ports > 0) {
        let pct = host.inuse.saturating_mul(100) / host.ephemeral_ports;
        if let Some(sev) = severity(pct, HOST_UDP_WARN_PERCENT, HOST_UDP_ERROR_PERCENT) {
            out.push(Finding {
                id: "daemon.host-udp-pressure".to_string(),
                severity: sev,
                summary: format!(
                    "This host has {} UDP sockets in use, {pct}% of its {} ephemeral ports.",
                    host.inuse, host.ephemeral_ports
                ),
                detail: Some(
                    "When the ports run out, DNS and every other UDP client on the host fail."
                        .to_string(),
                ),
                fix: None,
            });
        }
    }
    out
}

fn rank(s: &Severity) -> u8 {
    match s {
        Severity::Info => 0,
        Severity::Warning => 1,
        Severity::Error => 2,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn res(open_fds: usize, fd_limit: Option<u64>, udp_sockets: usize) -> DaemonResources {
        DaemonResources {
            open_fds,
            fd_limit,
            udp_sockets,
        }
    }

    fn ids(f: &[Finding]) -> Vec<&str> {
        f.iter().map(|f| f.id.as_str()).collect()
    }

    #[test]
    fn a_healthy_daemon_raises_nothing() {
        let host = HostUdp {
            inuse: 64,
            ephemeral_ports: 28_232,
        };
        assert!(findings(1, &res(120, Some(1_048_576), 3), Some(&host)).is_empty());
    }

    /// The numbers of the 2026-11-13 incident.
    #[test]
    fn the_incident_raises_all_three() {
        let host = HostUdp {
            inuse: 28_241,
            ephemeral_ports: 28_232,
        };
        let f = findings(
            2_398_886,
            &res(28_400, Some(1_048_576), 28_241),
            Some(&host),
        );
        assert_eq!(
            ids(&f),
            [
                "daemon.fd-pressure",
                "daemon.udp-sockets",
                "daemon.host-udp-pressure"
            ]
        );
        // 28 400 of 1 048 576 descriptors is 2 % of the limit but over the count
        // threshold: a warning. The sockets and the host port range are errors.
        let sev: Vec<Severity> = f.iter().map(|f| f.severity).collect();
        assert_eq!(sev, [Severity::Warning, Severity::Error, Severity::Error]);
        assert!(f[1].summary.contains("28241"));
    }

    #[test]
    fn the_limit_share_escalates_independently_of_the_count() {
        let warn = findings(1, &res(600, Some(1000), 0), None);
        assert_eq!(warn[0].severity, Severity::Warning);
        let error = findings(1, &res(900, Some(1000), 0), None);
        assert_eq!(error[0].severity, Severity::Error);
        // At the threshold itself nothing fires.
        assert!(findings(1, &res(500, Some(1000), 0), None).is_empty());
    }

    #[test]
    fn an_unlimited_or_zero_limit_does_not_divide_by_zero() {
        assert!(findings(1, &res(100, None, 0), None).is_empty());
        assert!(findings(1, &res(100, Some(0), 0), None).is_empty());
        assert!(
            findings(
                1,
                &res(1, Some(10), 0),
                Some(&HostUdp {
                    inuse: 5,
                    ephemeral_ports: 0
                })
            )
            .is_empty()
        );
    }

    fn fake_proc(dir: &Path) {
        use std::os::unix::fs::symlink;
        std::fs::create_dir_all(dir.join("42/fd")).unwrap();
        std::fs::create_dir_all(dir.join("42/net")).unwrap();
        std::fs::create_dir_all(dir.join("sys/net/ipv4")).unwrap();
        // fd 0 and 1: UDP sockets (inodes 100 v4, 200 v6); fd 2: TCP socket; fd 3: a file.
        symlink("socket:[100]", dir.join("42/fd/0")).unwrap();
        symlink("socket:[200]", dir.join("42/fd/1")).unwrap();
        symlink("socket:[300]", dir.join("42/fd/2")).unwrap();
        symlink("/dev/null", dir.join("42/fd/3")).unwrap();
        std::fs::write(
            dir.join("42/net/udp"),
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n\
             1: 00000000:8000 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 100 2 0000000000000000 0\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("42/net/udp6"),
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n\
             1: 00000000000000000000000000000000:8001 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 200 2 0000000000000000 0\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("42/limits"),
            "Limit                     Soft Limit           Hard Limit           Units\n\
             Max open files            1024                 524288               files\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("42/net/sockstat"),
            "sockets: used 500\nTCP: inuse 10 orphan 0 tw 0 alloc 12 mem 1\nUDP: inuse 28241 mem 5\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("42/net/sockstat6"),
            "TCP6: inuse 1\nUDP6: inuse 9\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("sys/net/ipv4/ip_local_port_range"),
            "32768\t60999\n",
        )
        .unwrap();
    }

    #[test]
    fn the_readers_parse_a_proc_tree() {
        let dir = tempfile::tempdir().unwrap();
        fake_proc(dir.path());
        assert_eq!(
            read_daemon_resources(dir.path(), 42),
            Some(res(4, Some(1024), 2)),
            "two UDP sockets of four descriptors; the TCP socket and the file are not UDP"
        );
        assert_eq!(
            read_host_udp(dir.path(), 42),
            Some(HostUdp {
                inuse: 28_250,
                ephemeral_ports: 28_232
            })
        );
    }

    #[test]
    fn an_unreadable_process_yields_none_not_a_finding() {
        let dir = tempfile::tempdir().unwrap();
        fake_proc(dir.path());
        assert_eq!(read_daemon_resources(dir.path(), 999), None);
        assert_eq!(read_host_udp(&dir.path().join("missing"), 42), None);
    }

    #[test]
    fn an_unlimited_limit_row_reads_as_no_limit() {
        assert_eq!(
            soft_nofile_limit(
                "Max open files            unlimited            unlimited            files\n"
            ),
            None
        );
    }

    /// The real `/proc`, so the fake tree cannot drift from the kernel's format:
    /// this process holds a UDP socket we bound, and the reader sees it.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_real_proc_counts_a_bound_udp_socket() {
        let _socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let got = read_daemon_resources(Path::new("/proc"), std::process::id())
            .expect("own fd table is readable");
        assert!(got.udp_sockets >= 1, "{got:?}");
        assert!(got.open_fds >= got.udp_sockets);
        assert!(read_host_udp(Path::new("/proc"), std::process::id()).is_some());
    }
}
