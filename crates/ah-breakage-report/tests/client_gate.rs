// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Nothing is sent without consent (`specs/Breakage-Ingestion-API.md`
//! § Configuration keys, § Client), milestone BI5.
//!
//! Events always enter the outbox (so `preview` works), and the consent gate
//! decides whether anything leaves the host. Each case of
//! `test_bi5_nothing_is_sent_without_consent` is driven through the real
//! client runtime (`ConsentGate`, `Outbox`, `Sender` with its real `reqwest`
//! transport) against a loopback fixture server, and the fixture's request
//! count must stay 0; a positive control with the same setup and the gate
//! open proves the count would move.
//!
//! The administrator's force-off and the repository-scope cases read their
//! layers through the real `config-core` loader from real files, so the gate
//! is tested on the input it gets in production.
//!
//! The gate's verdict itself is checked on `ConsentGate::decide`, which makes
//! no request: how `ah breakage-reports status` spells each reason reporting
//! is off, that only a `Send` decision sends, and the consent receipt's text
//! version as read back from the installation file. The last tests cover the
//! runtime pieces around the gate: the production timer reads the system
//! clock, and the daemon's `OutboxService` formats without its reports.
//!
//! # Mocks
//!
//! The loopback fixture server standing in for the ingest service, which this
//! crate may not depend on; it applies the real `validate_report_at`. The
//! justification and what it implements are in `tests/client_common/mod.rs`;
//! the real-service leg is `test_bi7_client_runtime_against_real_service_pg`
//! (BI7). Time is a manual timer and randomness a seeded generator, as spec
//! § Tests and fixtures prescribes; only the production timer's test reads
//! the system clock, and it never sleeps.

mod client_common;
mod common;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_breakage_report::RecordOutcome;
use ah_breakage_report::client::{
    CONSENT_TEXT_VERSION, ConsentGate, ConsentReceipt, DISABLE_ENV, DO_NOT_TRACK_ENV, GateMode,
    HttpTransport, InstallationRecord, InstallationStore, InstallationToken, KillSwitches,
    OffReason, Outbox, OutboxRecord, OutboxService, Sender, SystemTimer, Timer,
};
use ah_config_types::breakage_reports::{BreakageReportsConfig, BreakageReportsLayer};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use client_common::{
    Fixture, ManualTimer, SeededRandom, event, fake_token, hour, reporting_client,
};
use common::{TestLog, occurrences_of};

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

/// An invented trusted endpoint (spec § Tests and fixtures: `example.com`).
/// Deciding makes no request, so nothing needs to listen there.
const TRUSTED_ENDPOINT: &str = "https://ingest.example.com/api/v1/breakage-reports";

fn system_layer(section: BreakageReportsConfig) -> BreakageReportsLayer {
    BreakageReportsLayer {
        scope: ScopeRef::new("system", ConfigScopeTier::Configured),
        section,
    }
}

/// A gate over the user scope's `section` alone, with no pin and no kill
/// switch.
fn user_gate(section: BreakageReportsConfig) -> ConsentGate {
    ConsentGate::new(&[user_layer(section)], &BTreeSet::new(), KillSwitches::NONE)
}

/// The operator's own opt-in at [`TRUSTED_ENDPOINT`], with `kill` as this
/// process's switches.
fn opted_in_gate(kill: KillSwitches) -> ConsentGate {
    ConsentGate::new(
        &[user_layer(enabled_at(TRUSTED_ENDPOINT))],
        &BTreeSet::new(),
        kill,
    )
}

/// A receipt for the current consent text.
fn current_receipt() -> ConsentReceipt {
    ConsentReceipt::now(hour("2026-10-23T14:00:00Z")).expect("in range")
}

/// One reason reporting is off: its spelling, and a gate and a consent
/// receipt that reach it.
struct OffCase {
    reason: OffReason,
    spelling: &'static str,
    gate: ConsentGate,
    receipt: Option<ConsentReceipt>,
}

