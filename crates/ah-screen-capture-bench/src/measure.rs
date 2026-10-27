// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resource accounting for a **process tree**: CPU time, proportional set
//! size (PSS) and GPU engine time, sampled from `/proc` on Linux.
//!
//! A pipeline is a worker process and whatever it spawns (`guiassert serve`,
//! `guiassert` CLI children, `ffmpeg`). Its exact CPU time comes from
//! `getrusage(RUSAGE_CHILDREN)` once it is reaped (see `runner.rs`); while it
//! runs, [`TreeSampler`] reads every process of the tree once per sampling
//! period for memory and GPU, and to cross-check the CPU figure.
//!
//! - CPU: `utime + stime + cutime + cstime` of every live process of the tree
//!   (`proc_pid_stat(5)` fields 14–17). A child that exits and is reaped by
//!   its parent moves from the first two into the parent's last two, so the
//!   sum never drops while the root is alive.
//! - Memory: `Pss` of `/proc/<pid>/smaps_rollup`, summed (PSS splits shared
//!   pages between their users, so the sum over a tree does not count a
//!   shared library once per process).
//! - GPU: the DRM client usage stats in `/proc/<pid>/fdinfo/<fd>`
//!   (`drm-engine-<name>: <ns> ns`, keyed by `drm-client-id`;
//!   <https://docs.kernel.org/gpu/drm-usage-stats.html>), the cumulative busy
//!   time per engine. No privilege is needed for a process of one's own uid.
//!
//! macOS and Windows have their own sources (`proc_pid_rusage`, the Windows
//! job-object accounting, IOKit and the D3DKMT statistics); they are not
//! implemented, and the benchmark reports those platforms as pending.

use std::collections::{BTreeMap, BTreeSet};

/// One reading of a process tree.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TreeReading {
    pub pids: usize,
    pub cpu_ticks: u64,
    pub pss_kib: u64,
    /// `(client id, engine)` → cumulative busy ns.
    pub gpu_ns: BTreeMap<(u64, String), u64>,
}

/// Accumulates readings over a run.
#[derive(Debug, Clone, Default)]
pub struct TreeStats {
    pub readings: usize,
    pub first_cpu_ticks: Option<u64>,
    pub last_cpu_ticks: u64,
    pub pss_sum_kib: u128,
    pub pss_peak_kib: u64,
    /// Highest cumulative ns seen per (client, engine).
    pub gpu_ns: BTreeMap<(u64, String), u64>,
}

impl TreeStats {
    pub fn add(&mut self, reading: &TreeReading) {
        self.readings += 1;
        self.first_cpu_ticks.get_or_insert(reading.cpu_ticks);
        self.last_cpu_ticks = self.last_cpu_ticks.max(reading.cpu_ticks);
        self.pss_sum_kib += u128::from(reading.pss_kib);
        self.pss_peak_kib = self.pss_peak_kib.max(reading.pss_kib);
        for (key, ns) in &reading.gpu_ns {
            let slot = self.gpu_ns.entry(key.clone()).or_insert(0);
            *slot = (*slot).max(*ns);
        }
    }

    pub fn mean_pss_kib(&self) -> f64 {
        if self.readings == 0 {
            0.0
        } else {
            self.pss_sum_kib as f64 / self.readings as f64
        }
    }

    /// Busy seconds per engine, over every client the tree opened.
    pub fn gpu_seconds_by_engine(&self) -> BTreeMap<String, f64> {
        let mut out = BTreeMap::new();
        for ((_, engine), ns) in &self.gpu_ns {
            *out.entry(engine.clone()).or_insert(0.0) += *ns as f64 / 1e9;
        }
        out
    }
}

