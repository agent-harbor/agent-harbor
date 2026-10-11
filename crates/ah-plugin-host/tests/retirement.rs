// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Teardown *confirms* retirement: after the host kills a generation's tree
//! it waits (bounded by the retirement timeout) until the root is reaped and,
//! with a Linux cgroup, until the cgroup is empty and removed. An unconfirmed
//! retirement is reported only as a warning trace event, so this binary
//! installs a process-wide subscriber that records every warning the host
//! emits and asserts there are none across repeated teardowns of trees with
//! grandchildren. On Linux it also asserts that no per-generation cgroup of
//! this process is left behind once a teardown has returned.

mod support;

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use ah_plugin_host::{Knob, OutboundCall};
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
        let mut fields = Fields(format!(
            "{} {}: ",
            event.metadata().level(),
            event.metadata().target()
        ));
        event.record(&mut fields);
        self.warnings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(fields.0);
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

/// This process's leftover per-generation cgroups (`ah-plugin-host.<pid>.<n>`
/// below its own cgroup). Cgroups exist only on Linux; elsewhere the host
/// creates none, so the list is empty by construction.
fn leftover_cgroups() -> Vec<String> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let Some(own) = std::fs::read_to_string("/proc/self/cgroup").ok().and_then(|text| {
        text.lines().find_map(|line| {
            line.strip_prefix("0::")
                .map(|path| path.trim().trim_start_matches('/').to_owned())
        })
    }) else {
        return Vec::new();
    };
    let prefix = format!("ah-plugin-host.{}.", std::process::id());
    std::fs::read_dir(std::path::Path::new("/sys/fs/cgroup").join(own))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with(&prefix))
                .collect()
        })
        .unwrap_or_default()
}

/// Each cycle: start a generation, give it an in-group grandchild and an
/// orphaned in-group grandchild, then stop it (the last generation is ended by
/// owner cancellation instead). Every teardown must confirm retirement — a
/// warning would mean the host published `Stopped` without knowing the tree
/// was gone — and leave no cgroup behind.
#[test]
fn every_teardown_confirms_retirement_of_the_whole_tree() {
    let recorder = WarningRecorder::default();
    tracing::subscriber::set_global_default(recorder.clone()).expect("install subscriber");
    run(
        "every_teardown_confirms_retirement_of_the_whole_tree",
        TEST_BUDGET,
        move |log| async move {
            const CYCLES: usize = 3;
            for choice in cgroup_choices() {
                let package = package();
                let sink = RecordingSink::new(&log);
                let child = key("retire", "shared");
                let host = start_with(
                    plan(
                        owner("daemon-ui", "retirement"),
                        policy(&with(FAST, &[(Knob::RestartBudget, 0)])),
                        vec![spec(&package, "retire", "shared", &[])],
                    ),
                    &sink,
                    options(choice),
                );
                for cycle in 0..CYCLES {
                    if cycle > 0 {
                        check!(log, host.start_child(&child), "restart cycle {cycle}");
                    }
                    ready(&host, &child, &log).await;
                    let mut beats = Vec::new();
                    for orphan in [false, true] {
                        let beat = package.scratch(&format!("{choice:?}-{cycle}-{orphan}"));
                        let spawned = host
                            .request(
                                &child,
                                OutboundCall::new(
                                    "spawn_grandchild",
                                    json!({"heartbeat": arg(&beat), "detach": false, "orphan": orphan}),
                                ),
                                within(SLOW),
                            )
                            .await;
                        log.line(format!(
                            "{choice:?} cycle {cycle} orphan={orphan}: {spawned:?}"
                        ));
                        check!(log, spawned.is_ok(), "grandchild spawned: {spawned:?}");
                        wait_heartbeat_alive(&beat, &log).await;
                        beats.push(beat);
                    }
                    if cycle + 1 < CYCLES {
                        check!(
                            log,
                            host.stop_child(&child).await,
                            "stopped (cycle {cycle})"
                        );
                    } else {
                        host.cancel().await;
                    }
                    let leftover = leftover_cgroups();
                    check!(
                        log,
                        leftover.is_empty(),
                        "{choice:?} cycle {cycle}: cgroups left after teardown: {leftover:?}"
                    );
                    for beat in &beats {
                        assert_heartbeat_stops(beat, DEATH, &log).await;
                    }
                }
            }
            let warnings = recorder
                .warnings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            for warning in &warnings {
                log.line(format!("warning: {warning}"));
            }
            check!(
                log,
                warnings.is_empty(),
                "{} warning(s) during teardown",
                warnings.len()
            );
        },
    );
}
