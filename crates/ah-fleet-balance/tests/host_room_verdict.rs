// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signal 1's host-room verdict (`specs/Fleet-Capacity.md` → Signal 1: Host
//! Room, Testing Strategy "Verdicts" and "Headroom over load"; milestone FM8).
//!
//! The verdict is a pure function of counter samples, so these tests feed it
//! synthetic heartbeats on a test clock; nothing is mocked. Each threshold is
//! exercised on both sides of its boundary.

use ah_fleet_balance::config::{GIB_BYTES, HostRoomConfig};
use ah_fleet_balance::host_room::{
    CounterSample, CpuCounters, CpuSource, DataRootSpace, FullCause, HostRoomVerdict,
    PressureCounters, host_room,
};
use ah_fleet_balance::{BalanceConfig, ModelError};
use chrono::{DateTime, Duration, TimeZone, Utc};

/// The test clock: 2026-11-09T16:00:00Z.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 9, 16, 0, 0).single().expect("valid time")
}

/// The presence liveness window the tests pass.
fn liveness() -> Duration {
    Duration::seconds(30)
}

/// A host's steady behaviour over a span, as shares of wall time.
#[derive(Clone)]
struct Host {
    cores: u32,
    /// Busy cores on average.
    busy_cores: f64,
    /// Share of wall time with all cores saturated.
    saturated: f64,
    /// PSI `cpu some` share; `None` off Linux.
    cpu_pressure: Option<f64>,
    /// PSI `io some` share.
    io_pressure: f64,
    load_1m: Option<f64>,
    memory_total_gib: u64,
    memory_available_gib: u64,
    disk_free_gib: Vec<u64>,
    /// Whether the executor sends CPU counters at all.
    sends_cpu: bool,
}

impl Default for Host {
    /// A comfortable Linux host: 16 cores, 4 busy, never saturated, no
    /// pressure, half its memory and 500 GiB free.
    fn default() -> Self {
        Self {
            cores: 16,
            busy_cores: 4.0,
            saturated: 0.0,
            cpu_pressure: Some(0.0),
            io_pressure: 0.0,
            load_1m: Some(4.0),
            memory_total_gib: 64,
            memory_available_gib: 32,
            disk_free_gib: vec![500],
            sends_cpu: true,
        }
    }
}

const INTERVAL_MINUTES: i64 = 5;

impl Host {
    /// Samples every five minutes over `span` ending at `now()`.
    fn samples_over(&self, span: Duration) -> Vec<CounterSample> {
        let steps = span.num_minutes() / INTERVAL_MINUTES;
        (0..=steps)
            .map(|i| {
                let elapsed_ms = (i * INTERVAL_MINUTES * 60_000) as f64;
                self.sample(
                    now() - span + Duration::minutes(i * INTERVAL_MINUTES),
                    elapsed_ms,
                )
            })
            .collect()
    }

    /// The six-hour default window, fully covered.
    fn samples(&self) -> Vec<CounterSample> {
        self.samples_over(Duration::hours(6))
    }

    fn sample(&self, at: DateTime<Utc>, elapsed_ms: f64) -> CounterSample {
        // Counters start at an arbitrary offset, as cumulative counters do.
        let base = 1_000_000_000u64;
        CounterSample {
            at,
            cores: Some(self.cores),
            cpu: self.sends_cpu.then(|| CpuCounters {
                busy_cpu_millis: base + (elapsed_ms * self.busy_cores) as u64,
                saturated_millis: base + (elapsed_ms * self.saturated) as u64,
            }),
            cgroup_pressure: None,
            host_pressure: self.cpu_pressure.map(|cpu| PressureCounters {
                cpu_some_micros: base + (elapsed_ms * 1000.0 * cpu) as u64,
                io_some_micros: base + (elapsed_ms * 1000.0 * self.io_pressure) as u64,
            }),
            load_1m: self.load_1m,
            memory_total_bytes: Some(self.memory_total_gib * GIB_BYTES),
            memory_available_bytes: Some(self.memory_available_gib * GIB_BYTES),
            data_roots: self
                .disk_free_gib
                .iter()
                .enumerate()
                .map(|(i, gib)| DataRootSpace {
                    path: format!("/var/lib/agent-harbor/root{i}"),
                    free_bytes: gib * GIB_BYTES,
                })
                .collect(),
        }
    }
}

