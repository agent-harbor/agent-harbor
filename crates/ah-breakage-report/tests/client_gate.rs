// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Nothing is sent without consent (`specs/Breakage-Ingestion-API.md`
//! § Configuration keys, § Client), milestone BI5.
//!
//! Events always enter the outbox (so `preview` works), and the consent gate
//! decides whether anything leaves the host. Each case below is driven through
//! the real client runtime (`ConsentGate`, `Outbox`, `Sender` with its real
//! `reqwest` transport) against a loopback fixture server, and the fixture's
//! request count must stay 0; a positive control with the same setup and the
//! gate open proves the count would move.
//!
//! The administrator's force-off and the repository-scope cases read their
//! layers through the real `config-core` loader from real files, so the gate
//! is tested on the input it gets in production.
//!
//! # Mocks
//!
//! The loopback fixture server standing in for the ingest service, which this
//! crate may not depend on; it applies the real `validate_report_at`. The
//! justification and what it implements are in `tests/client_common/mod.rs`;
//! the real-service leg is `test_bi7_client_runtime_against_real_service_pg`
//! (BI7). Time is a manual timer and randomness a seeded generator, as spec
//! § Tests and fixtures prescribes.

mod client_common;
mod common;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::{Arc, Mutex};

use ah_breakage_report::RecordOutcome;
use ah_breakage_report::client::{
    ConsentGate, ConsentReceipt, DISABLE_ENV, DO_NOT_TRACK_ENV, GateMode, HttpTransport,
    InstallationRecord, InstallationStore, InstallationToken, KillSwitches, OffReason, Outbox,
    OutboxRecord, Sender,
};
use ah_config_types::breakage_reports::{BreakageReportsConfig, BreakageReportsLayer};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use client_common::{
    Fixture, ManualTimer, SeededRandom, event, fake_token, hour, reporting_client,
};
use common::TestLog;

/// Reports closed per case.
const REPORTS: usize = 3;

/// An outbox holding [`REPORTS`] closed reports of the hour 14:00.
fn outbox_with_reports(timer: &Arc<ManualTimer>) -> Mutex<Outbox> {
    timer.set(hour("2026-10-23T14:00:00Z") + 600);
    let mut outbox = Outbox::new(reporting_client(), Arc::clone(timer) as _);
    let all = ah_breakage_report::client::SubsystemFilter::All;
    for index in 0..REPORTS {
        assert_eq!(
            outbox.record(&event(index), &all),
            OutboxRecord::Recorded(RecordOutcome::NewKey),
            "events are accepted into the outbox whatever the gate says"
        );
    }
    timer.set(hour("2026-10-23T15:00:00Z") + 30);
    assert_eq!(outbox.close_elapsed(), REPORTS);
    Mutex::new(outbox)
}

/// A store holding an installation file with a consent receipt (current, or
/// for `version`).
fn store_with_consent(version: Option<u32>) -> (tempfile::TempDir, InstallationStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = InstallationStore::new(dir.path().join("breakage-reports"));
    let consent = match version {
        None => ConsentReceipt::now(hour("2026-10-23T14:00:00Z")).expect("in range"),
        Some(version) => ConsentReceipt::for_version(version, "2026-10-01"),
    };
    store
        .save(&InstallationRecord {
            token: InstallationToken::parse(&fake_token(7)).expect("a valid token"),
            consent,
            stopped: None,
        })
        .expect("save");
    (dir, store)
}

fn user_layer(section: BreakageReportsConfig) -> BreakageReportsLayer {
    BreakageReportsLayer {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        section,
    }
}

fn enabled_at(endpoint: &str) -> BreakageReportsConfig {
    BreakageReportsConfig {
        enabled: Some(true),
        endpoint: Some(endpoint.to_string()),
        ..Default::default()
    }
}

fn kill_switches(name: &'static str, value: &'static str) -> KillSwitches {
    KillSwitches::from_lookup(move |key| (key == name).then(|| OsString::from(value)))
}

