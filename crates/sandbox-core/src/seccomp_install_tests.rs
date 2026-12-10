// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A seccomp filter the caller requested ([`Sandbox::with_seccomp`]) is in
//! force, or the sandbox refuses to run its workload, unless the caller
//! explicitly allowed an unfiltered sandbox
//! ([`Sandbox::allowing_unfiltered_seccomp`]). "Enabled" is logged only once
//! the filter is installed, and the state ([`SeccompStatus`]) is what the
//! status getter and the audit channel report.
//!
//! These tests force the installation's outcome through the
//! `forced_seccomp_install` seam: loading the real notify filter into the
//! test process would leave the test thread's next `openat` waiting for a
//! supervisor that nothing runs. The launch path, which needs no seam (it
//! never installs a filter itself), is also covered end to end in
//! `tests/seccomp_install.rs` and by `sbx-helper`'s `tests/seccomp_install.rs`.
//! (`start` used to swallow a failure to enter the namespaces or to set the
//! filesystem isolation up the same way; `tests.rs` holds those fatal.)

use std::sync::{Arc, Mutex};

use sandbox_proto::Message;
use sandbox_seccomp::SeccompConfig;
use tokio::sync::mpsc;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

use crate::error::Error;
use crate::scratch_user_env::{ScratchUserEnv, fixture_base};
use crate::tests::{TestLog, no_mounts, no_namespaces};
use crate::{NamespaceConfig, ProcessConfig, Sandbox, SeccompStatus};

/// What the sandbox logs once, and only once, the filter is installed.
const ENABLED: &str = "Seccomp dynamic filesystem access control enabled";
/// The marker of the warning an allowed unfiltered sandbox logs.
const UNFILTERED: &str = "the sandbox runs its workload UNFILTERED";
/// The reason the forced failures give.
const NO_NOTIFY: &str = "seccomp user notification is not available";

/// Every event emitted on the threads it is the default subscriber of, as
/// (level, message followed by its fields).
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<(Level, String)>>>);

impl Events {
    /// Capture this thread's events until the guard drops.
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        tracing::subscriber::set_default(self.clone())
    }

    fn all(&self) -> Vec<(Level, String)> {
        self.0.lock().expect("events").clone()
    }

    /// The events whose text contains `text`.
    fn containing(&self, text: &str) -> Vec<(Level, String)> {
        self.all().into_iter().filter(|(_, line)| line.contains(text)).collect()
    }
}

impl Subscriber for Events {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut text = EventText::default();
        event.record(&mut text);
        self.0.lock().expect("events").push((*event.metadata().level(), text.0));
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

/// An event's message, then ` name=value` for each other field.
#[derive(Default)]
struct EventText(String);

impl tracing::field::Visit for EventText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0.insert_str(0, &format!("{value:?}"));
        } else {
            self.0.push_str(&format!(" {}={value:?}", field.name()));
        }
    }
}

/// A sandbox in `namespaces` that requests seccomp, with an audit channel,
/// and whose installation reports `installed`.
fn requesting_seccomp(
    namespaces: NamespaceConfig,
    installed: std::result::Result<(), String>,
) -> (Sandbox, mpsc::UnboundedReceiver<Message>) {
    let (audit_tx, audit_rx) = mpsc::unbounded_channel();
    let mut sandbox = Sandbox::with_namespace_config(namespaces).with_seccomp(SeccompConfig {
        audit_tx: Some(audit_tx),
        ..SeccompConfig::default()
    });
    sandbox.forced_seccomp_install = Some(installed);
    (sandbox, audit_rx)
}

/// The `(state, reason)` of every seccomp audit entry received so far.
fn seccomp_audits(
    audit_rx: &mut mpsc::UnboundedReceiver<Message>,
) -> Vec<(String, Option<String>)> {
    let mut audits = Vec::new();
    while let Ok(message) = audit_rx.try_recv() {
        if let Message::Audit(entry) = message {
            if entry.event == SeccompStatus::AUDIT_EVENT {
                audits.push((
                    entry.details["state"].as_str().unwrap_or_default().to_string(),
                    entry.details["reason"].as_str().map(str::to_string),
                ));
            }
        }
    }
    audits
}