fn judge(samples: &[CounterSample]) -> ah_fleet_balance::host_room::HostRoom {
    host_room(samples, &HostRoomConfig::default(), now(), liveness())
}

#[test]
fn test_spec_defaults_are_the_configuration_table() {
    let c = HostRoomConfig::default();
    assert_eq!(c.window, Duration::hours(6));
    assert_eq!(c.min_headroom, 0.30);
    assert_eq!(c.max_cpu_pressure, 0.25);
    assert_eq!(c.max_io_pressure, 0.10);
    assert_eq!(c.room_memory, 0.3);
    assert_eq!(c.full_memory, 0.1);
    assert_eq!(c.room_disk_bytes, 100 * GIB_BYTES);
    assert_eq!(c.full_disk_bytes, 50 * GIB_BYTES);
    // The balance model reads the same two thresholds, not copies of them.
    let balance = BalanceConfig::default();
    assert_eq!(balance.capacity, c);
}

#[test]
fn test_a_comfortable_host_has_room_judged_on_headroom() {
    let room = judge(&Host::default().samples());
    assert_eq!(room.verdict, HostRoomVerdict::Room, "{room:?}");
    assert_eq!(room.cpu_source, Some(CpuSource::Headroom));
    assert!(room.full_causes.is_empty());
    let m = &room.measures;
    assert_eq!(m.cores, Some(16));
    assert!((m.busy_cores.expect("busy") - 4.0).abs() < 1e-6, "{m:?}");
    assert!((m.cpu_headroom.expect("headroom") - 1.0).abs() < 1e-9);
    assert_eq!(m.cpu_coverage, Duration::hours(6));
    assert!((m.memory_available_fraction.expect("memory") - 0.5).abs() < 1e-9);
    assert_eq!(m.disk_free_bytes, Some(500 * GIB_BYTES));
}

