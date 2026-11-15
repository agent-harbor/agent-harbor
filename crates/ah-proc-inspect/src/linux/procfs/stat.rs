// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parser for `/proc/[pid]/stat` files.
//!
//! The stat file contains status information about the process. It is a
//! single line with space-separated fields. The most challenging aspect
//! of parsing this file is that the `comm` field (field 2) can contain
//! spaces and parentheses, so it must be extracted by matching the first
//! and last parentheses.
//!
//! # Format (Linux 2.6+)
//!
//! ```text
//! pid (comm) state ppid pgrp session tty_nr tpgid flags
//! minflt cminflt majflt cmajflt utime stime cutime cstime priority nice
//! num_threads itrealvalue starttime vsize rss rsslim startcode endcode
//! startstack kstkesp kstkeip signal blocked sigignore sigcatch wchan
//! nswap cnswap exit_signal processor rt_priority policy delayacct_blkio_ticks
//! guest_time cguest_time start_data end_data start_brk arg_start arg_end
//! env_start env_end exit_code
//! ```
//!
//! # Field Indices (0-based, after extracting comm)
//!
//! Important fields:
//! - 0: pid
//! - 1: comm (in parentheses, can contain spaces)
//! - 2: state (single char: R, S, D, Z, T, t, W, X, x, K, W, P)
//! - 3: ppid
//! - 13: utime (in clock ticks)
//! - 14: stime (in clock ticks)
//! - 15: cutime (in clock ticks; waited-for children)
//! - 16: cstime (in clock ticks; waited-for children)
//! - 21: starttime (in clock ticks since boot)
//! - 22: vsize (virtual memory size in bytes)
//! - 23: rss (resident set size in pages)
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>

use crate::error::InspectError;
use crate::types::ProcessState;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Parsed contents of `/proc/[pid]/stat`.
///
/// This struct contains the most commonly needed fields from the stat file.
/// Fields are extracted and converted to appropriate Rust types.
#[derive(Debug, Clone)]
pub struct ProcStat {
    /// Process ID.
    pub pid: u32,

    /// Command name (basename of executable, truncated to 16 chars by kernel).
    pub comm: String,

    /// Process state character (R, S, D, Z, T, etc.).
    pub state_char: char,

    /// Parent process ID.
    pub ppid: u32,

    /// User time in clock ticks.
    pub utime: u64,

    /// System time in clock ticks.
    pub stime: u64,

    /// User time of the children this process waited for (and of their own
    /// waited-for descendants), in clock ticks. proc(5) `cutime`.
    pub cutime: u64,

    /// System time of the children this process waited for (and of their
    /// own waited-for descendants), in clock ticks. proc(5) `cstime`.
    pub cstime: u64,

    /// Number of threads in this process.
    pub num_threads: u32,

    /// Start time relative to system boot, in clock ticks.
    pub starttime: u64,

    /// Virtual memory size in bytes.
    pub vsize: u64,

    /// Resident set size in pages.
    pub rss: i64,
}

impl ProcStat {
    /// Converts the state character to a `ProcessState` enum.
    pub fn state(&self) -> ProcessState {
        char_to_process_state(self.state_char)
    }

    /// Returns the RSS in bytes, using the system page size.
    ///
    /// # Arguments
    ///
    /// * `page_size` - The system page size in bytes (typically 4096).
    pub fn rss_bytes(&self, page_size: u64) -> u64 {
        // rss can be negative in edge cases (per kernel docs), treat as 0
        if self.rss <= 0 {
            0
        } else {
            (self.rss as u64) * page_size
        }
    }

    /// Calculates the process start time as a `SystemTime`.
    ///
    /// This requires the system boot time and clock ticks per second.
    ///
    /// # Arguments
    ///
    /// * `boot_time` - The system boot time as Unix timestamp
    /// * `clock_ticks_per_sec` - Clock ticks per second (typically 100)
    pub fn start_time(&self, boot_time: u64, clock_ticks_per_sec: u64) -> SystemTime {
        let start_secs = boot_time + (self.starttime / clock_ticks_per_sec);
        SystemTime::UNIX_EPOCH + Duration::from_secs(start_secs)
    }

