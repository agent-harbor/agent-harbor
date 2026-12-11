// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the cap, the probe's parsing and the escalation decisions.
//! The guard's thread and the real stop are exercised end to end in
//! `tests/guard_stops_a_growing_process.rs`. The probe is scripted here
//! ([`Scripted`]) because these tests check the decisions for footprints a
//! test process cannot be made to have on demand.

use super::*;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[test]
fn caps_parse_in_every_documented_form() {
    assert_eq!(parse_cap("off"), Ok(CapSetting::Off));
    assert_eq!(parse_cap(" OFF "), Ok(CapSetting::Off));
    assert_eq!(parse_cap("1048576"), Ok(CapSetting::Bytes(MIB)));
    assert_eq!(parse_cap("512KiB"), Ok(CapSetting::Bytes(512 * KIB)));
    assert_eq!(parse_cap("300 MiB"), Ok(CapSetting::Bytes(300 * MIB)));
    assert_eq!(parse_cap("6gib"), Ok(CapSetting::Bytes(6 * GIB)));
    assert_eq!(parse_cap("6G"), Ok(CapSetting::Bytes(6 * GIB)));
    assert_eq!(parse_cap("6GB"), Ok(CapSetting::Bytes(6 * GIB)));
    assert_eq!(parse_cap("25%"), Ok(CapSetting::PercentOfHost(25.0)));
    assert_eq!(parse_cap("12.5 %"), Ok(CapSetting::PercentOfHost(12.5)));
}

#[test]
fn caps_that_make_no_sense_are_refused() {
    for bad in [
        "",
        "lots",
        "0",
        "0MiB",
        "-5",
        "5TiB",
        "0%",
        "101%",
        "abc%",
        "NaN%",
        "99999999999999999999G",
    ] {
        assert!(parse_cap(bad).is_err(), "{bad:?} must not parse");
    }
}

#[test]
fn each_component_has_its_own_cap_variable() {
    assert_eq!(
        component_cap_env("agent-recorder"),
        "AH_MEMORY_CAP_AGENT_RECORDER"
    );
    assert_eq!(component_cap_env("daemon"), "AH_MEMORY_CAP_DAEMON");
}

#[test]
fn the_default_cap_is_a_quarter_of_the_memory_up_to_a_ceiling() {
    // A 31 GB host (nixos-ci-bare-004): a quarter of it.
    let small = 31 * GIB;
    assert_eq!(default_cap(small), small / 100 * 25);
    // A 256 GiB host: the ceiling.
    assert_eq!(default_cap(256 * GIB), DEFAULT_CAP_CEILING);
}

#[test]
fn a_component_ceiling_lowers_only_the_default() {
    let memory = Some(31 * GIB);
    // Unset: a quarter of the memory, at most the component's ceiling.
    assert_eq!(
        resolve_cap_up_to(None, memory, 2 * GIB),
        (Some(2 * GIB), None)
    );
    assert_eq!(default_cap_up_to(4 * GIB, 2 * GIB), 4 * GIB / 100 * 25);
    // Set: taken as it is, above the ceiling too.
    assert_eq!(
        resolve_cap_up_to(Some("6GiB"), memory, 2 * GIB),
        (Some(6 * GIB), None)
    );
    assert_eq!(
        resolve_cap_up_to(Some("off"), memory, 2 * GIB),
        (None, None)
    );
}

#[test]
fn resolving_the_cap_reports_a_bad_setting_and_uses_the_default() {
    let memory = Some(16 * GIB);
    assert_eq!(
        resolve_cap(None, memory),
        (Some(default_cap(16 * GIB)), None)
    );
    assert_eq!(resolve_cap(Some("off"), memory), (None, None));
    assert_eq!(resolve_cap(Some("2GiB"), memory), (Some(2 * GIB), None));
    assert_eq!(resolve_cap(Some("50%"), memory), (Some(8 * GIB), None));
    let (cap, problem) = resolve_cap(Some("plenty"), memory);
    assert_eq!(cap, Some(default_cap(16 * GIB)));
    assert!(problem.is_some_and(|p| p.contains("plenty")));
    // Without the available memory only an absolute cap can be enforced.
    assert_eq!(resolve_cap(None, None), (None, None));
    assert_eq!(resolve_cap(Some("25%"), None), (None, None));
    assert_eq!(resolve_cap(Some("1GiB"), None), (Some(GIB), None));
}