/// One row per threshold side: the host, the expected verdict and causes.
#[test]
fn test_every_threshold_boundary() {
    let cases: Vec<(&str, Host, HostRoomVerdict, Vec<FullCause>)> = vec![
        // cpu_headroom: full under 0.30 (saturated more than 70%).
        (
            "headroom 0.29",
            Host {
                saturated: 0.71,
                ..Host::default()
            },
            HostRoomVerdict::Full,
            vec![FullCause::CpuHeadroom],
        ),
        (
            "headroom 0.31",
            Host {
                saturated: 0.69,
                ..Host::default()
            },
            HostRoomVerdict::Room,
            vec![],
        ),
        // cpu_pressure: full over 0.25.
        (
            "cpu pressure 0.26",
            Host {
                cpu_pressure: Some(0.26),
                ..Host::default()
            },
            HostRoomVerdict::Full,
            vec![FullCause::CpuPressure],
        ),
        (
            "cpu pressure 0.24",
            Host {
                cpu_pressure: Some(0.24),
                ..Host::default()
            },
            HostRoomVerdict::Room,
            vec![],
        ),
        // io_pressure: full over 0.10.
        (
            "io pressure 0.11",
            Host {
                io_pressure: 0.11,
                ..Host::default()
            },
            HostRoomVerdict::Full,
            vec![FullCause::IoPressure],
        ),
        (
            "io pressure 0.09",
            Host {
                io_pressure: 0.09,
                ..Host::default()
            },
            HostRoomVerdict::Room,
            vec![],
        ),
        // Memory: full under 10%, room over 30%, ok between.
        (
            "memory 9%",
            Host {
                memory_total_gib: 100,
                memory_available_gib: 9,
                ..Host::default()
            },
            HostRoomVerdict::Full,
            vec![FullCause::Memory],
        ),
        (
            "memory 11%",
            Host {
                memory_total_gib: 100,
                memory_available_gib: 11,
                ..Host::default()
            },
            HostRoomVerdict::Ok,
            vec![],
        ),
        (
            "memory 30% exactly",
            Host {
                memory_total_gib: 100,
                memory_available_gib: 30,
                ..Host::default()
            },
            HostRoomVerdict::Ok,
            vec![],
        ),
        (
            "memory 31%",
            Host {
                memory_total_gib: 100,
                memory_available_gib: 31,
                ..Host::default()
            },
            HostRoomVerdict::Room,
            vec![],
        ),
        // Disk: full under 50 GiB, room over 100 GiB, ok between.
        (
            "disk 49 GiB",
            Host {
                disk_free_gib: vec![49],
                ..Host::default()
            },
            HostRoomVerdict::Full,
            vec![FullCause::Disk],
        ),
        (
            "disk 50 GiB exactly",
            Host {
                disk_free_gib: vec![50],
                ..Host::default()
            },
            HostRoomVerdict::Ok,
            vec![],
        ),
        (
            "disk 100 GiB exactly",
            Host {
                disk_free_gib: vec![100],
                ..Host::default()
            },
            HostRoomVerdict::Ok,
            vec![],
        ),
        (
            "disk 101 GiB",
            Host {
                disk_free_gib: vec![101],
                ..Host::default()
            },
            HostRoomVerdict::Room,
            vec![],
        ),
        // The fullest data root decides.
        (
            "one of three roots under 50 GiB",
            Host {
                disk_free_gib: vec![900, 40, 300],
                ..Host::default()
            },
            HostRoomVerdict::Full,
            vec![FullCause::Disk],
        ),
        // Several causes are all reported.
        (
            "saturated and out of memory",
            Host {
                saturated: 1.0,
                memory_total_gib: 100,
                memory_available_gib: 5,
                ..Host::default()
            },
            HostRoomVerdict::Full,
            vec![FullCause::CpuHeadroom, FullCause::Memory],
        ),
    ];
    for (name, host, verdict, causes) in cases {
        let room = judge(&host.samples());
        assert_eq!(room.verdict, verdict, "{name}: {room:?}");
        assert_eq!(room.full_causes, causes, "{name}: {room:?}");
        assert_eq!(room.cpu_source, Some(CpuSource::Headroom), "{name}");
        assert_eq!(
            room.disk_pressure(),
            causes.contains(&FullCause::Disk),
            "{name}: disk pressure is raised exactly when disk made it full"
        );
    }
}

#[test]
fn test_disk_pressure_names_the_fullest_roots_first() {
    let room = judge(
        &Host {
            disk_free_gib: vec![900, 40, 300],
            ..Host::default()
        }
        .samples(),
    );
    assert!(room.disk_pressure());
    let free: Vec<u64> =
        room.measures.data_roots.iter().map(|r| r.free_bytes / GIB_BYTES).collect();
    assert_eq!(free, vec![40, 300, 900]);
    assert_eq!(
        room.measures.data_roots[0].path,
        "/var/lib/agent-harbor/root1"
    );
}

/// Spec: "A host whose load is ten times its cores while it was saturated 7%
/// of the window, with low pressure, has room."
#[test]
fn test_headroom_over_load_a_loaded_but_unsaturated_host_has_room() {
    let host = Host {
        cores: 8,
        busy_cores: 6.0,
        saturated: 0.07,
        cpu_pressure: Some(0.05),
        io_pressure: 0.02,
        load_1m: Some(80.0),
        ..Host::default()
    };
    let room = judge(&host.samples());
    assert_eq!(room.verdict, HostRoomVerdict::Room, "{room:?}");
    assert_eq!(room.cpu_source, Some(CpuSource::Headroom));
    assert!((room.measures.cpu_headroom.expect("headroom") - 0.93).abs() < 1e-6);
}

