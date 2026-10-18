// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS progress signals for the EWMA scorer (anti-halting status M28).
//!
//! Each sample is one process's **cumulative** counters, which
//! [`ProgressWindow`](super::ProgressWindow) turns into deltas:
//!
//! | `ProgressSample` field | macOS source |
//! | --- | --- |
//! | `cpu_time_us` | `proc_pidinfo(PROC_PIDTASKALLINFO)` `pti_total_user + pti_total_system` (Mach ticks → ns → µs) |
//! | `syscall_count` | `pti_syscalls_unix + pti_syscalls_mach` — real counts, unlike Linux's sampled proxy |
//! | `io_bytes` | `proc_pid_rusage(RUSAGE_INFO_V4)` `ri_diskio_bytesread + ri_logical_writes` |
//! | `network_bytes` | not available (no public per-process counter); always 0 |
//! | `file_changes_count` | not sampled per process; file output shows up in `io_bytes` |
//!
//! `ri_logical_writes` counts bytes written through the file system as soon
//! as they enter the buffer cache, so a compiler writing object files or a
//! download writing its payload registers progress immediately — and, unlike
//! a directory watcher, attributes it to this process only. A process whose
//! only activity is network transfer it does not write anywhere shows no
//! progress here; its stacks (L2) and socket queues (L3) are what reveal it.

use ah_proc_inspect::InspectError;
use ah_proc_inspect::macos::libproc;

use super::{ProgressSample, ProgressSampler, SamplerError};

/// macOS [`ProgressSampler`] over libproc. Stateless.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacosProgressSampler;

impl MacosProgressSampler {
    /// A new sampler.
    pub fn new() -> Self {
        Self
    }
}

fn sampler_error(error: InspectError) -> SamplerError {
    match error {
        InspectError::ProcessNotFound(pid)
        | InspectError::ProcessExited(pid)
        | InspectError::InvalidPid(pid) => SamplerError::ProcessNotFound(pid),
        InspectError::PermissionDenied(message) => SamplerError::PermissionDenied(message),
        other => SamplerError::IoError(other.to_string()),
    }
}

impl ProgressSampler for MacosProgressSampler {
    fn sample(&self, pid: u32) -> Result<ProgressSample, SamplerError> {
        let task = libproc::task_snapshot(pid).map_err(sampler_error)?;
        // rusage is the I/O signal; a refusal there degrades the sample to
        // CPU and syscalls rather than failing it.
        let io_bytes = libproc::resource_usage(pid).map(|usage| usage.io_bytes()).unwrap_or(0);
        // Two reads: one process's counters only if the pid was not recycled
        // between them.
        libproc::ensure_same_process(pid, task.start_time).map_err(sampler_error)?;
        Ok(ProgressSample::builder()
            .cpu_time_us(task.cpu_time_ns() / 1_000)
            .syscall_count(Some(task.total_syscalls()))
            .io_bytes(io_bytes)
            .process_started_at(task.start_time)
            .build())
    }

    fn name(&self) -> &'static str {
        "MacosProgressSampler"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// CPU time is sampled in microseconds and grows with work.
    #[test]
    fn test_cpu_delta() {
        let sampler = MacosProgressSampler::new();
        let pid = std::process::id();
        let before = sampler.sample(pid).expect("sample");
        let started = Instant::now();
        let mut acc = 1u64;
        while started.elapsed() < Duration::from_millis(120) {
            acc = std::hint::black_box(acc.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
        let after = sampler.sample(pid).expect("sample");
        let delta = after.delta_from(&before);
        assert!(
            (80_000..5_000_000).contains(&delta.cpu_time_us),
            "≈120ms of CPU in µs: {delta:?}"
        );
        assert!(after.syscall_count.is_some());
    }

    /// Writing a file shows up as I/O progress.
    #[test]
    fn test_io_delta() {
        let sampler = MacosProgressSampler::new();
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!(
            "ah-hang-diag-io-delta-{}-{}",
            pid,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let before = sampler.sample(pid).expect("sample");
        std::fs::write(&path, vec![b'x'; 256 * 1024]).expect("write");
        let after = sampler.sample(pid).expect("sample");
        let _ = std::fs::remove_file(&path);
        let delta = after.delta_from(&before);
        assert!(delta.io_bytes >= 256 * 1024, "{delta:?}");
    }

    #[test]
    fn a_missing_process_is_not_found() {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().expect("spawn");
        let pid = child.id();
        let _ = child.wait();
        assert_eq!(
            MacosProgressSampler::new().sample(pid),
            Err(SamplerError::ProcessNotFound(pid))
        );
    }
}
