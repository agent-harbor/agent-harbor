// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Retirement is confirmed only when the whole tree is proven dead, and an
//! unconfirmed retirement is reported — as a warning trace event and as
//! `Telemetry::RetirementUnconfirmed` to the health sink:
//!
//! * with a cgroup, a member that does not descend from the plugin (here a
//!   process this test moved into the plugin cgroup) is killed by the
//!   reaper's own `cgroup.kill` at teardown, so the reaper empties and
//!   removes the cgroup and retirement is confirmed — no warning, and the
//!   member is dead when the teardown returns; and an owner's drop, whose
//!   kill is confirmed only once the cgroup holds no live process, returns
//!   only after such a member that takes a while to exit (768 MiB) is dead;
//! * after a reaper is killed outright, retirement is confirmed with a cgroup
//!   (the owner's failover `cgroup.kill` emptied and removed it) and
//!   unconfirmed without one (the root died with its reaper, but nothing can
//!   prove the rest of the tree dead); both cases warn that the reaper died.
//!   The tree includes a grandchild holding 768 MiB (below the plugin's 1 GiB
//!   `RLIMIT_DATA`), which takes a while to exit once killed, so the failover
//!   must wait for the cgroup to drain.
//!
//! Where this environment offers no writable cgroup v2, the cgroup cases
//! cannot be exercised and only the subreaper case runs (the containment is
//! asserted). This binary installs a process-wide subscriber that records
//! every warning (one test per binary, so no other test's warnings
//! interfere). Linux only: cgroups and the failover mechanisms
//! (parent-death signal, `cgroup.kill`) are Linux's; Windows has no reaper
//! and macOS has no failover (documented).

#![cfg(target_os = "linux")]

mod support;

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use ah_plugin_host::{ChildPhase, Knob, LinuxCgroupUse, OutboundCall, Telemetry, TreeContainment};
use serde_json::json;
use support::*;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// Records every WARN-or-worse event's fields.
#[derive(Clone, Default)]
struct WarningRecorder {
    warnings: Arc<Mutex<Vec<String>>>,
}