/// Spec: "A host whose cores were all busy for the whole window is full
/// whatever its load."
#[test]
fn test_headroom_over_load_a_saturated_host_is_full_whatever_its_load() {
    for load in [0.0, 1.0, 16.0, 160.0] {
        let host = Host {
            busy_cores: 16.0,
            saturated: 1.0,
            load_1m: Some(load),
            ..Host::default()
        };
        let room = judge(&host.samples());
        assert_eq!(room.verdict, HostRoomVerdict::Full, "load {load}: {room:?}");
        assert_eq!(room.full_causes, vec![FullCause::CpuHeadroom]);
        assert_eq!(room.cpu_source, Some(CpuSource::Headroom));
    }
}

/// Spec: "An executor without CPU counters takes the load fallback and never
/// reaches `room`."
#[test]
fn test_without_cpu_counters_the_load_fallback_never_reaches_room() {
    let host = Host {
        sends_cpu: false,
        load_1m: Some(2.0),
        ..Host::default()
    };
    let room = judge(&host.samples());
    assert_eq!(room.verdict, HostRoomVerdict::Ok, "{room:?}");
    assert_eq!(room.cpu_source, Some(CpuSource::Load));

    // Full when the minimum 1-minute load over the hour exceeds the cores.
    let host = Host {
        sends_cpu: false,
        load_1m: Some(16.5),
        ..Host::default()
    };
    let room = judge(&host.samples());
    assert_eq!(room.verdict, HostRoomVerdict::Full, "{room:?}");
    assert_eq!(room.full_causes, vec![FullCause::Load]);
    assert_eq!(room.cpu_source, Some(CpuSource::Load));

    // Equal to the cores is not over them.
    let host = Host {
        sends_cpu: false,
        load_1m: Some(16.0),
        ..Host::default()
    };
    assert_eq!(judge(&host.samples()).verdict, HostRoomVerdict::Ok);

    // Memory and disk still make a fallback host full.
    let host = Host {
        sends_cpu: false,
        disk_free_gib: vec![10],
        ..Host::default()
    };
    let room = judge(&host.samples());
    assert_eq!(room.verdict, HostRoomVerdict::Full);
    assert_eq!(room.full_causes, vec![FullCause::Disk]);
}

/// The fallback reads the **minimum** load over the last hour: one quiet
/// minute in the hour keeps the host from `full`, and a quiet minute more
/// than an hour ago does not.
#[test]
fn test_the_load_fallback_takes_the_minimum_over_the_last_hour() {
    let busy = Host {
        sends_cpu: false,
        load_1m: Some(40.0),
        ..Host::default()
    };
    let mut samples = busy.samples();
    let quiet_at = |samples: &mut Vec<CounterSample>, ago: Duration| {
        let sample =
            samples.iter_mut().find(|s| s.at == now() - ago).expect("a sample at that time");
        sample.load_1m = Some(1.0);
    };
    quiet_at(&mut samples, Duration::minutes(90));
    assert_eq!(judge(&samples).verdict, HostRoomVerdict::Full);
    quiet_at(&mut samples, Duration::minutes(30));
    let room = judge(&samples);
    assert_eq!(room.verdict, HostRoomVerdict::Ok, "{room:?}");
    assert_eq!(room.measures.min_load_last_hour, Some(1.0));
}

/// Counters covering less than half the window fall back to load; at half
/// they are used.
#[test]
fn test_counters_under_half_the_window_fall_back_to_load() {
    let host = Host::default();
    let room = judge(&host.samples_over(Duration::hours(3)));
    assert_eq!(room.cpu_source, Some(CpuSource::Headroom), "{room:?}");
    assert_eq!(room.verdict, HostRoomVerdict::Room);

    let room = judge(&host.samples_over(Duration::minutes(175)));
    assert_eq!(room.cpu_source, Some(CpuSource::Load), "{room:?}");
    assert_eq!(room.verdict, HostRoomVerdict::Ok);

    // Under half and no load either: no answer.
    let host = Host {
        load_1m: None,
        ..Host::default()
    };
    let room = judge(&host.samples_over(Duration::minutes(175)));
    assert_eq!(room.verdict, HostRoomVerdict::Unknown, "{room:?}");
    assert_eq!(room.cpu_source, None);
}

