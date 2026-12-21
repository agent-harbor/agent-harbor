// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor's resource probe (`specs/Fleet-Capacity.md` → Signal 1,
//! Testing Strategy "Probe"; milestone FM8).
//!
//! No mocks: the accumulator and parsers are fed values; the Linux pressure
//! readers read fixture files in a real temporary directory through the same
//! paths they read `/proc` and `/sys/fs/cgroup` through; the data-root and
//! live-host tests measure the real filesystem and the real host.

use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::executor_resources::{DataRootUsage, MAX_DATA_ROOTS};
use ah_resource_probe::{
    CpuAccumulator, LinuxRoots, ResourceSource, SystemProbe, cgroup_v2_path, data_root_usage,
    fullest_first, parse_psi_some_total,
};

const GIB: u64 = 1024 * 1024 * 1024;

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn test_saturation_needs_every_core_at_95_percent() {
    let mut cpu = CpuAccumulator::default();
    cpu.observe(&[95.0, 100.0, 99.0, 95.0], SECOND);
    assert_eq!(cpu.times().saturated_millis, 1000);
    // One core at 94.9% is not saturated, whatever the others do.
    cpu.observe(&[100.0, 100.0, 94.9, 100.0], SECOND);
    assert_eq!(cpu.times().saturated_millis, 1000);
    // Two cores half busy for two seconds: busy 2 s, idle 2 s more.
    let mut cpu = CpuAccumulator::default();
    cpu.observe(&[50.0, 50.0], 2 * SECOND);
    let t = cpu.times();
    assert_eq!(
        (t.busy_millis, t.idle_millis, t.saturated_millis),
        (2000, 2000, 0)
    );
}

#[test]
fn test_accumulator_clamps_and_keeps_fractions() {
    let mut cpu = CpuAccumulator::default();
    // A platform rounding past 100% or reporting NaN does not inflate busy.
    cpu.observe(&[130.0, f32::NAN], SECOND);
    let t = cpu.times();
    assert_eq!((t.busy_millis, t.idle_millis), (1000, 1000));
    assert_eq!(t.saturated_millis, 0, "a NaN core is not saturated");
    // A thousand 1 ms samples at half a core do not round away to zero.
    let mut cpu = CpuAccumulator::default();
    for _ in 0..1000 {
        cpu.observe(&[50.0], Duration::from_millis(1));
    }
    assert_eq!(cpu.times().busy_millis, 500);
    // No cores known: nothing is added.
    cpu.observe(&[], SECOND);
    assert_eq!(cpu.times().busy_millis, 500);
}

#[test]
fn test_counters_never_decrease() {
    let mut cpu = CpuAccumulator::default();
    let mut last = cpu.times();
    for usage in [0.0, 100.0, 37.5, 99.0, 0.0] {
        cpu.observe(&[usage, 100.0 - usage], Duration::from_millis(1003));
        let now = cpu.times();
        assert!(now.busy_millis >= last.busy_millis);
        assert!(now.idle_millis >= last.idle_millis);
        assert!(now.saturated_millis >= last.saturated_millis);
        last = now;
    }
}

/// The kernel's PSI file format (docs.kernel.org/accounting/psi.html).
#[test]
fn test_psi_some_total_is_parsed() {
    let text = "some avg10=1.23 avg60=0.50 avg300=0.10 total=123456789\n\
                full avg10=0.00 avg60=0.00 avg300=0.00 total=42\n";
    assert_eq!(parse_psi_some_total(text), Some(123_456_789));
    // The host-wide cpu file has a `full` line of zeros on older kernels, or
    // only `some`.
    assert_eq!(
        parse_psi_some_total("some avg10=0.00 avg60=0.00 avg300=0.00 total=7\n"),
        Some(7)
    );
    assert_eq!(parse_psi_some_total("full avg10=0.00 total=9\n"), None);
    assert_eq!(parse_psi_some_total("some avg10=0.00 total=x\n"), None);
    assert_eq!(parse_psi_some_total(""), None);
}

#[test]
fn test_cgroup_v2_path_is_the_unified_line() {
    let text = "12:cpuset:/\n0::/user.slice/user-1000.slice/session-3.scope\n";
    assert_eq!(
        cgroup_v2_path(text).as_deref(),
        Some("/user.slice/user-1000.slice/session-3.scope")
    );
    assert_eq!(cgroup_v2_path("4:memory:/x\n"), None, "cgroup v1 only");
}

fn write(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write fixture");
}