/// Drain a fresh outbox under `gate` with `store`; returns the mode and how
/// many requests the sender says it made.
async fn drain_case(
    timer: &Arc<ManualTimer>,
    store: InstallationStore,
    gate: &ConsentGate,
) -> (GateMode, usize, Mutex<Outbox>) {
    let outbox = outbox_with_reports(timer);
    let mut sender = Sender::new(
        HttpTransport::new().expect("client"),
        store,
        Arc::clone(timer) as _,
        Box::new(SeededRandom::new(5)),
    );
    let decision = sender.decide(gate);
    let summary = sender.drain(&outbox, &decision).await;
    (decision.mode(), summary.requests, outbox)
}

/// Load `[breakage-reports]` layers with the real loader, as BI5b's daemon
/// will: one `BreakageReportsLayer` per resolved layer, with its tier.
fn real_layers(
    system: Option<&str>,
    user: &str,
    repo: &str,
) -> (
    tempfile::TempDir,
    Vec<BreakageReportsLayer>,
    BTreeSet<String>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let system_path = dir.path().join("system.toml");
    if let Some(system) = system {
        std::fs::write(&system_path, system).expect("system");
    }
    std::fs::write(dir.path().join("user.toml"), user).expect("user");
    std::fs::write(dir.path().join("repo.toml"), repo).expect("repo");
    let paths = config_core::paths::Paths {
        system: system_path,
        user: dir.path().join("user.toml"),
        repo: Some(dir.path().join("repo.toml")),
        repo_user: None,
        cli_config: None,
    };
    let resolved = config_core::load_all_with_policy(
        &paths,
        None,
        &[],
        config_core::FileLayerPolicy::RejectInvalid,
    )
    .expect("loads");
    let layers = resolved
        .layers
        .iter()
        .filter_map(|layer| {
            BreakageReportsLayer::from_layer_document(
                ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                &layer.json,
            )
            .expect("parses")
        })
        .collect();
    (dir, layers, resolved.provenance.enforced.clone())
}