#[test]
fn test_no_heartbeat_within_liveness_is_unknown() {
    // Stale: the newest sample is a minute old with a 30-second liveness.
    let samples: Vec<CounterSample> = Host::default()
        .samples()
        .into_iter()
        .filter(|s| s.at <= now() - Duration::minutes(1))
        .collect();
    let room = judge(&samples);
    assert_eq!(room.verdict, HostRoomVerdict::Unknown, "{room:?}");
    assert!(room.full_causes.is_empty());

    // No samples at all.
    assert_eq!(judge(&[]).verdict, HostRoomVerdict::Unknown);

    // A stale host that was out of disk is unknown, not full: the server no
    // longer knows.
    let samples: Vec<CounterSample> = Host {
        disk_free_gib: vec![1],
        ..Host::default()
    }
    .samples()
    .into_iter()
    .filter(|s| s.at <= now() - Duration::minutes(1))
    .collect();
    assert_eq!(judge(&samples).verdict, HostRoomVerdict::Unknown);
}

/// Off Linux there is no PSI: the pressure terms are absent and the verdict
/// uses the other measures.
#[test]
fn test_without_pressure_the_other_measures_decide() {
    let room = judge(
        &Host {
            cpu_pressure: None,
            ..Host::default()
        }
        .samples(),
    );
    assert_eq!(room.verdict, HostRoomVerdict::Room, "{room:?}");
    assert_eq!(room.measures.cpu_pressure, None);
    assert_eq!(room.measures.io_pressure, None);
}

/// The sessions' cgroup is measured when reported, else the host.
#[test]
fn test_cgroup_pressure_is_preferred_to_host_pressure() {
    // The host is under heavy CPU pressure from something else; the
    // sessions' cgroup is not.
    let mut samples = Host {
        cpu_pressure: Some(0.9),
        ..Host::default()
    }
    .samples();
    let first = samples[0].at;
    for s in &mut samples {
        let elapsed_ms = (s.at - first).num_milliseconds() as u64;
        s.cgroup_pressure = Some(PressureCounters {
            cpu_some_micros: 7 + elapsed_ms * 100, // 0.10
            io_some_micros: 7,
        });
    }
    let room = judge(&samples);
    assert!(
        (room.measures.cpu_pressure.expect("cpu") - 0.10).abs() < 1e-9,
        "{room:?}"
    );
    assert_eq!(room.verdict, HostRoomVerdict::Room);

    // Without the cgroup's counters the host's decide.
    for s in &mut samples {
        s.cgroup_pressure = None;
    }
    let room = judge(&samples);
    assert_eq!(room.full_causes, vec![FullCause::CpuPressure], "{room:?}");
}

/// A restart resets the cumulative counters: that pair is skipped, the rest
/// still count, and no share leaves `[0, 1]`.
#[test]
fn test_a_counter_reset_skips_one_interval() {
    let host = Host {
        saturated: 0.5,
        busy_cores: 8.0,
        ..Host::default()
    };
    let mut samples = host.samples();
    // From the middle on, the counters restart near zero.
    let middle = samples.len() / 2;
    let restart_base = samples[middle].cpu.expect("cpu");
    for s in &mut samples[middle..] {
        let cpu = s.cpu.as_mut().expect("cpu");
        cpu.saturated_millis -= restart_base.saturated_millis - 10;
        cpu.busy_cpu_millis -= restart_base.busy_cpu_millis - 10;
    }
    let room = judge(&samples);
    assert_eq!(
        room.measures.cpu_coverage,
        Duration::hours(6) - Duration::minutes(INTERVAL_MINUTES),
        "{room:?}"
    );
    assert!((room.measures.cpu_headroom.expect("headroom") - 0.5).abs() < 1e-6);
    assert!((room.measures.busy_cores.expect("busy") - 8.0).abs() < 1e-6);
}