/// The probe reads the sessions' cgroup and the host's PSI through the
/// roots it is given, and reports neither when the files are absent (as off
/// Linux).
#[test]
fn test_pressure_is_read_from_the_cgroup_and_the_host() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proc = dir.path().join("proc");
    let cgroup = dir.path().join("cgroup");
    write(&proc.join("self/cgroup"), "0::/ah.slice/executor.service\n");
    write(
        &cgroup.join("ah.slice/executor.service/cpu.pressure"),
        "some avg10=0.00 avg60=0.00 avg300=0.00 total=1000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=1\n",
    );
    write(
        &cgroup.join("ah.slice/executor.service/io.pressure"),
        "some avg10=0.00 avg60=0.00 avg300=0.00 total=2000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=1\n",
    );
    write(
        &proc.join("pressure/cpu"),
        "some avg10=0.00 avg60=0.00 avg300=0.00 total=3000\n",
    );
    write(
        &proc.join("pressure/io"),
        "some avg10=0.00 avg60=0.00 avg300=0.00 total=4000\n",
    );
    let roots = LinuxRoots {
        proc: proc.clone(),
        cgroup: cgroup.clone(),
    };
    let mut probe = SystemProbe::with_linux_roots(vec![], roots.clone());
    let usage = probe.usage();
    let cg = usage.cgroup_pressure.expect("cgroup pressure");
    assert_eq!((cg.cpu_some_micros, cg.io_some_micros), (1000, 2000));
    let host = usage.host_pressure.expect("host pressure");
    assert_eq!((host.cpu_some_micros, host.io_some_micros), (3000, 4000));

    // Without the cgroup's io file the cgroup block is absent, the host's
    // stays.
    std::fs::remove_file(cgroup.join("ah.slice/executor.service/io.pressure")).expect("rm");
    let usage = SystemProbe::with_linux_roots(vec![], roots).usage();
    assert!(usage.cgroup_pressure.is_none());
    assert!(usage.host_pressure.is_some());

    // An empty tree: no pressure at all.
    let empty = tempfile::tempdir().expect("tempdir");
    let usage = SystemProbe::with_linux_roots(
        vec![],
        LinuxRoots {
            proc: empty.path().join("proc"),
            cgroup: empty.path().join("cgroup"),
        },
    )
    .usage();
    assert!(usage.cgroup_pressure.is_none() && usage.host_pressure.is_none());
}

/// Data roots are measured on the real filesystem; a missing root is left
/// out, not reported as empty.
#[test]
fn test_data_roots_are_measured_and_missing_ones_left_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let present = dir.path().join("workspaces");
    std::fs::create_dir(&present).expect("mkdir");
    let missing = dir.path().join("never-created");
    let usage = data_root_usage(&[missing, present.clone()]);
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!(usage[0].path, present.display().to_string());
    assert!(usage[0].free_bytes > 0);
    let total = usage[0].total_bytes.expect("total");
    assert!(total >= usage[0].free_bytes);
}

/// The roots nearest to full come first and survive the bound: the
/// executor's real roots share one filesystem in a test, so the order is
/// checked on readings with different free space.
#[test]
fn test_fullest_roots_come_first_and_survive_the_bound() {
    let reading = |i: u64| DataRootUsage {
        path: format!("/data/root{i}"),
        free_bytes: (i * 7919) % 1000 * GIB,
        total_bytes: Some(2000 * GIB),
    };
    let readings: Vec<DataRootUsage> = (0..40).map(reading).collect();
    let mut expected: Vec<u64> = readings.iter().map(|r| r.free_bytes).collect();
    expected.sort_unstable();
    expected.truncate(MAX_DATA_ROOTS);
    let ordered = fullest_first(readings);
    let free: Vec<u64> = ordered.iter().map(|r| r.free_bytes).collect();
    assert_eq!(free, expected);
}

#[test]
fn test_data_roots_are_reported_fullest_first_and_bounded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let roots: Vec<PathBuf> = (0..40)
        .map(|i| {
            let p = dir.path().join(format!("root{i}"));
            std::fs::create_dir(&p).expect("mkdir");
            p
        })
        .collect();
    let usage = data_root_usage(&roots);
    assert_eq!(
        usage.len(),
        ah_domain_types::executor_resources::MAX_DATA_ROOTS
    );
    assert!(usage.windows(2).all(|w| w[0].free_bytes <= w[1].free_bytes));
}

/// The live host: after a second of sampling the probe reports cores,
/// memory and CPU counters that add up to the wall time it sampled.
#[test]
fn test_the_live_host_reports_cpu_memory_and_capacity() {
    let mut probe = SystemProbe::new(vec![std::env::temp_dir()]);
    std::thread::sleep(Duration::from_millis(1100));
    probe.sample_cpu();
    let capacity = probe.capacity();
    let cores = capacity.logical_cores.expect("cores");
    assert!(cores >= 1);
    assert!(capacity.memory_bytes.expect("memory") > 0);
    let usage = probe.usage();
    assert_eq!(usage.logical_cores, Some(cores));
    let cpu = usage.cpu.expect("cpu");
    // busy + idle is cores × the sampled wall time (about 1.1 s), within
    // rounding and scheduling slack.
    let sum = (cpu.busy_millis + cpu.idle_millis) as f64 / f64::from(cores);
    assert!(
        (1000.0..5000.0).contains(&sum),
        "{cpu:?} over {cores} cores"
    );
    let memory = usage.memory.expect("memory");
    assert!(memory.available_bytes <= memory.total_bytes);
    assert_eq!(usage.data_roots.len(), 1);
    if cfg!(target_os = "linux") {
        assert!(usage.load_average.is_some());
    }
}
