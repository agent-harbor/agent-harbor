// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_connectivity::{
    ConnectivityErrorKind, PathEvent, PathEventKind, PathFixation, PathSelector, VecEventSink,
    init_test_logging,
};
use ah_domain_types::TransportMethod;
use ah_ssh_bridge::{MockOutcome, MockSshBridge, SshErrorKind, SshTarget};
use anyhow::Result;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;

fn scripted_bridge(pairs: Vec<(TransportMethod, Vec<MockOutcome>)>) -> MockSshBridge {
    MockSshBridge::new(pairs)
}

fn write_log(log: &Path, events: &[PathEvent], fixation: Option<&PathFixation>) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    writeln!(file, "events: {}", serde_json::to_string(events)?)?;
    if let Some(fix) = fixation {
        writeln!(file, "fixation: {}", serde_json::to_string(fix)?)?;
    }
    Ok(())
}

fn target() -> SshTarget {
    SshTarget {
        host: "follower".into(),
        port: 22,
    }
}

/// Verifies that `PathSelector::establish` selects the first available transport
/// method in preference order and emits a `Fixed` event upon success.
#[test]
fn fixes_path_in_preference_order() -> Result<()> {
    init_test_logging("ah-connectivity");
    let tmp = TempDir::new()?;
    let log = tmp.path().join("fixes_path.log");

    let bridge = scripted_bridge(vec![(
        TransportMethod::Direct,
        vec![MockOutcome::success(Duration::from_millis(8))],
    )]);
    let sink = VecEventSink::default();
    let methods = vec![
        TransportMethod::Direct,
        TransportMethod::Connect,
        TransportMethod::Relay,
    ];
    let mut selector = PathSelector::new(
        bridge,
        sink.clone(),
        target(),
        methods,
        Duration::from_millis(50),
    );

    let fixation = selector.establish()?;
    write_log(&log, &sink.events.lock().unwrap(), Some(&fixation))?;

    assert_eq!(fixation.method, TransportMethod::Direct);
    assert_eq!(fixation.rtt_ms, 8);
    let events = sink.events.lock().unwrap();
    assert!(events.iter().any(|e| e.kind == PathEventKind::Fixed));

    Ok(())
}

/// Verifies that `degrade_and_reroute` switches to a fallback transport method
/// when the current path degrades, emitting `Degraded` and `Restored` events.
#[test]
fn reroutes_on_degradation_and_emits_events() -> Result<()> {
    init_test_logging("ah-connectivity");
    let tmp = TempDir::new()?;
    let log = tmp.path().join("degrade.log");

    let bridge = scripted_bridge(vec![
        (
            TransportMethod::Direct,
            vec![MockOutcome::success(Duration::from_millis(12))],
        ),
        (
            TransportMethod::Connect,
            vec![MockOutcome::success(Duration::from_millis(25))],
        ),
    ]);
    let sink = VecEventSink::default();
    let mut selector = PathSelector::new(
        bridge,
        sink.clone(),
        target(),
        vec![TransportMethod::Direct, TransportMethod::Connect],
        Duration::from_millis(50),
    );

    selector.establish()?;
    let fixation = selector.degrade_and_reroute()?;
    write_log(&log, &sink.events.lock().unwrap(), Some(&fixation))?;

    assert_eq!(fixation.method, TransportMethod::Connect);
    let events = sink.events.lock().unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&PathEventKind::Degraded));
    assert!(kinds.contains(&PathEventKind::Restored));

    Ok(())
}

/// Verifies that a timeout failure during path establishment is surfaced as a
/// `ConnectivityErrorKind::Timeout` error with the correct transport method.
#[test]
fn surfaces_timeout_error() -> Result<()> {
    init_test_logging("ah-connectivity");
    let tmp = TempDir::new()?;
    let log = tmp.path().join("timeout.log");

    let bridge = scripted_bridge(vec![(
        TransportMethod::Direct,
        vec![MockOutcome::with_failures(
            Duration::from_millis(5),
            vec![SshErrorKind::Timeout],
        )],
    )]);
    let sink = VecEventSink::default();
    let mut selector = PathSelector::new(
        bridge,
        sink.clone(),
        target(),
        vec![TransportMethod::Direct],
        Duration::from_millis(10),
    );

    let err = selector.establish().expect_err("should timeout");
    write_log(&log, &sink.events.lock().unwrap(), None)?;
    assert_eq!(err.kind, ConnectivityErrorKind::Timeout);
    assert_eq!(err.method, Some(TransportMethod::Direct));

    Ok(())
}
