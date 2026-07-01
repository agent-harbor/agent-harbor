// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Block-I/O *wait* time sampling from `/proc/[pid]/stat` (`delayacct_blkio_ticks`).
//!
//! The `io.rs` sampler reports I/O **bytes** (throughput). This module reports
//! the complementary signal the Session-Analytics CPU-vs-I/O-wait ratio wants:
//! the cumulative time the task was **blocked** waiting on synchronous block
//! I/O, exposed by the kernel's delay-accounting subsystem as field 42
//! (`delayacct_blkio_ticks`, 1-indexed) of `/proc/[pid]/stat`, measured in
//! clock ticks.
//!
//! # Feasibility (per the milestone's own fallback wording)
//!
//! `delayacct_blkio_ticks` is only meaningful when the kernel is built with
//! `CONFIG_TASK_DELAY_ACCT` **and** delay accounting is enabled at runtime
//! (`/proc/sys/kernel/task_delayacct` = 1, the default on most distros but
//! disabled in some hardened/container environments). When the field reads as
//! `0` this sampler cannot distinguish "no I/O wait" from "delay accounting
//! off", so the caller treats the value as advisory: analytics ship the
//! CPU-time-vs-I/O-**bytes** ratio as the primary metric and only add the
//! CPU-vs-I/O-wait ratio where this counter is populated. `sample()` returns
//! `None` on any parse/permission failure so the ratio silently falls back.
//!
//! # References
//!
//! - proc(5) man page, `/proc/[pid]/stat` field 42
//! - `Documentation/accounting/delay-accounting.rst` in the Linux kernel source

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::fs;

/// Samples `delayacct_blkio_ticks` for a process and converts it to
/// microseconds. Returns `None` when the counter is unavailable (older kernel,
/// delay accounting disabled, permission denied, or a parse failure) — the
/// documented fallback signal for analytics.
#[derive(Debug, Default, Clone)]
pub struct IoWaitSampler {
    clock_ticks_per_sec: u64,
}

impl IoWaitSampler {
    /// Creates a new I/O-wait sampler, caching the system clock tick rate.
    pub fn new() -> Self {
        Self {
            clock_ticks_per_sec: clock_ticks_per_sec(),
        }
    }

    /// Samples cumulative block-I/O wait time in microseconds for `pid`.
    ///
    /// Returns `None` if the stat file cannot be read/parsed or the field is
    /// absent — never an error, so callers fall back to the I/O-bytes ratio.
    pub fn sample_us(&self, pid: u32) -> Option<u64> {
        let content = fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
        let ticks = parse_blkio_ticks(&content)?;
        // ticks → microseconds: ticks / HZ * 1_000_000
        Some(ticks.saturating_mul(1_000_000) / self.clock_ticks_per_sec.max(1))
    }
}

/// Parses `delayacct_blkio_ticks` (field 42, 1-indexed) from a `/proc/[pid]/stat`
/// line. The comm field (field 2) is wrapped in parentheses and may contain
/// spaces, so we split after the final `')'` before counting fields.
fn parse_blkio_ticks(content: &str) -> Option<u64> {
    let close = content.rfind(')')?;
    // Everything after "<pid> (comm)" starts at field 3 (state). We want field
    // 42, i.e. index 39 into the whitespace-split remainder (42 - 3 = 39).
    let rest = content.get(close + 1..)?.trim_start();
    let field = rest.split_whitespace().nth(39)?;
    field.parse::<u64>().ok()
}

/// Reads `sysconf(_SC_CLK_TCK)`; defaults to 100 Hz (the Linux default) if the
/// query fails.
fn clock_ticks_per_sec() -> u64 {
    #[cfg(unix)]
    {
        // SAFETY: sysconf with a constant name is always safe; a negative
        // return is mapped to the conventional default.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks > 0 {
            return ticks as u64;
        }
    }
    100
}

#[cfg(test)]
mod tests {
    use super::*;

    // A representative /proc/<pid>/stat line. Fields after "(comm)":
    // state ppid ... field42 is delayacct_blkio_ticks. We build a line whose
    // 42nd field (counting the pid+comm) is a known value.
    fn synthetic_stat(blkio_ticks: u64) -> String {
        // pid comm, then fields 3..=52 (state onward). Field 42 must be
        // blkio_ticks. rest index for field 42 is 39 (0-based) after comm.
        let mut fields: Vec<String> = Vec::new();
        for i in 0..50 {
            if i == 39 {
                fields.push(blkio_ticks.to_string());
            } else {
                fields.push((i as u64 + 1).to_string());
            }
        }
        format!("1234 (my proc) {}", fields.join(" "))
    }

    #[test]
    fn parses_blkio_ticks_with_spaces_in_comm() {
        let line = synthetic_stat(4242);
        assert_eq!(parse_blkio_ticks(&line), Some(4242));
    }

    #[test]
    fn parses_blkio_ticks_zero() {
        let line = synthetic_stat(0);
        assert_eq!(parse_blkio_ticks(&line), Some(0));
    }

    #[test]
    fn returns_none_on_garbage() {
        assert_eq!(parse_blkio_ticks("not a stat line"), None);
    }

    #[test]
    fn ticks_convert_to_microseconds() {
        // With 100 Hz, 200 ticks = 2 seconds = 2_000_000 us.
        let sampler = IoWaitSampler {
            clock_ticks_per_sec: 100,
        };
        // Drive through the parse path via a synthetic file is not possible
        // here; verify the arithmetic directly.
        let ticks: u64 = 200;
        let us = ticks.saturating_mul(1_000_000) / sampler.clock_ticks_per_sec;
        assert_eq!(us, 2_000_000);
    }

    #[test]
    fn sample_nonexistent_pid_is_none() {
        let sampler = IoWaitSampler::new();
        assert_eq!(sampler.sample_us(u32::MAX - 1), None);
    }
}