    /// Returns total CPU time (user + system) in clock ticks.
    pub fn total_cpu_ticks(&self) -> u64 {
        self.utime + self.stime
    }

    /// Returns the CPU time (user + system) of this process and of every
    /// child it waited for, in clock ticks: [`Self::total_cpu_ticks`] plus
    /// `cutime` and `cstime`. Unlike the process's own time, this total
    /// does not drop when a child exits and is reaped: the kernel adds the
    /// child's time to the parent's `cutime`/`cstime` in `wait(2)`.
    pub fn total_cpu_ticks_with_reaped_children(&self) -> u64 {
        self.utime
            .saturating_add(self.stime)
            .saturating_add(self.cutime)
            .saturating_add(self.cstime)
    }
}

/// Converts a Linux process state character to `ProcessState`.
///
/// # State Characters
///
/// - `R` - Running
/// - `S` - Sleeping (interruptible)
/// - `D` - Waiting in uninterruptible disk sleep
/// - `Z` - Zombie
/// - `T` - Stopped (on a signal)
/// - `t` - Tracing stop
/// - `X`, `x` - Dead
/// - `K` - Wakekill
/// - `W` - Waking
/// - `P` - Parked
/// - `I` - Idle
///
/// # References
///
/// - proc(5): <https://man7.org/linux/man-pages/man5/proc.5.html>
pub fn char_to_process_state(c: char) -> ProcessState {
    match c {
        'R' => ProcessState::Running,
        // S (sleeping) and D (disk sleep) are both considered "sleeping"
        // for our purposes. D is uninterruptible, but still blocked.
        'S' | 'D' | 'I' => ProcessState::Sleeping,
        // T (stopped by signal) and t (tracing stop) are both "stopped"
        'T' | 't' => ProcessState::Stopped,
        // Z is a zombie (terminated but not yet reaped)
        'Z' => ProcessState::Zombie,
        // X (dead) is a transient state that should rarely be seen
        'X' | 'x' => ProcessState::Zombie,
        // Other states map to Unknown
        _ => ProcessState::Unknown,
    }
}

