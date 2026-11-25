// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Samples of the hub process from Linux `/proc`: CPU time, read syscall
//! bytes (`rchar`), disk reads (`read_bytes`) and RSS. Reading these never
//! pauses or signals the process. `/proc/<pid>/io` needs the same user (or
//! root); when it is unreadable the I/O fields are absent.

use serde::Serialize;

/// One reading of the process's cumulative counters.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct ProcSample {
    /// utime + stime, in clock ticks.
    pub cpu_ticks: u64,
    pub rchar: Option<u64>,
    pub read_bytes: Option<u64>,
    pub rss_kb: u64,
}

/// `sysconf(_SC_CLK_TCK)` is 100 on every Linux target we run on; the kernel
/// ABI fixes USER_HZ at 100 for `/proc/<pid>/stat`.
pub const CLOCK_TICKS_PER_SEC: f64 = 100.0;

pub fn sample(pid: u32) -> Option<ProcSample> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the command name, which is parenthesized and may hold
    // spaces: state is field 3, utime 14, stime 15 (proc(5)).
    let rest = &stat[stat.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;

    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss_kb = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let (rchar, read_bytes) = match std::fs::read_to_string(format!("/proc/{pid}/io")) {
        Ok(io) => (field(&io, "rchar:"), field(&io, "read_bytes:")),
        Err(_) => (None, None),
    };
    Some(ProcSample {
        cpu_ticks: utime + stime,
        rchar,
        read_bytes,
        rss_kb,
    })
}

fn field(text: &str, name: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(name))
        .and_then(|v| v.trim().parse().ok())
}

// Its only test reads `/proc`, so the module exists only on Linux; on other
// targets it would hold nothing but an unused `use super::*`, which
// `-D warnings` refuses.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[cfg(target_os = "linux")]
    use super::*;

    #[test]
    fn samples_this_process() {
        let s = sample(std::process::id()).expect("sample self");
        assert!(s.rss_kb > 0);
        assert!(s.rchar.is_some());
    }
}