impl WarningRecorder {
    fn take(&self) -> Vec<String> {
        std::mem::take(
            &mut *self.warnings.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl Subscriber for WarningRecorder {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::WARN
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(fields.0);
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

/// The parent of `pid` (`/proc/<pid>/stat` field 4).
fn parent_of(pid: u32) -> Option<u32> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = text.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// The plugin cgroup a root runs in (`/sys/fs/cgroup/…`).
fn cgroup_of(pid: u32) -> Option<std::path::PathBuf> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let relative = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    Some(std::path::Path::new("/sys/fs/cgroup").join(relative.trim().trim_start_matches('/')))
}

/// Whether `pid` runs (exists and is not a zombie).
fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|text| text.rsplit_once(')').map(|(_, rest)| rest.trim_start().to_owned()))
        .is_some_and(|rest| !rest.starts_with('Z'))
}

/// Whether the health sink heard that a retirement of `child` was
/// unconfirmed.
fn unconfirmed_reported(sink: &RecordingSink, child: &ah_plugin_host::ChildKey) -> bool {
    sink.telemetry(child)
        .iter()
        .any(|(_, _, telemetry)| *telemetry == Telemetry::RetirementUnconfirmed)
}

#[test]
fn retirement_is_confirmed_only_when_the_whole_tree_is_proven_dead() {
    let recorder = WarningRecorder::default();
    tracing::subscriber::set_global_default(recorder.clone()).expect("install subscriber");
    run(
        "retirement_is_confirmed_only_when_the_whole_tree_is_proven_dead",
        TEST_BUDGET,
        move |log| async move {
            if expected_containment(LinuxCgroupUse::WhenWritable) == TreeContainment::LinuxCgroup {
                let package = package();
                let sink = RecordingSink::new(&log);
                let child = key("grouped", "shared");
                let host = start_with(
                    plan(
                        owner("daemon-ui", "outsider"),
                        policy(FAST),
                        vec![spec(&package, "grouped", "shared", &[])],
                    ),
                    &sink,
                    options(LinuxCgroupUse::WhenWritable),
                );
                ready(&host, &child, &log).await;
                let root = host.status(&child).and_then(|s| s.pid).expect("root pid");
                let cgroup = cgroup_of(root).expect("the root's cgroup");
                let beat = package.scratch("outsider");
                let mut outsider = std::process::Command::new(fixture_exe())
                    .arg("--grandchild")
                    .arg(&beat)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn the outsider");
                wait_heartbeat_alive(&beat, &log).await;
                std::fs::write(cgroup.join("cgroup.procs"), outsider.id().to_string())
                    .expect("move the outsider into the plugin cgroup");
                recorder.take();
                check!(log, host.stop_child(&child).await, "stopped");
                let alive = running(outsider.id());
                let warnings = recorder.take();
                for warning in &warnings {
                    log.line(format!("outsider: warning {warning}"));
                }
                let status = outsider.wait().expect("reap the outsider");
                log.line(format!(
                    "outsider {} running after the teardown {alive}; exit {status}; cgroup {} exists {}",
                    outsider.id(),
                    cgroup.display(),
                    cgroup.exists()
                ));
                check!(log, !alive, "the outsider outlived the teardown");
                check!(
                    log,
                    !warnings.iter().any(|w| w.contains("retirement unconfirmed")),
                    "the reaper did not empty and remove its cgroup itself"
                );
                check!(
                    log,
                    !unconfirmed_reported(&sink, &child),
                    "a confirmed retirement was reported to the health sink as unconfirmed"
                );
                check!(log, !cgroup.exists(), "the cgroup was left behind");
                host.shutdown().await;
                // The kill at an owner's drop is confirmed only once the
                // cgroup holds no live process: an outsider in the plugin
                // cgroup that takes a while to exit (768 MiB to free) is dead
                // when the drop returns, though no walk can see it.
                let package = support::package();
                let sink = RecordingSink::new(&log);
                let host = start_with(
                    plan(
                        owner("daemon-ui", "outsider-drop"),
                        policy(FAST),
                        vec![spec(&package, "grouped", "shared", &[])],
                    ),
                    &sink,
                    options(LinuxCgroupUse::WhenWritable),
                );
                ready(&host, &child, &log).await;
                let root = host.status(&child).and_then(|s| s.pid).expect("root pid");
                let cgroup = cgroup_of(root).expect("the root's cgroup");
                let beat = package.scratch("heavy-outsider");
                let mut outsider = std::process::Command::new(fixture_exe())
                    .arg("--grandchild")
                    .arg(&beat)
                    .args(["--hold-mib", "768"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .expect("spawn the heavy outsider");
                wait_heartbeat_alive(&beat, &log).await;
                std::fs::write(cgroup.join("cgroup.procs"), outsider.id().to_string())
                    .expect("move the heavy outsider into the plugin cgroup");
                drop(host);
                let alive = running(outsider.id());
                let status = outsider.wait().expect("reap the heavy outsider");
                let unconfirmed = sink
                    .telemetry(&child)
                    .into_iter()
                    .any(|(_, _, telemetry)| telemetry == Telemetry::KillUnconfirmed);
                log.line(format!(
                    "heavy outsider {} running when the drop returned {alive}; exit {status}; \
                     kill reported unconfirmed {unconfirmed}",
                    outsider.id()
                ));
                check!(
                    log,
                    !alive || unconfirmed,
                    "the drop's kill was confirmed while a cgroup member still ran"
                );
                check!(log, !alive, "the heavy outsider outlived the drop");
            } else {
                log.line("no writable cgroup here: the outsider case cannot be exercised");
            }
            for choice in cgroup_choices() {
                let package = package();
                let sink = RecordingSink::new(&log);
                let child = key("reported", "shared");
                let host = start_with(
                    plan(
                        owner("daemon-ui", "reaper-death-report"),
                        policy(&with(FAST, &[(Knob::RestartBudget, 0)])),
                        vec![spec(&package, "reported", "shared", &[])],
                    ),
                    &sink,
                    options(choice),
                );
                ready(&host, &child, &log).await;
                let status = host.status(&child).expect("status");
                let containment = status.containment.expect("containment");
                let root = status.pid.expect("root pid");
                // A grandchild that takes a while to exit once killed, so a
                // failover must wait for the cgroup to drain before it can
                // confirm anything.
                let heavy = package.scratch("heavy");
                host.request(
                    &child,
                    OutboundCall::new(
                        "spawn_grandchild",
                        json!({"heartbeat": arg(&heavy), "hold_mib": 768}),
                    ),
                    within(SLOW),
                )
                .await
                .expect("heavy grandchild spawned");
                wait_heartbeat_alive(&heavy, &log).await;
                let reaper = parent_of(root).expect("the root's parent");
                // Safety of the test itself: only ever kill this process's
                // own child.
                check!(
                    log,
                    parent_of(reaper) == Some(std::process::id()),
                    "the root's parent {reaper} is not this owner's reaper"
                );
                recorder.take();
                // SAFETY: plain syscall on this process's own child.
                unsafe { libc::kill(libc::pid_t::try_from(reaper).expect("pid"), libc::SIGKILL) };
                check!(
                    log,
                    wait_phase(&host, &child, ChildPhase::Halted, SLOW).await,
                    "the generation did not end: {:?}",
                    host.status(&child)
                );
                let warnings = recorder.take();
                for warning in &warnings {
                    log.line(format!("{containment:?}: warning {warning}"));
                }
                let died = warnings.iter().any(|w| w.contains("reaper died"));
                let unconfirmed = warnings
                    .iter()
                    .any(|w| w.contains("retirement unconfirmed") && w.contains("reported"));
                check!(
                    log,
                    died,
                    "{containment:?}: the reaper's death was not reported"
                );
                let reported = unconfirmed_reported(&sink, &child);
                check!(
                    log,
                    reported == unconfirmed,
                    "{containment:?}: the health sink heard RetirementUnconfirmed {reported}, \
                     the warning said {unconfirmed}"
                );
                if containment == TreeContainment::LinuxCgroup {
                    check!(
                        log,
                        !unconfirmed,
                        "the cgroup failover proved the tree dead, yet retirement was unconfirmed"
                    );
                } else {
                    check!(
                        log,
                        unconfirmed,
                        "without a cgroup the tree cannot be proven dead, yet retirement was \
                         confirmed"
                    );
                }
                host.shutdown().await;
                if containment != TreeContainment::LinuxCgroup {
                    // The documented gap: without a cgroup the grandchild
                    // outlived its reaper; end it (identity from its own
                    // heartbeat).
                    if let Some((pid, _)) = heartbeat(&heavy) {
                        // SAFETY: plain syscall on the process that writes
                        // the heartbeat.
                        unsafe {
                            libc::kill(libc::pid_t::try_from(pid).expect("pid"), libc::SIGKILL)
                        };
                    }
                }
                assert_heartbeat_stops(&heavy, DEATH, &log).await;
            }
        },
    );
}