/// Parse the fields after `comm` of a `/proc/<pid>/stat` line: returns
/// `(ppid, utime + stime + cutime + cstime)`.
///
/// `comm` may contain spaces and parentheses, so the line is split at its
/// **last** `)` (as `proc_pid_stat(5)` advises).
pub fn parse_stat(line: &str) -> Option<(i32, u64)> {
    let rest = &line[line.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After comm: state(3) ppid(4) … utime(14) stime(15) cutime(16) cstime(17).
    let field = |n: usize| fields.get(n - 3).copied();
    let ppid = field(4)?.parse().ok()?;
    let mut ticks = 0u64;
    for n in 14..=17 {
        // cutime/cstime are signed in the kernel ABI but never negative.
        ticks += field(n)?.parse::<i64>().ok()?.max(0) as u64;
    }
    Some((ppid, ticks))
}

/// Parse `Pss:` (kB) out of a `smaps_rollup` file.
pub fn parse_pss_kib(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("Pss:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
}

/// Parse a `kB` field (`VmRSS:`, `VmHWM:` …) of `/proc/<pid>/status`.
pub fn parse_status_kib(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
}

/// Resident set size of one process in KiB (`VmRSS`); `None` where `/proc`
/// is not available or the process is gone.
pub fn process_rss_kib(pid: i32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|t| parse_status_kib(&t, "VmRSS:"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Parse the DRM usage stats of one fdinfo file: `Some((client id, [(engine,
/// ns)]))` when the fd is a DRM client that reports engine time.
pub fn parse_drm_fdinfo(text: &str) -> Option<(u64, Vec<(String, u64)>)> {
    let mut client = None;
    let mut engines = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("drm-client-id:") {
            client = v.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("drm-engine-") {
            // `drm-engine-capacity-<name>` is a count, not a time.
            if rest.starts_with("capacity-") {
                continue;
            }
            if let Some((name, value)) = rest.split_once(':') {
                let value = value.trim();
                if let Some(ns) = value.strip_suffix("ns").and_then(|n| n.trim().parse().ok()) {
                    engines.push((name.trim().to_string(), ns));
                }
            }
        }
    }
    Some((client?, engines)).filter(|(_, e)| !e.is_empty())
}

/// The pids of the trees rooted at `roots`, given every `(pid, ppid)`.
pub fn descendants(roots: &[i32], parents: &[(i32, i32)]) -> BTreeSet<i32> {
    let mut children: BTreeMap<i32, Vec<i32>> = BTreeMap::new();
    for (pid, ppid) in parents {
        children.entry(*ppid).or_default().push(*pid);
    }
    let alive: BTreeSet<i32> = parents.iter().map(|(p, _)| *p).collect();
    let mut out = BTreeSet::new();
    let mut stack: Vec<i32> = roots.iter().copied().filter(|r| alive.contains(r)).collect();
    while let Some(pid) = stack.pop() {
        if out.insert(pid) {
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::fs;

    /// Every live process: `(pid, ppid, cpu ticks)`.
    fn all_processes() -> Vec<(i32, i32, u64)> {
        let Ok(dir) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        dir.filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
            .filter_map(|pid| {
                let line = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                let (ppid, ticks) = parse_stat(&line)?;
                Some((pid, ppid, ticks))
            })
            .collect()
    }

    /// Read the trees rooted at `roots` once. A process that exits between
    /// the listing and its read is skipped (its time is in its parent's
    /// `cutime` once reaped).
    pub fn read_tree(roots: &[i32]) -> TreeReading {
        let procs = all_processes();
        let parents: Vec<(i32, i32)> = procs.iter().map(|(p, pp, _)| (*p, *pp)).collect();
        let ticks: BTreeMap<i32, u64> = procs.iter().map(|(p, _, t)| (*p, *t)).collect();
        let mut reading = TreeReading::default();
        for pid in descendants(roots, &parents) {
            reading.pids += 1;
            reading.cpu_ticks += ticks.get(&pid).copied().unwrap_or(0);
            if let Some(kib) = fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
                .ok()
                .as_deref()
                .and_then(parse_pss_kib)
            {
                reading.pss_kib += kib;
            }
            if let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fdinfo")) {
                for fd in fds.filter_map(|e| e.ok()) {
                    let Ok(text) = fs::read_to_string(fd.path()) else {
                        continue;
                    };
                    if let Some((client, engines)) = parse_drm_fdinfo(&text) {
                        for (engine, ns) in engines {
                            let slot = reading.gpu_ns.entry((client, engine)).or_insert(0);
                            *slot = (*slot).max(ns);
                        }
                    }
                }
            }
        }
        reading
    }

    /// Clock ticks per second for `/proc/<pid>/stat` times.
    pub fn clock_ticks_per_second() -> u64 {
        nix::unistd::sysconf(nix::unistd::SysconfVar::CLK_TCK)
            .ok()
            .flatten()
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0)
            .unwrap_or(100)
    }
}

#[cfg(target_os = "linux")]
pub use linux::{clock_ticks_per_second, read_tree};

/// CPU seconds of every reaped descendant of this process so far
/// (`getrusage(RUSAGE_CHILDREN)`, user + system).
#[cfg(unix)]
pub fn reaped_children_cpu_seconds() -> f64 {
    use nix::sys::resource::{UsageWho, getrusage};
    match getrusage(UsageWho::RUSAGE_CHILDREN) {
        Ok(usage) => {
            let tv = |t: nix::sys::time::TimeVal| t.tv_sec() as f64 + t.tv_usec() as f64 / 1e6;
            tv(usage.user_time()) + tv(usage.system_time())
        }
        Err(_) => f64::NAN,
    }
}

/// A battery's state, where the host has one.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum BatteryReading {
    /// No battery: a desktop or server.
    Absent,
    /// A battery, with its energy in µWh and whether it is discharging.
    Present {
        name: String,
        energy_uwh: u64,
        discharging: bool,
    },
}

/// Read the first battery of a Linux `power_supply` class directory
/// (`/sys/class/power_supply`; parameterized for tests).
/// <https://www.kernel.org/doc/html/latest/power/power_supply_class.html>
pub fn read_battery(class_dir: &std::path::Path) -> BatteryReading {
    let Ok(entries) = std::fs::read_dir(class_dir) else {
        return BatteryReading::Absent;
    };
    let mut names: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    names.sort();
    for dir in names {
        let read =
            |f: &str| std::fs::read_to_string(dir.join(f)).ok().map(|s| s.trim().to_string());
        if read("type").as_deref() != Some("Battery") {
            continue;
        }
        let num = |f: &str| read(f).and_then(|v| v.parse::<u64>().ok());
        // energy_now (µWh), or charge_now (µAh) × voltage_now (µV) / 1e6.
        let energy = num("energy_now").or_else(|| {
            Some(
                (u128::from(num("charge_now")?) * u128::from(num("voltage_now")?) / 1_000_000)
                    as u64,
            )
        });
        if let Some(energy_uwh) = energy {
            return BatteryReading::Present {
                name: dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                energy_uwh,
                discharging: read("status").as_deref() == Some("Discharging"),
            };
        }
    }
    BatteryReading::Absent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_with_hostile_comm_parse() {
        // comm "(a) b)" contains a space and a parenthesis.
        let line = "42 ((a) b)) S 7 42 42 0 -1 4194304 1 0 0 0 11 22 33 44 20 0 1 0 1 1 1";
        assert_eq!(parse_stat(line), Some((7, 11 + 22 + 33 + 44)));
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn pss_is_read_from_smaps_rollup() {
        let text = "00400000-7fff [rollup]\nRss:  2048 kB\nPss:  1536 kB\nPss_Anon: 1000 kB\n";
        assert_eq!(parse_pss_kib(text), Some(1536));
        assert_eq!(parse_pss_kib("Rss: 1 kB\n"), None);
        let status = "Name:\tguiassert\nVmHWM:\t  9000 kB\nVmRSS:\t  8192 kB\n";
        assert_eq!(parse_status_kib(status, "VmRSS:"), Some(8192));
        assert_eq!(parse_status_kib(status, "VmSwap:"), None);
    }

    #[test]
    fn drm_fdinfo_engine_times_are_parsed_and_capacity_is_skipped() {
        let text = "pos:\t0\ndrm-driver:\ti915\ndrm-client-id:\t29854\n\
                    drm-engine-render:\t32925620 ns\ndrm-engine-video:\t19004388 ns\n\
                    drm-engine-capacity-video:\t2\n";
        let (client, engines) = parse_drm_fdinfo(text).unwrap();
        assert_eq!(client, 29854);
        assert_eq!(
            engines,
            [
                ("render".to_string(), 32_925_620),
                ("video".to_string(), 19_004_388)
            ]
        );
        assert_eq!(
            parse_drm_fdinfo("pos:\t0\nflags:\t02\n"),
            None,
            "not a DRM fd"
        );
    }

    #[test]
    fn descendants_follow_parent_links_only_from_live_roots() {
        let parents = [(1, 0), (10, 1), (11, 10), (12, 10), (20, 1), (30, 99)];
        assert_eq!(descendants(&[10], &parents), BTreeSet::from([10, 11, 12]));
        assert_eq!(descendants(&[10, 20], &parents).len(), 4);
        assert!(
            descendants(&[77], &parents).is_empty(),
            "a dead root has no tree"
        );
    }

    #[test]
    fn stats_keep_peaks_and_monotonic_gpu_counters() {
        let mut stats = TreeStats::default();
        let mut r = TreeReading {
            pids: 2,
            cpu_ticks: 10,
            pss_kib: 100,
            gpu_ns: BTreeMap::from([((1, "video".to_string()), 5_000_000_000)]),
        };
        stats.add(&r);
        r.cpu_ticks = 30;
        r.pss_kib = 300;
        r.gpu_ns.clear(); // the client closed its fd: the last value stands
        stats.add(&r);
        assert_eq!(stats.first_cpu_ticks, Some(10));
        assert_eq!(stats.last_cpu_ticks, 30);
        assert_eq!(stats.pss_peak_kib, 300);
        assert_eq!(stats.mean_pss_kib(), 200.0);
        assert_eq!(stats.gpu_seconds_by_engine()["video"], 5.0);
    }

    #[test]
    fn batteries_are_found_by_type_and_absent_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_battery(dir.path()), BatteryReading::Absent);
        let ac = dir.path().join("AC");
        std::fs::create_dir(&ac).unwrap();
        std::fs::write(ac.join("type"), "Mains\n").unwrap();
        assert_eq!(read_battery(dir.path()), BatteryReading::Absent);
        let bat = dir.path().join("BAT0");
        std::fs::create_dir(&bat).unwrap();
        std::fs::write(bat.join("type"), "Battery\n").unwrap();
        std::fs::write(bat.join("charge_now"), "2000000\n").unwrap();
        std::fs::write(bat.join("voltage_now"), "12000000\n").unwrap();
        std::fs::write(bat.join("status"), "Discharging\n").unwrap();
        assert_eq!(
            read_battery(dir.path()),
            BatteryReading::Present {
                name: "BAT0".into(),
                energy_uwh: 24_000_000,
                discharging: true
            }
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reading_this_process_sees_itself() {
        let reading = read_tree(&[std::process::id() as i32]);
        assert!(reading.pids >= 1);
        assert!(reading.pss_kib > 0);
        assert!(process_rss_kib(std::process::id() as i32).is_some_and(|kib| kib > 0));
        assert!(clock_ticks_per_second() > 0);
    }
}