#[test]
fn the_footprint_is_anonymous_shared_and_swapped_memory() {
    let status = "Name:\tah\nVmRSS:\t    8701040 kB\nRssAnon:\t 8688844 kB\nRssFile:\t   12196 kB\n\
                  RssShmem:\t       4 kB\nVmSwap:\t36031468 kB\nThreads:\t58\n";
    assert_eq!(
        parse_status_footprint(status),
        Some((8_688_844 + 4 + 36_031_468) * KIB)
    );
    // A kernel without the breakdown: VmRSS stands in.
    assert_eq!(
        parse_status_footprint("VmRSS:\t100 kB\nVmSwap:\t5 kB\n"),
        Some(105 * KIB)
    );
    assert_eq!(parse_status_footprint("Name:\tah\n"), None);
    assert_eq!(
        parse_meminfo_total("MemTotal:       32765432 kB\nMemFree: 1 kB\n"),
        Some(32_765_432 * KIB)
    );
}

#[test]
fn the_probe_measures_this_process() {
    let footprint = ProcSelfStatus.footprint().expect("this test runs on Linux");
    assert!(
        footprint > MIB,
        "a test process holds more than a megabyte: {footprint}"
    );
}

#[test]
fn a_cgroup_limit_lowers_the_available_memory() {
    assert_eq!(
        cgroup_v2_path("0::/user.slice/app.slice/x.scope\n"),
        Some("/user.slice/app.slice/x.scope".into())
    );
    assert_eq!(cgroup_v2_path("12:memory:/legacy\n"), None);
    let root = std::env::temp_dir().join(format!("ah-memory-guard-cgroup-{}", std::process::id()));
    let leaf = root.join("user.slice").join("app.slice").join("x.scope");
    std::fs::create_dir_all(&leaf).expect("create the fake cgroup tree");
    std::fs::write(root.join("user.slice").join("memory.max"), "max\n").unwrap();
    std::fs::write(
        root.join("user.slice").join("app.slice").join("memory.max"),
        "4294967296\n",
    )
    .unwrap();
    std::fs::write(leaf.join("memory.max"), "8589934592\n").unwrap();
    // The lowest limit on the path wins, wherever it is set.
    assert_eq!(
        cgroup_memory_limit(&root, "/user.slice/app.slice/x.scope"),
        Some(4 * GIB)
    );
    assert_eq!(cgroup_memory_limit(&root, "/user.slice"), None);
    let _ = std::fs::remove_dir_all(&root);
}

fn escalation() -> Escalation {
    Escalation::new(Thresholds::for_cap(1000), Duration::from_secs(60))
}

#[test]
fn the_soft_limit_is_reported_once_per_crossing() {
    let mut e = escalation();
    assert_eq!(e.thresholds().soft, 800);
    assert_eq!(e.assess(100), Assessment::Below);
    assert_eq!(e.assess(800), Assessment::Soft { crossed: true });
    assert_eq!(e.assess(900), Assessment::Soft { crossed: false });
    assert_eq!(e.assess(850), Assessment::Soft { crossed: false });
    // Back below, then up again: a new crossing.
    assert_eq!(e.assess(799), Assessment::Below);
    assert_eq!(e.assess(810), Assessment::Soft { crossed: true });
    assert_eq!(e.assess(1000), Assessment::OverCap);
}