/// Parses the content of a `/proc/[pid]/stat` file.
///
/// # Arguments
///
/// * `content` - The raw content of the stat file
///
/// # Returns
///
/// A parsed `ProcStat` structure or an error if parsing fails.
///
/// # Parsing Strategy
///
/// The comm field (field 2) is enclosed in parentheses and can contain
/// spaces and even parentheses themselves. To handle this correctly:
///
/// 1. Find the first `(` to mark the start of comm
/// 2. Find the last `)` to mark the end of comm
/// 3. Everything between is the comm field
/// 4. Parse remaining fields after the last `)`
pub fn parse_stat_content(content: &str) -> Result<ProcStat, InspectError> {
    // Find the comm field boundaries
    let open_paren = content
        .find('(')
        .ok_or_else(|| InspectError::parse("stat: missing opening parenthesis for comm"))?;

    let close_paren = content
        .rfind(')')
        .ok_or_else(|| InspectError::parse("stat: missing closing parenthesis for comm"))?;

    if close_paren <= open_paren {
        return Err(InspectError::parse(
            "stat: invalid parentheses for comm field",
        ));
    }

    // Extract the three parts: pid, comm, rest
    let pid_str = content[..open_paren].trim();
    let comm = &content[open_paren + 1..close_paren];
    let rest = &content[close_paren + 1..];

    // Parse PID
    let pid: u32 = pid_str
        .parse()
        .map_err(|e| InspectError::parse(format!("stat: invalid pid '{}': {}", pid_str, e)))?;

    // Split the remaining fields by whitespace
    let fields: Vec<&str> = rest.split_whitespace().collect();

    // We need at least 22 fields after comm (up to rss at index 21)
    // Field indices (0-based after comm):
    // 0: state, 1: ppid, ..., 11: utime, 12: stime, ..., 17: num_threads,
    // 18: itrealvalue, 19: starttime, 20: vsize, 21: rss
    if fields.len() < 22 {
        return Err(InspectError::parse(format!(
            "stat: expected at least 22 fields after comm, got {}",
            fields.len()
        )));
    }

    // Parse state (single character)
    let state_char = fields[0]
        .chars()
        .next()
        .ok_or_else(|| InspectError::parse("stat: empty state field"))?;

    // Parse ppid
    let ppid: u32 = fields[1]
        .parse()
        .map_err(|e| InspectError::parse(format!("stat: invalid ppid '{}': {}", fields[1], e)))?;

    // Parse utime (field 11, 0-indexed after comm)
    let utime: u64 = fields[11]
        .parse()
        .map_err(|e| InspectError::parse(format!("stat: invalid utime '{}': {}", fields[11], e)))?;

    // Parse stime (field 12)
    let stime: u64 = fields[12]
        .parse()
        .map_err(|e| InspectError::parse(format!("stat: invalid stime '{}': {}", fields[12], e)))?;

    // Parse cutime and cstime (fields 13 and 14)
    let cutime: u64 = fields[13].parse().map_err(|e| {
        InspectError::parse(format!("stat: invalid cutime '{}': {}", fields[13], e))
    })?;
    let cstime: u64 = fields[14].parse().map_err(|e| {
        InspectError::parse(format!("stat: invalid cstime '{}': {}", fields[14], e))
    })?;

    // Parse num_threads (field 17)
    let num_threads: u32 = fields[17].parse().map_err(|e| {
        InspectError::parse(format!("stat: invalid num_threads '{}': {}", fields[17], e))
    })?;

    // Parse starttime (field 19)
    let starttime: u64 = fields[19].parse().map_err(|e| {
        InspectError::parse(format!("stat: invalid starttime '{}': {}", fields[19], e))
    })?;

    // Parse vsize (field 20)
    let vsize: u64 = fields[20]
        .parse()
        .map_err(|e| InspectError::parse(format!("stat: invalid vsize '{}': {}", fields[20], e)))?;

    // Parse rss (field 21) - note: can be negative
    let rss: i64 = fields[21]
        .parse()
        .map_err(|e| InspectError::parse(format!("stat: invalid rss '{}': {}", fields[21], e)))?;

    Ok(ProcStat {
        pid,
        comm: comm.to_string(),
        state_char,
        ppid,
        utime,
        stime,
        cutime,
        cstime,
        num_threads,
        starttime,
        vsize,
        rss,
    })
}

/// The clock ticks per second that `/proc/[pid]/stat` times are counted in
/// (`sysconf(_SC_CLK_TCK)`, proc(5)); 100, the usual value, if the call
/// fails.
pub fn clock_ticks_per_sec() -> u64 {
    // SAFETY: sysconf takes no pointers and is safe to call with this
    // constant.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 { ticks as u64 } else { 100 }
}

/// Reads and parses `/proc/[pid]/stat`.
///
/// # Arguments
///
/// * `pid` - The process ID to read stat for
///
/// # Returns
///
/// A parsed `ProcStat` structure or an error.
pub fn read_stat(pid: u32) -> Result<ProcStat, InspectError> {
    let path = super::proc_path(pid, "stat");
    let path = Path::new(&path);

    let content = fs::read_to_string(path).map_err(|e| super::map_io_error(pid, path, e))?;

    parse_stat_content(&content)
}