#[tokio::test]
async fn test_bi5_nothing_is_sent_without_consent() {
    let mut log = TestLog::create("test_bi5_nothing_is_sent_without_consent");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let fixture = Fixture::start(Arc::clone(&timer)).await;
    let endpoint = fixture.endpoint();
    let no_pins = BTreeSet::new();

    // One case per condition. Every case but "no consent receipt" has an
    // installation file with a receipt (current unless `receipt` names an
    // older version), so only the named condition differs.
    struct Case {
        name: &'static str,
        reason: OffReason,
        gate: ConsentGate,
        receipt: Option<u32>,
        with_file: bool,
    }
    let opted_in =
        |kill: KillSwitches| ConsentGate::new(&[user_layer(enabled_at(&endpoint))], &no_pins, kill);
    let cases = vec![
        Case {
            name: "enabled = false",
            reason: OffReason::NotEnabled,
            gate: ConsentGate::new(
                &[user_layer(BreakageReportsConfig {
                    enabled: Some(false),
                    endpoint: Some(endpoint.clone()),
                    ..Default::default()
                })],
                &no_pins,
                KillSwitches::NONE,
            ),
            receipt: None,
            with_file: true,
        },
        Case {
            name: "enabled = true, no consent receipt",
            reason: OffReason::NoConsent,
            gate: opted_in(KillSwitches::NONE),
            receipt: None,
            with_file: false,
        },
        Case {
            name: "enabled = true, receipt for an earlier consent text",
            reason: OffReason::ConsentOutdated,
            gate: opted_in(KillSwitches::NONE),
            receipt: Some(0),
            with_file: true,
        },
        Case {
            name: "AH_DISABLE_BREAKAGE_REPORTS set",
            reason: OffReason::KillSwitch,
            gate: opted_in(kill_switches(DISABLE_ENV, "1")),
            receipt: None,
            with_file: true,
        },
        Case {
            name: "DO_NOT_TRACK=1",
            reason: OffReason::DoNotTrack,
            gate: opted_in(kill_switches(DO_NOT_TRACK_ENV, "1")),
            receipt: None,
            with_file: true,
        },
    ];
    for Case {
        name,
        reason,
        gate,
        receipt,
        with_file,
    } in &cases
    {
        let (_dir, store) = if *with_file {
            store_with_consent(*receipt)
        } else {
            let dir = tempfile::tempdir().expect("tempdir");
            let store = InstallationStore::new(dir.path().join("breakage-reports"));
            (dir, store)
        };
        let log_path = store.log().path();
        let (mode, requests, outbox) = drain_case(&timer, store, gate).await;
        log.line(format!("{name}: {mode:?}, {requests} request(s)"));
        assert_eq!(
            mode,
            GateMode::Off(*reason),
            "{name}; see {}",
            log.location()
        );
        assert_eq!(requests, 0, "{name}");
        assert_eq!(
            outbox.lock().expect("outbox").unsent_len(),
            REPORTS,
            "{name}: the reports stay queued for preview"
        );
        assert!(!log_path.exists(), "{name}: off logs nothing");
    }

    // Dry-run: built, aggregated and logged, never sent.
    let (_dir, store) = store_with_consent(None);
    let log_file = store.log();
    let gate = ConsentGate::new(
        &[user_layer(BreakageReportsConfig {
            dry_run: Some(true),
            ..enabled_at(&endpoint)
        })],
        &no_pins,
        KillSwitches::NONE,
    );
    let (mode, requests, _) = drain_case(&timer, store, &gate).await;
    assert_eq!(mode, GateMode::DryRun);
    assert_eq!(requests, 0);
    let lines = log_file.read_lines().expect("read the log");
    assert_eq!(lines.len(), REPORTS);
    assert!(lines.iter().all(|line| line.contains("\"outcome\":\"dry_run\"")));

    // The administrator's force-off, through the real loader: the system
    // pins `enabled = false`, the user's `true` and the consent receipt do
    // not matter.
    let (_cfg, layers, pins) = real_layers(
        Some("enforced = [\"breakage-reports.enabled\"]\n[breakage-reports]\nenabled = false\n"),
        &format!("[breakage-reports]\nenabled = true\nendpoint = \"{endpoint}\"\n"),
        "",
    );
    let (_dir, store) = store_with_consent(None);
    let (mode, requests, _) = drain_case(
        &timer,
        store,
        &ConsentGate::new(&layers, &pins, KillSwitches::NONE),
    )
    .await;
    assert_eq!(mode, GateMode::Off(OffReason::EnforcedOff));
    assert_eq!(requests, 0);

    // A repository scope cannot enable reporting, through the real loader.
    let (_cfg, layers, pins) = real_layers(
        None,
        "",
        &format!("[breakage-reports]\nenabled = true\nendpoint = \"{endpoint}\"\n"),
    );
    let (_dir, store) = store_with_consent(None);
    let gate = ConsentGate::new(&layers, &pins, KillSwitches::NONE);
    let (mode, requests, _) = drain_case(&timer, store, &gate).await;
    assert_eq!(mode, GateMode::Off(OffReason::NotEnabled));
    assert_eq!(requests, 0);
    assert!(
        gate.decide(None).endpoints().is_none(),
        "nor set the endpoint"
    );

    assert_eq!(
        fixture.requests().len(),
        0,
        "no case made a request; see {}",
        log.location()
    );

    // A repository scope cannot redirect: with the operator's own opt-in and
    // endpoint, a repository endpoint pointing elsewhere receives nothing.
    let redirect_target = Fixture::start(Arc::clone(&timer)).await;
    let (_cfg, layers, pins) = real_layers(
        None,
        &format!("[breakage-reports]\nenabled = true\nendpoint = \"{endpoint}\"\n"),
        &format!(
            "[breakage-reports]\nendpoint = \"{}\"\n",
            redirect_target.endpoint()
        ),
    );
    let (_dir, store) = store_with_consent(None);
    let (mode, requests, _) = drain_case(
        &timer,
        store,
        &ConsentGate::new(&layers, &pins, KillSwitches::NONE),
    )
    .await;
    // This is also the positive control: the same runtime, gate open, does send.
    assert_eq!(mode, GateMode::Send);
    assert_eq!(requests, REPORTS);
    assert_eq!(
        redirect_target.requests().len(),
        0,
        "the repository endpoint got nothing"
    );
    let sent = fixture.report_requests();
    assert_eq!(sent.len(), REPORTS, "the trusted endpoint got every report");
    assert!(sent.iter().all(|request| request.valid == Some(true)));
}