#[test]
fn shedding_that_brings_the_process_under_the_cap_stops_nothing() {
    let mut e = escalation();
    let now = Instant::now();
    assert_eq!(e.after_shed(999, now), AfterShed::Recovered);
    assert_eq!(
        e.after_shed(999, now + Duration::from_secs(3600)),
        AfterShed::Recovered
    );
    assert!(!e.stopping());
}

#[test]
fn a_process_over_the_cap_is_told_to_stop_then_exited_after_the_grace() {
    let mut e = escalation();
    let at = Instant::now();
    assert_eq!(e.after_shed(1000, at), AfterShed::RequestStop);
    e.stop_delivered(at);
    assert!(e.stopping());
    assert!(!e.stop_overdue(at + Duration::from_secs(59)));
    // Overdue whatever the footprint: it was told to stop and did not.
    assert!(e.stop_overdue(at + Duration::from_secs(60)));
}

#[test]
fn a_stop_that_cannot_be_delivered_is_asked_again_then_forced() {
    let mut e = escalation();
    let at = Instant::now();
    assert_eq!(e.after_shed(5000, at), AfterShed::RequestStop);
    // Not delivered (no SIGTERM handler yet): asked again at the next check.
    assert_eq!(
        e.after_shed(5000, at + Duration::from_secs(10)),
        AfterShed::RequestStop
    );
    assert!(!e.stopping());
    // Over the cap for the whole grace period without a delivered stop.
    assert_eq!(
        e.after_shed(5000, at + Duration::from_secs(60)),
        AfterShed::ForceExit
    );
}

#[test]
fn recovering_before_a_stop_was_delivered_restarts_the_grace() {
    let mut e = escalation();
    let at = Instant::now();
    assert_eq!(e.after_shed(5000, at), AfterShed::RequestStop);
    assert_eq!(
        e.after_shed(10, at + Duration::from_secs(30)),
        AfterShed::Recovered
    );
    assert_eq!(
        e.after_shed(5000, at + Duration::from_secs(61)),
        AfterShed::RequestStop
    );
}

/// A probe that reports what the test sets.
struct Scripted(Arc<AtomicU64>);

