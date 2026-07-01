// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CPU-time vs. I/O ratio derivation from the anti-halting resource sampler.
//!
//! Implements `specs/Public/Session-Analytics.md` §"CPU-time vs. I/O-wait ratio
//! per process". The metric reuses the existing `ah_hang_diag::ProgressSample`
//! stream (no new probing): CPU time comes from `cpu_time_us` and I/O comes
//! from either `io_wait_us` (`delayacct_blkio_ticks`, when the kernel exposes
//! it) or `io_bytes` (always available).
//!
//! Per the deliverable's own fallback wording: the **primary, always-shippable**
//! ratio is CPU-time vs. I/O-**bytes**; the CPU-time vs. I/O-**wait-seconds**
//! ratio is produced only when delay accounting is available. [`CpuIoRatio`]
//! carries both the components and a discriminator so consumers (and tests)
//! know which basis was used.

use ah_hang_diag::progress::ProgressSample;

/// Which denominator the CPU/IO ratio was computed against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoBasis {
    /// CPU-seconds / I/O-wait-seconds (genuine wait; requires `delayacct`).
    WaitSeconds,
    /// CPU-time / I/O-bytes (the always-available fallback).
    Bytes,
}

/// A per-process CPU/IO ratio over a sampling window (a delta of two
/// [`ProgressSample`]s).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuIoRatio {
    /// CPU time consumed over the window, microseconds.
    pub cpu_time_us: u64,
    /// I/O-wait time over the window, microseconds (present only when
    /// `basis == WaitSeconds`).
    pub io_wait_us: Option<u64>,
    /// I/O bytes over the window (always present).
    pub io_bytes: u64,
    /// Which basis the [`ratio`](Self::ratio) uses.
    pub basis: IoBasis,
    /// The dimensionless ratio. For `WaitSeconds`: CPU-us / io-wait-us. For
    /// `Bytes`: CPU-us / io-bytes. `None` when the denominator is zero
    /// (division undefined — e.g. no I/O in the window).
    pub ratio: Option<f64>,
}

/// Derive the CPU/IO ratio from a **delta** sample (`current.delta_from(prev)`).
///
/// If the delta carries a populated `io_wait_us` (delay accounting available),
/// the genuine CPU-vs-I/O-wait ratio is produced; otherwise the always-shippable
/// CPU-vs-I/O-bytes ratio is produced.
pub fn ratio_from_delta(delta: &ProgressSample) -> CpuIoRatio {
    match delta.io_wait_us {
        Some(io_wait_us) => {
            let ratio = (io_wait_us > 0).then(|| delta.cpu_time_us as f64 / io_wait_us as f64);
            CpuIoRatio {
                cpu_time_us: delta.cpu_time_us,
                io_wait_us: Some(io_wait_us),
                io_bytes: delta.io_bytes,
                basis: IoBasis::WaitSeconds,
                ratio,
            }
        }
        None => {
            let ratio =
                (delta.io_bytes > 0).then(|| delta.cpu_time_us as f64 / delta.io_bytes as f64);
            CpuIoRatio {
                cpu_time_us: delta.cpu_time_us,
                io_wait_us: None,
                io_bytes: delta.io_bytes,
                basis: IoBasis::Bytes,
                ratio,
            }
        }
    }
}

/// Convenience: derive the ratio from two cumulative samples.
pub fn ratio_between(previous: &ProgressSample, current: &ProgressSample) -> CpuIoRatio {
    ratio_from_delta(&current.delta_from(previous))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_basis_when_no_delayacct() {
        let prev = ProgressSample::builder().cpu_time_us(0).io_bytes(0).build();
        let curr = ProgressSample::builder().cpu_time_us(2000).io_bytes(1000).build();
        let r = ratio_between(&prev, &curr);
        assert_eq!(r.basis, IoBasis::Bytes);
        assert_eq!(r.cpu_time_us, 2000);
        assert_eq!(r.io_bytes, 1000);
        assert_eq!(r.ratio, Some(2.0));
    }

    #[test]
    fn wait_basis_when_delayacct_present() {
        let prev = ProgressSample::builder().cpu_time_us(0).io_bytes(0).io_wait_us(Some(0)).build();
        let curr = ProgressSample::builder()
            .cpu_time_us(3000)
            .io_bytes(500)
            .io_wait_us(Some(1500))
            .build();
        let r = ratio_between(&prev, &curr);
        assert_eq!(r.basis, IoBasis::WaitSeconds);
        assert_eq!(r.io_wait_us, Some(1500));
        assert_eq!(r.ratio, Some(2.0));
    }

    #[test]
    fn zero_denominator_yields_none() {
        let prev = ProgressSample::builder().cpu_time_us(0).io_bytes(0).build();
        let curr = ProgressSample::builder().cpu_time_us(2000).io_bytes(0).build();
        let r = ratio_between(&prev, &curr);
        assert_eq!(r.ratio, None);
    }
}