/// Every [`OffReason`], in the spec's order of precedence (§ Implementation,
/// BI5), each reached by changing one condition of the operator's opt-in
/// with a current receipt.
fn off_cases() -> Vec<OffCase> {
    let current = Some(current_receipt());
    let pinned = BTreeSet::from(["breakage-reports.enabled".to_string()]);
    let enforced_off = ConsentGate::new(
        &[
            system_layer(BreakageReportsConfig {
                enabled: Some(false),
                ..Default::default()
            }),
            user_layer(enabled_at(TRUSTED_ENDPOINT)),
        ],
        &pinned,
        KillSwitches::NONE,
    );
    let not_enabled = user_gate(BreakageReportsConfig {
        enabled: Some(false),
        ..enabled_at(TRUSTED_ENDPOINT)
    });
    let earlier_text = ConsentReceipt::for_version(CONSENT_TEXT_VERSION - 1, "2026-10-01");
    // No trusted endpoint, and no compiled-in default yet (spec
    // § Configuration keys).
    let no_endpoint = user_gate(BreakageReportsConfig {
        enabled: Some(true),
        ..Default::default()
    });
    // Plain `http://` to a host that is not loopback.
    let invalid_endpoint = user_gate(enabled_at(
        "http://ingest.example.com/api/v1/breakage-reports",
    ));
    [
        (
            OffReason::KillSwitch,
            "kill_switch",
            opted_in_gate(kill_switches(DISABLE_ENV, "1")),
            current.clone(),
        ),
        (
            OffReason::DoNotTrack,
            "do_not_track",
            opted_in_gate(kill_switches(DO_NOT_TRACK_ENV, "1")),
            current.clone(),
        ),
        (
            OffReason::EnforcedOff,
            "enforced_off",
            enforced_off,
            current.clone(),
        ),
        (
            OffReason::NotEnabled,
            "not_enabled",
            not_enabled,
            current.clone(),
        ),
        (
            OffReason::NoConsent,
            "no_consent",
            opted_in_gate(KillSwitches::NONE),
            None,
        ),
        (
            OffReason::ConsentOutdated,
            "consent_outdated",
            opted_in_gate(KillSwitches::NONE),
            Some(earlier_text),
        ),
        (
            OffReason::NoEndpoint,
            "no_endpoint",
            no_endpoint,
            current.clone(),
        ),
        (
            OffReason::InvalidEndpoint,
            "invalid_endpoint",
            invalid_endpoint,
            current,
        ),
    ]
    .into_iter()
    .map(|(reason, spelling, gate, receipt)| OffCase {
        reason,
        spelling,
        gate,
        receipt,
    })
    .collect()
}

/// `ah breakage-reports status --json` names why reporting is off with the
/// spellings the spec lists (§ Implementation, BI5: `kill_switch`,
/// `do_not_track`, `enforced_off`, `not_enabled`, `no_consent`,
/// `consent_outdated`, `no_endpoint`, `invalid_endpoint`; § Configuration
/// keys: "without a trusted `endpoint` the gate answers `no_endpoint`"). Each
/// condition, decided by the real gate, yields its own reason, spelled so by
/// `OffReason::as_str` and by its `Display`.
#[test]
fn test_bi5_off_reasons_use_the_documented_spellings() {
    let mut log = TestLog::create("test_bi5_off_reasons_use_the_documented_spellings");
    for OffCase {
        reason,
        spelling,
        gate,
        receipt,
    } in off_cases()
    {
        let mode = gate.decide(receipt.as_ref()).mode();
        log.line(format!("{spelling}: {mode:?}"));
        let GateMode::Off(decided) = mode else {
            panic!("{spelling}: the gate is not off; see {}", log.location());
        };
        assert_eq!(decided, reason, "{spelling}; see {}", log.location());
        log.line(format!(
            "{spelling}: spelled {}, displayed {decided}",
            decided.as_str()
        ));
        assert_eq!(decided.as_str(), spelling, "see {}", log.location());
        assert_eq!(
            decided.to_string(),
            spelling,
            "Display; see {}",
            log.location()
        );
    }
}

/// Only a decision of `GateMode::Send` says requests may be made
/// (`GateDecision::sends`, "Whether requests may be made"; the gate's module
/// documentation: "Only a decision of `GateMode::Send` lets the sender make a
/// request"; spec § Configuration keys). The operator's opt-in with a current
/// receipt and a usable endpoint sends; a dry run, with or without a receipt,
/// and every reason reporting is off do not.
#[test]
fn test_bi5_only_a_send_decision_sends() {
    let mut log = TestLog::create("test_bi5_only_a_send_decision_sends");
    let receipt = current_receipt();
    let open = opted_in_gate(KillSwitches::NONE).decide(Some(&receipt));
    log.line(format!("open: {:?}, sends {}", open.mode(), open.sends()));
    assert_eq!(open.mode(), GateMode::Send, "see {}", log.location());
    assert!(open.sends(), "the open gate sends; see {}", log.location());

    let dry_run = user_gate(BreakageReportsConfig {
        dry_run: Some(true),
        ..enabled_at(TRUSTED_ENDPOINT)
    });
    for consent in [Some(&receipt), None] {
        let decision = dry_run.decide(consent);
        log.line(format!(
            "dry run, receipt {}: {:?}, sends {}",
            consent.is_some(),
            decision.mode(),
            decision.sends()
        ));
        assert_eq!(decision.mode(), GateMode::DryRun, "see {}", log.location());
        assert!(
            !decision.sends(),
            "a dry run sends nothing; see {}",
            log.location()
        );
    }

    for OffCase {
        spelling,
        gate,
        receipt,
        ..
    } in off_cases()
    {
        let decision = gate.decide(receipt.as_ref());
        log.line(format!(
            "{spelling}: {:?}, sends {}",
            decision.mode(),
            decision.sends()
        ));
        assert!(
            matches!(decision.mode(), GateMode::Off(_)),
            "{spelling}; see {}",
            log.location()
        );
        assert!(
            !decision.sends(),
            "{spelling} sends nothing; see {}",
            log.location()
        );
    }
}