impl FootprintProbe for Scripted {
    fn footprint(&self) -> io::Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

fn guard_with(footprint: &Arc<AtomicU64>, shed: &Arc<AtomicUsize>, grace: Duration) -> MemoryGuard {
    let counter = Arc::clone(shed);
    MemoryGuard::new(
        "test",
        1000,
        Duration::from_millis(1),
        grace,
        Box::new(Scripted(Arc::clone(footprint))),
    )
    .with_shedder(
        "count",
        Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
    )
}

#[test]
fn a_check_sheds_on_crossing_the_soft_limit_and_stops_at_the_cap() {
    let footprint = Arc::new(AtomicU64::new(0));
    let shed = Arc::new(AtomicUsize::new(0));
    let grace = Duration::from_millis(50);
    let mut guard = guard_with(&footprint, &shed, grace);
    let stops = Cell::new(0);
    let exits = Cell::new(0);
    let stop = || {
        stops.set(stops.get() + 1);
        true
    };
    let exit = || exits.set(exits.get() + 1);

    footprint.store(10, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    assert_eq!(
        (shed.load(Ordering::SeqCst), stops.get()),
        (0, 0),
        "below: nothing"
    );

    footprint.store(850, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    assert!(!guard.check(&stop, &exit));
    assert_eq!(
        (shed.load(Ordering::SeqCst), stops.get()),
        (1, 0),
        "soft: shed once per crossing"
    );

    footprint.store(1200, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    assert_eq!(stops.get(), 1, "over the cap after shedding: stop");
    assert_eq!(exits.get(), 0);

    // Within the grace: wait, without asking again, whatever the footprint.
    footprint.store(10, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    assert_eq!((stops.get(), exits.get()), (1, 0));
    // Past the grace and still running: exit.
    std::thread::sleep(grace + Duration::from_millis(10));
    assert!(guard.check(&stop, &exit));
    assert_eq!((stops.get(), exits.get()), (1, 1));
}

#[test]
fn a_stop_that_was_not_delivered_is_retried() {
    let footprint = Arc::new(AtomicU64::new(1200));
    let shed = Arc::new(AtomicUsize::new(0));
    let mut guard = guard_with(&footprint, &shed, Duration::from_secs(3600));
    let attempts = Cell::new(0);
    let handler_installed = Cell::new(false);
    let stop = || {
        attempts.set(attempts.get() + 1);
        handler_installed.get()
    };
    let exit = || panic!("must not exit within the grace");
    assert!(!guard.check(&stop, &exit));
    assert!(!guard.check(&stop, &exit));
    handler_installed.set(true);
    assert!(!guard.check(&stop, &exit));
    // Delivered: no further attempts while the process shuts down.
    assert!(!guard.check(&stop, &exit));
    assert_eq!(attempts.get(), 3);
}

#[test]
fn a_shedder_that_frees_enough_keeps_the_process_running() {
    let footprint = Arc::new(AtomicU64::new(1500));
    let freed = Arc::clone(&footprint);
    let mut guard = MemoryGuard::new(
        "test",
        1000,
        Duration::from_millis(1),
        Duration::ZERO,
        Box::new(Scripted(Arc::clone(&footprint))),
    )
    .with_shedder(
        "cache",
        Box::new(move || freed.store(400, Ordering::SeqCst)),
    );
    let stopped = Cell::new(false);
    assert!(!guard.check(
        &|| {
            stopped.set(true);
            true
        },
        &|| panic!("must not exit")
    ));
    assert!(
        !stopped.get(),
        "the shedder brought the process under the cap"
    );
}

/// Above the soft limit the allocator is trimmed at every check, not only
/// when the limit is crossed: glibc keeps freed heap in its arenas, and a
/// recorder over its soft limit on nixos-ci-bare-003 (2026-12-04) went from
/// 8.7 GB to 4.7 GB on a single `malloc_trim` at its cap after climbing
/// there untrimmed (issue 2026-12-04-the-recorders-memory-guard-ends-the-
/// whole-agent-session-when-its-agent-builds).
#[test]
fn above_the_soft_limit_every_check_returns_freed_heap_to_the_system() {
    let footprint = Arc::new(AtomicU64::new(10));
    let shed = Arc::new(AtomicUsize::new(0));
    let trims = Arc::new(AtomicUsize::new(0));
    let mut guard = guard_with(&footprint, &shed, Duration::from_secs(3600));
    let counted = Arc::clone(&trims);
    guard.trimmer = Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let stop = || panic!("must not stop below the cap");
    let exit = || panic!("must not exit below the cap");

    assert!(!guard.check(&stop, &exit));
    assert_eq!(trims.load(Ordering::SeqCst), 0, "below: no trim");

    footprint.store(850, Ordering::SeqCst);
    for _ in 0..3 {
        assert!(!guard.check(&stop, &exit));
    }
    assert_eq!(
        shed.load(Ordering::SeqCst),
        1,
        "the shedders run once per crossing"
    );
    assert_eq!(
        trims.load(Ordering::SeqCst),
        3,
        "the allocator is trimmed at every check above the soft limit"
    );

    footprint.store(10, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    assert_eq!(trims.load(Ordering::SeqCst), 3, "below again: no trim");
}

/// The recorder registers its shedders after the guard started
/// ([`add_shedder`], PMB-AREQ6 step 2): the guard of their component runs
/// them when it sheds, a guard of another component does not, and a dropped
/// handle removes one. The registry is process-wide and other tests' guards
/// run in parallel, so these use components of their own.
#[test]
fn a_shedder_registered_after_the_guard_started_runs_when_its_guard_sheds() {
    let component = "added-shedder-test";
    let footprint = Arc::new(AtomicU64::new(1500));
    let mut guard = MemoryGuard::new(
        component,
        1000,
        Duration::from_millis(1),
        Duration::from_secs(3600),
        Box::new(Scripted(Arc::clone(&footprint))),
    );
    guard.trimmer = Box::new(|| {});
    let mut other = MemoryGuard::new(
        "added-shedder-test-other",
        1000,
        Duration::from_millis(1),
        Duration::from_secs(3600),
        Box::new(Scripted(Arc::new(AtomicU64::new(850)))),
    );
    other.trimmer = Box::new(|| {});
    let runs = Arc::new(AtomicUsize::new(0));
    let (counter, freed) = (Arc::clone(&runs), Arc::clone(&footprint));
    let handle = add_shedder(
        component,
        "frees",
        Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            freed.store(400, Ordering::SeqCst);
        }),
    );
    let stopped = Cell::new(false);
    let stop = || {
        stopped.set(true);
        true
    };
    let exit = || panic!("must not exit");

    assert!(!other.check(&stop, &exit));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "another component's guard does not run it"
    );
    assert!(!guard.check(&stop, &exit));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "its guard ran it at the cap"
    );
    assert!(
        !stopped.get(),
        "the shedder brought the process under the cap"
    );

    drop(handle);
    footprint.store(1500, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "a dropped handle removes it"
    );
    assert!(stopped.get(), "nothing freed: the guard stops the process");
}

/// Crossing the soft limit tells every warning listener, once per crossing,
/// with what the guard measured; a listener whose handle is dropped is told
/// nothing more. The registry is process-wide and other tests' guards run in
/// parallel, so the listener keeps only this guard's component.
#[test]
fn crossing_the_soft_limit_warns_every_listener_once_per_crossing() {
    let component = "warning-listener-test";
    let footprint = Arc::new(AtomicU64::new(10));
    let mut guard = MemoryGuard::new(
        component,
        1000,
        Duration::from_millis(1),
        Duration::from_secs(3600),
        Box::new(Scripted(Arc::clone(&footprint))),
    );
    guard.trimmer = Box::new(|| {});
    let heard = Arc::new(std::sync::Mutex::new(Vec::<MemoryWarning>::new()));
    let sink = Arc::clone(&heard);
    let listener = add_warning_listener(Box::new(move |warning: &MemoryWarning| {
        if warning.component == component {
            sink.lock().unwrap().push(warning.clone());
        }
    }));
    let stop = || panic!("must not stop below the cap");
    let exit = || panic!("must not exit below the cap");

    for level in [850, 900, 10, 820] {
        footprint.store(level, Ordering::SeqCst);
        assert!(!guard.check(&stop, &exit));
    }
    let warnings = heard.lock().unwrap().clone();
    assert_eq!(
        warnings,
        vec![
            MemoryWarning {
                component: component.to_string(),
                footprint: 850,
                soft_limit: 800,
                cap: 1000,
            },
            MemoryWarning {
                component: component.to_string(),
                footprint: 820,
                soft_limit: 800,
                cap: 1000,
            },
        ],
        "one warning per crossing, none while it stays above"
    );
    assert!(
        warnings[0].message().contains("850 B"),
        "{}",
        warnings[0].message()
    );

    drop(listener);
    footprint.store(10, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    footprint.store(850, Ordering::SeqCst);
    assert!(!guard.check(&stop, &exit));
    assert_eq!(
        heard.lock().unwrap().len(),
        2,
        "a dropped listener hears nothing"
    );
}

#[test]
fn the_stop_is_not_sent_to_a_process_without_a_sigterm_handler() {
    // A test process has the default SIGTERM action: sending it would kill
    // the test runner, so the guard must refuse.
    // SAFETY: queries the current action only.
    let default = unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut current) == 0
            && current.sa_sigaction == libc::SIG_DFL
    };
    if default {
        assert!(!request_stop_with_sigterm());
    }
}

const MB: u64 = 1_000_000;

/// Runs a daemon's guard (cap 8 GiB, the daemon's growth limit) over
/// `minutes` of simulated time, a check every 10 s, the footprint at each
/// second given by `curve`. Returns the second at which the guard asked the
/// process to stop, if it did, and the footprint then.
fn simulate_daemon(minutes: u64, curve: impl Fn(u64) -> u64) -> Option<(u64, u64)> {
    let footprint = Arc::new(AtomicU64::new(curve(0)));
    let start = Instant::now();
    let mut guard = MemoryGuard::new(
        "daemon",
        8 * GIB,
        Duration::from_secs(10),
        Duration::from_secs(60),
        Box::new(Scripted(Arc::clone(&footprint))),
    )
    .with_growth_limit(GrowthLimit::for_component("daemon").unwrap(), start);
    let stopped = Cell::new(false);
    let stop = || {
        stopped.set(true);
        true
    };
    for second in (10..=minutes * 60).step_by(10) {
        footprint.store(curve(second), Ordering::SeqCst);
        guard.check_at(start + Duration::from_secs(second), &stop, &|| {});
        if stopped.get() {
            return Some((second, curve(second)));
        }
    }
    None
}

/// A noise of ±30 MB, so a flat footprint is not perfectly flat.
fn jitter(second: u64) -> u64 {
    (second * 7919 % 61) * MB
}

/// The daemon measured on nixos-ci-bare-001 (2026-11-25, 165 wrappers, 112
/// connections): 2.9 GB at 3 min while it read a 913 MB recording, 2.5 GB at
/// 4 min, then flat at 2.53-2.74 GB. Two hours of it are not stopped.
#[test]
fn a_daemon_settled_after_its_start_up_is_not_stopped() {
    let curve = |second: u64| match second {
        0..=180 => 300 * MB + second * 2_600 * MB / 180,
        181..=240 => 2_900 * MB,
        _ => 2_530 * MB + jitter(second),
    };
    assert_eq!(simulate_daemon(120, curve), None);
}

/// One step that then stays flat (a client reading a long session once) is
/// not a leak.
#[test]
fn one_step_that_stays_flat_is_not_stopped() {
    let curve = |second: u64| {
        let base = 2_700 * MB + jitter(second);
        if second >= 41 * 60 {
            base + 1_500 * MB
        } else {
            base
        }
    };
    assert_eq!(simulate_daemon(180, curve), None);
}

/// A steady leak of 1 MB/s after the start-up is stopped within about two
/// growth windows of the start-up's end, far below the cap.
#[test]
fn a_steady_leak_of_one_megabyte_a_second_is_stopped_below_the_cap() {
    let curve = |second: u64| 2_700 * MB + second * MB + jitter(second);
    let (second, footprint) = simulate_daemon(120, curve).expect("the leak is stopped");
    assert!(second <= 36 * 60, "stopped only after {second} s");
    assert!(
        footprint < 8 * GIB,
        "stopped at the cap ({footprint} bytes), not by its growth"
    );
}

/// The steps of the leaking bare-001 daemon after a flat start: +1.7 GB and
/// +1.3 GB 13 minutes apart (20:34 and 20:47, 2026-11-25), then more.
#[test]
fn repeated_steps_are_stopped_below_the_cap() {
    let curve = |second: u64| {
        let steps = [(40 * 60, 1_700), (53 * 60, 1_300), (64 * 60, 1_200)];
        2_700 * MB
            + jitter(second)
            + steps.iter().filter(|(at, _)| second >= *at).map(|(_, mb)| mb * MB).sum::<u64>()
    };
    let (_, footprint) = simulate_daemon(120, curve).expect("the steps are stopped");
    assert!(footprint < 8 * GIB, "stopped at the cap, not by its growth");
}