/// A filter that cannot be installed makes `start` fail, naming why, and
/// leaves the state `refused`: no "enabled" line, and the refusal audited.
/// Before the fix, `start` logged the failure at debug level and returned
/// `Ok`, so its caller ran the workload with no filter at all.
#[tokio::test]
async fn start_refuses_a_seccomp_filter_it_cannot_install() {
    let mut log = TestLog::new("start_refuses_a_seccomp_filter_it_cannot_install");
    let events = Events::default();
    let _capture = events.capture();
    let (mut sandbox, mut audit_rx) =
        requesting_seccomp(no_namespaces(), Err(NO_NOTIFY.to_string()));

    let started = sandbox.start().await;
    let audits = seccomp_audits(&mut audit_rx);
    log.record(format_args!(
        "start: {started:?}\nstatus: {}\naudits: {audits:?}\nevents: {:#?}",
        sandbox.seccomp_status(),
        events.all()
    ));

    match started {
        Err(Error::Seccomp(message)) => assert!(message.contains(NO_NOTIFY), "{message}"),
        other => panic!("start must refuse a filter it cannot install, got {other:?}"),
    }
    assert_eq!(
        sandbox.seccomp_status(),
        &SeccompStatus::Refused {
            reason: NO_NOTIFY.to_string()
        }
    );
    assert_eq!(
        events.containing(ENABLED),
        vec![],
        "'enabled' logged for a filter that is not installed"
    );
    assert_eq!(
        audits,
        vec![("refused".to_string(), Some(NO_NOTIFY.to_string()))]
    );
}

/// Only an explicit `allowing_unfiltered_seccomp` lets the sandbox start
/// without the filter: once, with a warning that names the reason, the state
/// `unfiltered`, and the state audited. Still no "enabled" line.
#[tokio::test]
async fn start_runs_unfiltered_only_when_allowed_and_warns() {
    let mut log = TestLog::new("start_runs_unfiltered_only_when_allowed_and_warns");
    let events = Events::default();
    let _capture = events.capture();
    let (sandbox, mut audit_rx) = requesting_seccomp(no_namespaces(), Err(NO_NOTIFY.to_string()));
    let mut sandbox = sandbox.allowing_unfiltered_seccomp();

    let started = sandbox.start().await;
    let audits = seccomp_audits(&mut audit_rx);
    log.record(format_args!(
        "start: {started:?}\nstatus: {}\naudits: {audits:?}\nevents: {:#?}",
        sandbox.seccomp_status(),
        events.all()
    ));

    assert!(
        started.is_ok(),
        "an allowed unfiltered sandbox starts: {started:?}"
    );
    assert_eq!(
        sandbox.seccomp_status(),
        &SeccompStatus::Unfiltered {
            reason: NO_NOTIFY.to_string()
        }
    );
    let warnings = events.containing(UNFILTERED);
    assert_eq!(warnings.len(), 1, "one warning: {warnings:#?}");
    assert_eq!(warnings[0].0, Level::WARN, "{warnings:#?}");
    assert!(warnings[0].1.contains(NO_NOTIFY), "{warnings:#?}");
    assert_eq!(events.containing(ENABLED), vec![]);
    assert_eq!(
        audits,
        vec![("unfiltered".to_string(), Some(NO_NOTIFY.to_string()))]
    );
}

/// Requesting the filter logs nothing about it being enabled; `start` logs
/// "enabled" once the installation succeeded, and only then, with the state
/// `filtered` audited.
#[tokio::test]
async fn start_logs_enabled_only_once_the_filter_is_installed() {
    let mut log = TestLog::new("start_logs_enabled_only_once_the_filter_is_installed");
    let events = Events::default();
    let _capture = events.capture();
    let (mut sandbox, mut audit_rx) = requesting_seccomp(no_namespaces(), Ok(()));

    // Requested, not installed: neither the status nor the log says
    // otherwise, and nothing is audited yet.
    assert_eq!(sandbox.seccomp_status(), &SeccompStatus::Requested);
    assert_eq!(events.containing(ENABLED), vec![]);
    assert_eq!(seccomp_audits(&mut audit_rx), vec![]);

    let started = sandbox.start().await;
    let audits = seccomp_audits(&mut audit_rx);
    log.record(format_args!(
        "start: {started:?}\nstatus: {}\naudits: {audits:?}\nevents: {:#?}",
        sandbox.seccomp_status(),
        events.all()
    ));

    assert!(
        started.is_ok(),
        "a filter that installs starts the sandbox: {started:?}"
    );
    assert_eq!(sandbox.seccomp_status(), &SeccompStatus::Filtered);
    let enabled = events.containing(ENABLED);
    assert_eq!(enabled.len(), 1, "{enabled:#?}");
    assert_eq!(enabled[0].0, Level::INFO, "{enabled:#?}");
    assert_eq!(events.containing(UNFILTERED), vec![]);
    assert_eq!(audits, vec![("filtered".to_string(), None)]);
}