/// The consent receipt read back from the installation file reports the
/// consent text version it was given for, and its date (spec § Installation
/// credential: the receipt is "the consent text version and the date";
/// § `ah breakage-reports`: the text "carries a version, recorded in the
/// consent receipt, and a change of text requires consent again"), which
/// `status` shows. A receipt for any version but [`CONSENT_TEXT_VERSION`] is
/// not current and reads as `consent_outdated` (§ Implementation, BI5).
#[test]
fn test_bi5_consent_receipt_keeps_its_text_version() {
    let mut log = TestLog::create("test_bi5_consent_receipt_keeps_its_text_version");
    let gate = opted_in_gate(KillSwitches::NONE);
    for (version, date) in [
        (None, "2026-10-23"),
        (Some(CONSENT_TEXT_VERSION - 1), "2026-10-01"),
        (Some(CONSENT_TEXT_VERSION + 1), "2026-10-01"),
    ] {
        let (_dir, store) = store_with_consent(version);
        let record = store.load().expect("load").expect("the installation file");
        let receipt = &record.consent;
        let mode = gate.decide(Some(receipt)).mode();
        log.line(format!(
            "receipt for {version:?}: text version {} of {}, current {}, {mode:?}",
            receipt.text_version(),
            receipt.date(),
            receipt.is_current()
        ));
        let expected = version.unwrap_or(CONSENT_TEXT_VERSION);
        assert_eq!(receipt.text_version(), expected, "see {}", log.location());
        assert_eq!(receipt.date(), date, "see {}", log.location());
        let current = expected == CONSENT_TEXT_VERSION;
        assert_eq!(receipt.is_current(), current, "see {}", log.location());
        let outdated = GateMode::Off(OffReason::ConsentOutdated);
        assert_eq!(
            mode,
            if current { GateMode::Send } else { outdated },
            "see {}",
            log.location()
        );
    }
}

/// The runtime's production timer reads the system clock (`SystemTimer`,
/// "The system clock"; `Timer::now_unix`, "The current time, in seconds since
/// 1970-01-01T00:00:00Z"), so the hours the daemon's outbox stamps and the
/// sender's waits are real time. It is compared with the system time read
/// around it, allowing for a clock step between the reads; nothing sleeps.
#[test]
fn test_bi5_system_timer_reads_the_system_clock() {
    // A clock step between the reads that still passes.
    const TOLERANCE_SECONDS: i64 = 300;
    let mut log = TestLog::create("test_bi5_system_timer_reads_the_system_clock");
    let system_now = || {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the system clock reads after 1970");
        i64::try_from(elapsed.as_secs()).expect("the seconds fit an i64")
    };
    let before = system_now();
    let read = SystemTimer.now_unix();
    let after = system_now();
    log.line(format!(
        "system clock {before}..={after}, SystemTimer {read}"
    ));
    assert!(
        (before - TOLERANCE_SECONDS..=after + TOLERANCE_SECONDS).contains(&read),
        "SystemTimer read {read}, the system clock {before}..={after}; see {}",
        log.location()
    );
}

/// `OutboxService`'s `Debug` names the service and the state directory it
/// serves and leaves the rest out (it is non-exhaustive), so a log line that
/// formats the daemon's service does not dump the outbox: the queued reports
/// are what `ah breakage-reports preview` shows (spec § `ah breakage-reports`).
#[test]
fn test_bi5_outbox_service_debug_names_the_state_directory_not_the_reports() {
    let mut log =
        TestLog::create("test_bi5_outbox_service_debug_names_the_state_directory_not_the_reports");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let outbox = outbox_with_reports(&timer).into_inner().expect("outbox");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = InstallationStore::new(dir.path().join("breakage-reports"));
    let state_dir = format!("{:?}", store.dir());
    let service = OutboxService::new(
        outbox,
        store,
        Arc::new(|| user_gate(BreakageReportsConfig::default())),
    );
    let debug = format!("{service:?}");
    log.line(format!("Debug output: {} bytes", debug.len()));
    assert!(
        debug.contains("OutboxService"),
        "names the service; see {}",
        log.location()
    );
    assert!(
        debug.contains(&state_dir),
        "names the state directory; see {}",
        log.location()
    );

    // Markers of the queued reports: in what `preview` shows (the positive
    // control), not in the Debug output.
    let previewed =
        String::from_utf8(service.preview().reports.concat()).expect("the bodies are UTF-8");
    for (what, marker) in [
        ("a changed field's name", "used_total"),
        ("the surface", "anthropic.oauth_usage"),
        ("the window", "2026-10-23T14:00:00Z"),
    ] {
        let shown = occurrences_of(&previewed, marker);
        let formatted = occurrences_of(&debug, marker);
        log.line(format!(
            "{what}: {shown} in the preview, {formatted} in Debug"
        ));
        assert!(
            shown > 0,
            "the preview shows {what}; see {}",
            log.location()
        );
        assert_eq!(
            formatted,
            0,
            "Debug leaves out {what}; see {}",
            log.location()
        );
    }
}