/// Samples older than the window, or later than `now`, do not count, and
/// the order samples arrive in does not matter.
#[test]
fn test_only_the_window_counts_in_any_order() {
    // Saturated for six hours, then comfortable for the six hours since.
    let old = Host {
        saturated: 1.0,
        ..Host::default()
    };
    let mut samples: Vec<CounterSample> = old
        .samples_over(Duration::hours(12))
        .into_iter()
        .filter(|s| s.at < now() - Duration::hours(6))
        .collect();
    let recent_base = samples.last().expect("old samples").cpu.expect("cpu");
    for mut s in Host::default().samples() {
        let cpu = s.cpu.as_mut().expect("cpu");
        cpu.saturated_millis += recent_base.saturated_millis;
        cpu.busy_cpu_millis += recent_base.busy_cpu_millis;
        samples.push(s);
    }
    // A sample from the future is ignored.
    let mut future = samples.last().expect("samples").clone();
    future.at = now() + Duration::minutes(5);
    future.cpu = Some(CpuCounters {
        busy_cpu_millis: u64::MAX / 2,
        saturated_millis: u64::MAX / 2,
    });
    samples.push(future);
    samples.reverse();
    let room = judge(&samples);
    assert_eq!(room.verdict, HostRoomVerdict::Room, "{room:?}");
    assert!((room.measures.cpu_headroom.expect("headroom") - 1.0).abs() < 1e-9);
}

/// A host that reports no memory or no disk figure is not `full` for that
/// reason and cannot be `room`.
#[test]
fn test_missing_memory_or_disk_caps_the_verdict_at_ok() {
    let room = judge(
        &Host {
            disk_free_gib: vec![],
            ..Host::default()
        }
        .samples(),
    );
    assert_eq!(room.verdict, HostRoomVerdict::Ok, "{room:?}");
    let mut samples = Host::default().samples();
    for s in &mut samples {
        s.memory_available_bytes = None;
    }
    assert_eq!(judge(&samples).verdict, HostRoomVerdict::Ok);
}

/// Configured thresholds replace the defaults.
#[test]
fn test_configured_thresholds_apply() {
    let config = HostRoomConfig {
        window: Duration::hours(1),
        min_headroom: 0.9,
        ..HostRoomConfig::default()
    };
    let host = Host {
        saturated: 0.2,
        ..Host::default()
    };
    let samples = host.samples_over(Duration::hours(1));
    let room = host_room(&samples, &config, now(), liveness());
    assert_eq!(room.verdict, HostRoomVerdict::Full, "{room:?}");
    assert_eq!(room.full_causes, vec![FullCause::CpuHeadroom]);
    assert_eq!(room.measures.cpu_coverage, Duration::hours(1));
}

#[test]
fn test_unusable_thresholds_are_refused_naming_their_key() {
    let cases: Vec<(&str, HostRoomConfig)> = vec![
        (
            "fleet.capacity.window",
            HostRoomConfig {
                window: Duration::zero(),
                ..HostRoomConfig::default()
            },
        ),
        (
            "fleet.capacity.max-cpu-pressure",
            HostRoomConfig {
                max_cpu_pressure: 1.5,
                ..HostRoomConfig::default()
            },
        ),
        (
            "fleet.capacity.max-io-pressure",
            HostRoomConfig {
                max_io_pressure: -0.1,
                ..HostRoomConfig::default()
            },
        ),
        (
            "fleet.capacity.min-headroom",
            HostRoomConfig {
                min_headroom: f64::NAN,
                ..HostRoomConfig::default()
            },
        ),
        (
            "fleet.capacity.room-memory",
            HostRoomConfig {
                room_memory: 0.05,
                ..HostRoomConfig::default()
            },
        ),
        (
            "fleet.capacity.room-disk",
            HostRoomConfig {
                room_disk_bytes: 10 * GIB_BYTES,
                ..HostRoomConfig::default()
            },
        ),
    ];
    for (key, config) in cases {
        match config.validate() {
            Err(ModelError::Config { key: refused, .. }) => assert_eq!(refused, key),
            other => panic!("{key}: expected a refusal, got {other:?}"),
        }
        // The balance model refuses it too, since it reads the same table.
        let balance = BalanceConfig {
            capacity: config,
            ..BalanceConfig::default()
        };
        assert!(balance.validate().is_err(), "{key}");
    }
    assert!(HostRoomConfig::default().validate().is_ok());
}