/// The launch gate. A launch from the thread `start` installed the filter on
/// passes: `fork` copies that thread's filter. A launch from another thread,
/// with no `start` (what `sbx-helper` does), or after a refused `start` is
/// refused before anything is created, unless running unfiltered was
/// allowed, which passes with the state saying so.
#[tokio::test]
async fn a_launch_needs_the_filter_in_force_on_its_own_thread() {
    let mut log = TestLog::new("a_launch_needs_the_filter_in_force_on_its_own_thread");
    let events = Events::default();
    let _capture = events.capture();

    // Installed on this thread.
    let (mut sandbox, mut audit_rx) = requesting_seccomp(no_namespaces(), Ok(()));
    sandbox.start().await.expect("a filter that installs starts the sandbox");
    let gate = sandbox.require_seccomp_for_exec();
    log.record(format_args!("same thread: {gate:?}"));
    assert!(gate.is_ok(), "installed on the launching thread: {gate:?}");
    assert_eq!(sandbox.seccomp_status(), &SeccompStatus::Filtered);

    // Installed on another thread: the launch would not inherit it.
    let other = std::thread::spawn(nix::unistd::gettid).join().expect("thread");
    sandbox.seccomp_installed_on = Some(other);
    let gate = sandbox.require_seccomp_for_exec();
    log.record(format_args!("other thread: {gate:?}"));
    match gate {
        Err(Error::Seccomp(message)) => assert!(message.contains("thread"), "{message}"),
        other => panic!("a filter on another thread must refuse the launch, got {other:?}"),
    }
    assert_eq!(sandbox.seccomp_status().as_str(), "refused");
    assert_eq!(
        seccomp_audits(&mut audit_rx)
            .into_iter()
            .map(|(state, _)| state)
            .collect::<Vec<_>>(),
        vec!["filtered", "refused"]
    );

    // Never installed: requested, then launched without `start`.
    let (mut sandbox, mut audit_rx) = requesting_seccomp(no_namespaces(), Ok(()));
    let gate = sandbox.require_seccomp_for_exec();
    log.record(format_args!("no start: {gate:?}"));
    match gate {
        Err(Error::Seccomp(message)) => {
            assert!(message.contains("nothing installed it"), "{message}")
        }
        other => panic!("a filter nothing installed must refuse the launch, got {other:?}"),
    }
    assert_eq!(sandbox.seccomp_status().as_str(), "refused");
    assert_eq!(seccomp_audits(&mut audit_rx).len(), 1);
    // A refusal stays one: trying again refuses again.
    assert!(matches!(
        sandbox.require_seccomp_for_exec(),
        Err(Error::Seccomp(_))
    ));

    // Never installed, but running unfiltered was allowed.
    let (sandbox, mut audit_rx) = requesting_seccomp(no_namespaces(), Ok(()));
    let mut sandbox = sandbox.allowing_unfiltered_seccomp();
    let gate = sandbox.require_seccomp_for_exec();
    log.record(format_args!(
        "no start, unfiltered allowed: {gate:?}\nevents: {:#?}",
        events.all()
    ));
    assert!(gate.is_ok(), "allowed: {gate:?}");
    assert_eq!(sandbox.seccomp_status().as_str(), "unfiltered");
    assert_eq!(
        seccomp_audits(&mut audit_rx)
            .into_iter()
            .map(|(state, _)| state)
            .collect::<Vec<_>>(),
        vec!["unfiltered"]
    );
    assert_eq!(events.containing(UNFILTERED).len(), 1);
    assert_eq!(
        events.containing(ENABLED).len(),
        1,
        "only the first sandbox's"
    );

    // No filter requested: nothing to require.
    let mut sandbox = Sandbox::with_namespace_config(no_namespaces());
    assert!(sandbox.require_seccomp_for_exec().is_ok());
    assert_eq!(sandbox.seccomp_status(), &SeccompStatus::NotRequested);
}