/// Reads and parses `/proc/[pid]/task/[tid]/stat` for a specific thread.
///
/// # Arguments
///
/// * `pid` - The process ID
/// * `tid` - The thread ID
///
/// # Returns
///
/// A parsed `ProcStat` structure for the thread.
pub fn read_thread_stat(pid: u32, tid: u32) -> Result<ProcStat, InspectError> {
    let path = super::proc_task_path(pid, tid, "stat");
    let path = Path::new(&path);

    let content = fs::read_to_string(path).map_err(|e| super::map_io_error(pid, path, e))?;

    parse_stat_content(&content)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Example stat line from a real process (command contains spaces for testing)
    const EXAMPLE_STAT: &str = "1234 (test prog) S 1 1234 1234 0 -1 4194304 100 0 0 0 50 25 0 0 20 0 1 0 12345 67890 1000 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0";

    // Stat line with parentheses in the command name
    const PAREN_STAT: &str = "5678 (test (nested)) S 100 5678 5678 0 -1 4194304 200 0 0 0 100 50 0 0 20 0 4 0 54321 123456 2000 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0";

    #[test]
    fn test_parse_stat_basic() {
        let stat = parse_stat_content(EXAMPLE_STAT);
        assert!(stat.is_ok(), "Failed to parse: {:?}", stat);

        let stat = stat.ok();
        assert!(stat.is_some());

        let stat = stat.as_ref();
        assert_eq!(stat.map(|s| s.pid), Some(1234));
        assert_eq!(stat.map(|s| s.comm.as_str()), Some("test prog"));
        assert_eq!(stat.map(|s| s.state_char), Some('S'));
        assert_eq!(stat.map(|s| s.ppid), Some(1));
        assert_eq!(stat.map(|s| s.utime), Some(50));
        assert_eq!(stat.map(|s| s.stime), Some(25));
        assert_eq!(stat.map(|s| s.num_threads), Some(1));
    }

    #[test]
    fn test_parse_stat_with_nested_parens() {
        let stat = parse_stat_content(PAREN_STAT);
        assert!(stat.is_ok(), "Failed to parse: {:?}", stat);

        let stat = stat.ok();
        assert!(stat.is_some());

        let stat = stat.as_ref();
        assert_eq!(stat.map(|s| s.pid), Some(5678));
        // The comm field should include the nested parentheses
        assert_eq!(stat.map(|s| s.comm.as_str()), Some("test (nested)"));
        assert_eq!(stat.map(|s| s.ppid), Some(100));
        assert_eq!(stat.map(|s| s.num_threads), Some(4));
    }

    /// `cutime` / `cstime` (fields 16 and 17 of proc(5)) are the waited-for
    /// children's time, kept apart from the process's own.
    #[test]
    fn test_parse_stat_reaped_children_time() {
        let line = "42 (sh) S 1 42 42 0 -1 4194304 10 0 0 0 7 3 300 45 20 0 1 0 999 1000 10 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0";
        let stat = parse_stat_content(line).expect("parses");
        assert_eq!((stat.utime, stat.stime), (7, 3));
        assert_eq!((stat.cutime, stat.cstime), (300, 45));
        assert_eq!(stat.total_cpu_ticks(), 10);
        assert_eq!(stat.total_cpu_ticks_with_reaped_children(), 355);
        assert_eq!(stat.starttime, 999);
    }

    #[test]
    fn test_parse_stat_missing_fields() {
        let result = parse_stat_content("1234 (test) S 1");
        assert!(result.is_err());
        if let Err(InspectError::ParseError(msg)) = result {
            assert!(msg.contains("expected at least"));
        }
    }

    #[test]
    fn test_parse_stat_invalid_pid() {
        let result = parse_stat_content("abc (test) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_stat_missing_parens() {
        let result = parse_stat_content("1234 test S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0");
        assert!(result.is_err());
    }

    #[test]
    fn test_char_to_process_state() {
        assert_eq!(char_to_process_state('R'), ProcessState::Running);
        assert_eq!(char_to_process_state('S'), ProcessState::Sleeping);
        assert_eq!(char_to_process_state('D'), ProcessState::Sleeping);
        assert_eq!(char_to_process_state('T'), ProcessState::Stopped);
        assert_eq!(char_to_process_state('t'), ProcessState::Stopped);
        assert_eq!(char_to_process_state('Z'), ProcessState::Zombie);
        assert_eq!(char_to_process_state('X'), ProcessState::Zombie);
        assert_eq!(char_to_process_state('?'), ProcessState::Unknown);
    }

    #[test]
    fn test_proc_stat_rss_bytes() {
        let stat = parse_stat_content(EXAMPLE_STAT);
        assert!(stat.is_ok());

        if let Ok(stat) = stat {
            // With 4096 byte pages, 1000 pages = 4096000 bytes
            let rss_bytes = stat.rss_bytes(4096);
            assert_eq!(rss_bytes, 1000 * 4096);
        }
    }

    #[test]
    fn test_proc_stat_total_cpu_ticks() {
        let stat = parse_stat_content(EXAMPLE_STAT);
        assert!(stat.is_ok());

        if let Ok(stat) = stat {
            assert_eq!(stat.total_cpu_ticks(), 50 + 25);
        }
    }
}