/// End to end through a real launch: a sandbox allowed to run unfiltered
/// runs its workload, warns that it does, and says so in its status and its
/// audit; without the permission the same launch is refused before the
/// workload runs.
#[tokio::test]
#[serial_test::file_serial]
async fn an_unfiltered_launch_runs_the_workload_only_when_allowed() {
    let _user_env = ScratchUserEnv::new();
    let mut log = TestLog::new("an_unfiltered_launch_runs_the_workload_only_when_allowed");
    let events = Events::default();
    let _capture = events.capture();
    let out_dir = tempfile::Builder::new()
        .prefix("seccomp-")
        .tempdir_in(fixture_base())
        .expect("report dir");
    let out = out_dir.path().to_string_lossy().to_string();

    let launch = |allow_unfiltered: bool, marker: &str| {
        let (audit_tx, audit_rx) = mpsc::unbounded_channel();
        let mut sandbox = Sandbox::with_namespace_config(NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: true,
            time_ns: false,
            uid_map: None,
            gid_map: None,
        })
        .with_process_config(ProcessConfig {
            command: vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                format!("echo ran > '{out}/{marker}'"),
            ],
            ..ProcessConfig::default()
        })
        .with_filesystem(sandbox_fs::FilesystemConfig {
            // The one path the workload may write: where it leaves its marker.
            bind_mounts: vec![(out.clone(), out.clone())],
            ..no_mounts()
        })
        .with_seccomp(SeccompConfig {
            audit_tx: Some(audit_tx),
            ..SeccompConfig::default()
        });
        if allow_unfiltered {
            sandbox = sandbox.allowing_unfiltered_seccomp();
        }
        (sandbox, audit_rx)
    };

    let (mut refused, mut refused_audit) = launch(false, "refused");
    let refusal = refused.exec_process().await;
    let (mut allowed, mut allowed_audit) = launch(true, "allowed");
    let run = allowed.exec_process().await;
    log.record(format_args!(
        "refused: {refusal:?} ({})\nallowed: {run:?} ({})\nevents: {:#?}",
        refused.seccomp_status(),
        allowed.seccomp_status(),
        events.all()
    ));

    assert!(
        matches!(refusal, Err(Error::Seccomp(_))),
        "a launch without its filter must be refused: {refusal:?}"
    );
    assert!(
        !out_dir.path().join("refused").exists(),
        "the refused workload ran"
    );
    assert_eq!(seccomp_audits(&mut refused_audit).len(), 1);

    assert!(run.is_ok(), "the allowed unfiltered launch failed: {run:?}");
    assert_eq!(
        std::fs::read_to_string(out_dir.path().join("allowed")).ok().as_deref(),
        Some("ran\n"),
        "the allowed unfiltered workload did not run"
    );
    assert_eq!(allowed.seccomp_status().as_str(), "unfiltered");
    let audits = seccomp_audits(&mut allowed_audit);
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0].0, "unfiltered");
    let warnings = events.containing(UNFILTERED);
    assert_eq!(warnings.len(), 1, "{warnings:#?}");
    assert_eq!(warnings[0].0, Level::WARN);
    assert_eq!(events.containing(ENABLED), vec![]);
}

/// The names and reasons the logs and the audit entries carry.
#[test]
fn seccomp_status_names_its_state_and_reason() {
    let unfiltered = SeccompStatus::Unfiltered {
        reason: NO_NOTIFY.to_string(),
    };
    assert_eq!(unfiltered.as_str(), "unfiltered");
    assert_eq!(unfiltered.reason(), Some(NO_NOTIFY));
    assert_eq!(unfiltered.to_string(), format!("unfiltered: {NO_NOTIFY}"));
    let refused = SeccompStatus::Refused {
        reason: NO_NOTIFY.to_string(),
    };
    assert_eq!(refused.to_string(), format!("refused: {NO_NOTIFY}"));
    for (status, name) in [
        (SeccompStatus::NotRequested, "not-requested"),
        (SeccompStatus::Requested, "requested"),
        (SeccompStatus::Filtered, "filtered"),
    ] {
        assert_eq!(status.reason(), None);
        assert_eq!(status.to_string(), name);
    }
}
