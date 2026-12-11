// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sender, the local log, the installation credential and opt-out
//! (`specs/Breakage-Ingestion-API.md` § Sending, § Local log, § Installation
//! credential, § Retention and deletion), milestone BI5.
//!
//! The real client runtime (its `reqwest` transport over a real loopback
//! socket, the real installation file and log in a temporary directory) is
//! driven through every status the spec says the client must handle. Time is
//! a manual timer whose sleeps advance it, so `Retry-After`, the backoff, the
//! 24-hour budget and the 2-second spacing are measured on the injected clock
//! without waiting.
//!
//! # Mocks
//!
//! The loopback fixture server standing in for the ingest service, which this
//! crate may not depend on (spec § Placement). It applies the real
//! `validate_report_at` to every body and scripts the statuses the real
//! service produces only under load, after 180 idle days or after a
//! revocation. Its justification and contents are in
//! `tests/client_common/mod.rs`; the real-service leg is
//! `test_bi7_client_runtime_against_real_service_pg` (BI7).
//!
//! For what that fixture cannot script, a second loopback server in this file
//! (`RawService`) answers each route from its own script of raw answers (any
//! status, body and `Retry-After` text): a refused registration, a refused
//! deletion, an answer body of a few KiB and a `Retry-After` that is not
//! delay-seconds. The real service sends such answers only under load, during
//! an incident, or through a misbehaving proxy in between. An unscripted
//! request gets the route's documented success (`202 accepted`, `201` with a
//! fresh synthetic token, `204`).

mod client_common;
mod common;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ah_breakage_report::client::{
    BACKOFF_INITIAL_SECONDS, BACKOFF_MAX_SECONDS, ConsentGate, ConsentReceipt, Endpoints,
    FLUSH_DELAY_MAX_SECONDS, GateDecision, GateMode, HttpTransport, InstallationRecord,
    InstallationStore, InstallationToken, KillSwitches, LOG_MAX_BYTES, LocalLog, LogOutcome,
    MIN_REQUEST_SPACING_SECONDS, NotDeletedReason, Outbox, OutboxRecord, RETRY_BUDGET_SECONDS,
    RandomSource, Sender, ServiceDeletion, StateError, StoppedReason, SubsystemFilter, Timer,
    backoff_delay, opt_out,
};
use ah_config_types::breakage_reports::{BreakageReportsConfig, BreakageReportsLayer};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use client_common::{
    Fixture, INSTALLATION_SELF_PATH, INSTALLATIONS_PATH, ManualTimer, REPORTS_PATH, Recorded,
    Scripted, SeededRandom, event, fake_token, hour, reporting_client,
};
use common::{TestLog, occurrences_of};

/// The token every test's installation file starts with.
const TOKEN_SEED: u64 = 7;

fn token() -> String {
    fake_token(TOKEN_SEED)
}

/// A state directory with an installation file holding [`token`] and a
/// current consent receipt.
fn new_store() -> (tempfile::TempDir, InstallationStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = InstallationStore::new(dir.path().join("breakage-reports"));
    store
        .save(&InstallationRecord {
            token: InstallationToken::parse(&token()).expect("a valid token"),
            consent: ConsentReceipt::now(hour("2026-10-23T14:00:00Z")).expect("in range"),
            stopped: None,
        })
        .expect("save");
    (dir, store)
}

/// A gate open for `endpoint` (the operator's own scope).
fn open_gate(endpoint: &str) -> ConsentGate {
    ConsentGate::new(
        &[BreakageReportsLayer {
            scope: ScopeRef::new("user", ConfigScopeTier::Configured),
            section: BreakageReportsConfig {
                enabled: Some(true),
                endpoint: Some(endpoint.to_string()),
                ..Default::default()
            },
        }],
        &BTreeSet::new(),
        KillSwitches::NONE,
    )
}

/// An outbox with `count` closed reports of the hour 14:00, the clock at
/// 15:00:30.
fn outbox_with(timer: &Arc<ManualTimer>, count: usize) -> Mutex<Outbox> {
    timer.set(hour("2026-10-23T14:00:00Z") + 600);
    let mut outbox = Outbox::new(reporting_client(), Arc::clone(timer) as _);
    for index in 0..count {
        outbox.record(&event(index), &SubsystemFilter::All);
    }
    timer.set(hour("2026-10-23T15:00:00Z") + 30);
    assert_eq!(outbox.close_elapsed(), count);
    Mutex::new(outbox)
}

fn make_sender(timer: &Arc<ManualTimer>, store: &InstallationStore, seed: u64) -> Sender {
    Sender::new(
        HttpTransport::new().expect("client"),
        store.clone(),
        Arc::clone(timer) as _,
        Box::new(SeededRandom::new(seed)),
    )
}

fn problem(status: u16, reason: &'static str, retry_after: Option<u64>) -> Scripted {
    Scripted::Problem {
        status,
        reason,
        retry_after,
    }
}

/// The `outcome` of every log line, in order.
fn outcomes(log: &LocalLog) -> Vec<String> {
    log.read_lines()
        .expect("read the log")
        .iter()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
            value["outcome"].as_str().expect("an outcome").to_string()
        })
        .collect()
}

/// The spec's spacing (§ Sending: "at least 2 seconds apart"), written here
/// rather than read from the library, so a change of the constant fails.
const SPEC_SPACING_SECONDS: i64 = 2;

/// Every request started at least the spacing after the previous one.
fn assert_spaced(requests: &[Recorded], log: &TestLog) {
    for pair in requests.windows(2) {
        assert!(
            pair[1].at - pair[0].at >= SPEC_SPACING_SECONDS,
            "requests {} s apart; see {}",
            pair[1].at - pair[0].at,
            log.location()
        );
    }
}

fn bearer(token: &str) -> Option<String> {
    Some(format!("Bearer {token}"))
}

#[tokio::test]
async fn test_bi5_sender_handles_each_status() {
    let mut log = TestLog::create("test_bi5_sender_handles_each_status");
    // The library's constants are the spec's numbers (§ Sending, § Local log).
    assert_eq!(MIN_REQUEST_SPACING_SECONDS as i64, SPEC_SPACING_SECONDS);
    assert_eq!(RETRY_BUDGET_SECONDS, 24 * 3600);
    assert_eq!(FLUSH_DELAY_MAX_SECONDS, 10 * 60);
    assert_eq!(LOG_MAX_BYTES, 1024 * 1024);
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let fixture = Fixture::start(Arc::clone(&timer)).await;
    let (_dir, store) = new_store();
    let outbox = outbox_with(&timer, 10);
    fixture.script([
        Scripted::Accepted("accepted"),                        // 0: report 1
        Scripted::Accepted("duplicate"),                       // 1: report 2
        problem(429, "rate_limited", Some(120)),               // 2: report 3 ...
        Scripted::Real,                                        // 3: ... after Retry-After
        problem(503, "ingest_paused", Some(300)),              // 4: report 4 ...
        Scripted::Real,                                        // 5: ... after Retry-After
        Scripted::Bare(500),                                   // 6: report 5 ...
        Scripted::Bare(502),                                   // 7: ... backoff, same bytes
        Scripted::Real,                                        // 8: ... delivered
        problem(422, "dynamic_segment", None),                 // 9: report 6 dropped
        problem(410, "schema_version_retired", None),          // 10: report 7 dropped
        problem(401, "installation_unknown", None),            // 11: report 8, re-register ...
        Scripted::Real,                                        // 12: ... resent with the new token
        problem(401, "installation_credential_invalid", None), // 13: report 9, stop
    ]);
    let mut sender = make_sender(&timer, &store, 11);
    let decision = sender.decide(&open_gate(&fixture.endpoint()));
    assert_eq!(decision.mode(), GateMode::Send);
    let summary = sender.drain(&outbox, &decision).await;
    log.line(format!("{summary:?}"));
    log.line(format!("sleeps: {:?}", timer.sleeps()));

    let reports = fixture.report_requests();
    assert_eq!(
        reports.len(),
        14,
        "one request per scripted answer; see {}",
        log.location()
    );
    assert!(
        reports.iter().all(|request| request.valid == Some(true)),
        "every body was validator-approved"
    );
    let all = fixture.requests();
    assert_spaced(&all, &log);

    // 429 and 503: Retry-After honoured on the injected clock.
    assert!(reports[3].at - reports[2].at >= 120);
    assert!(reports[5].at - reports[4].at >= 300);
    assert_eq!(reports[2].body, reports[3].body);
    // 5xx: the same bytes, after a 1-2 then a 2-4 minute backoff.
    assert_eq!(reports[6].body, reports[7].body);
    assert_eq!(reports[7].body, reports[8].body);
    let first_backoff = reports[7].at - reports[6].at;
    let second_backoff = reports[8].at - reports[7].at;
    assert!((60..=120).contains(&first_backoff), "{first_backoff}");
    assert!((120..=240).contains(&second_backoff), "{second_backoff}");
    // 422 and 410: dropped, never retried (the next request is another report).
    assert_ne!(reports[9].body, reports[10].body);
    assert_ne!(reports[10].body, reports[11].body);
    // 401 installation_unknown: one registration, then the same report with
    // the new token.
    let registrations: Vec<&Recorded> =
        all.iter().filter(|request| request.path == INSTALLATIONS_PATH).collect();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0].authorization, None,
        "registration is anonymous"
    );
    let issued = fixture.issued_tokens();
    assert_eq!(reports[11].authorization, bearer(&token()));
    assert_eq!(reports[12].authorization, bearer(&issued[0]));
    assert_eq!(reports[11].body, reports[12].body);
    // 401 installation_credential_invalid: stopped, recorded, one report left.
    assert_eq!(
        summary.stopped,
        Some(StoppedReason::InstallationCredentialInvalid)
    );
    assert_eq!(summary.delivered, 6);
    assert_eq!(summary.dropped, 3);
    assert_eq!(outbox.lock().expect("outbox").unsent_len(), 1);
    let record = store.load().expect("load").expect("present");
    assert_eq!(
        record.stopped,
        Some(StoppedReason::InstallationCredentialInvalid)
    );
    assert_eq!(
        record.token,
        InstallationToken::parse(&issued[0]).expect("valid"),
        "the re-registered token was stored"
    );
    assert_eq!(
        outcomes(&store.log()),
        [
            "accepted",
            "duplicate",
            "accepted",
            "accepted",
            "accepted",
            "dynamic_segment",
            "schema_version_retired",
            "accepted",
            "installation_credential_invalid",
        ]
    );
    // A stopped sender stays stopped, also for a new process.
    let mut restarted = make_sender(&timer, &store, 99);
    let again = restarted.drain(&outbox, &decision).await;
    assert_eq!(again.requests, 0);
    assert_eq!(
        again.stopped,
        Some(StoppedReason::InstallationCredentialInvalid)
    );
    assert_eq!(fixture.report_requests().len(), 14);

    // 403 installation_revoked stops sending as well.
    let (_dir, store) = new_store();
    let outbox = outbox_with(&timer, 2);
    fixture.script([problem(403, "installation_revoked", None)]);
    let before = fixture.report_requests().len();
    let summary = make_sender(&timer, &store, 12)
        .drain(&outbox, &decision_for(&store, &fixture))
        .await;
    assert_eq!(summary.stopped, Some(StoppedReason::InstallationRevoked));
    assert_eq!(fixture.report_requests().len() - before, 1);
    assert_eq!(outcomes(&store.log()), ["installation_revoked"]);
    assert_eq!(
        store.load().expect("load").expect("present").stopped,
        Some(StoppedReason::InstallationRevoked)
    );

    // installation_unknown twice: re-registered once, then stopped.
    let (_dir, store) = new_store();
    let outbox = outbox_with(&timer, 1);
    fixture.script([
        problem(401, "installation_unknown", None),
        problem(401, "installation_unknown", None),
    ]);
    let registrations_before = fixture.issued_tokens().len();
    let summary = make_sender(&timer, &store, 13)
        .drain(&outbox, &decision_for(&store, &fixture))
        .await;
    assert_eq!(summary.stopped, Some(StoppedReason::InstallationUnknown));
    assert_eq!(fixture.issued_tokens().len() - registrations_before, 1);

    // `Retry-After: 0` waits the shortest backoff, not the 2-second spacing,
    // so a misbehaving answer cannot turn one report into a hot loop.
    let (_dir, store) = new_store();
    let outbox = outbox_with(&timer, 1);
    fixture.script([problem(429, "rate_limited", Some(0)), Scripted::Real]);
    let before = fixture.report_requests().len();
    let summary = make_sender(&timer, &store, 15)
        .drain(&outbox, &decision_for(&store, &fixture))
        .await;
    assert_eq!(summary.delivered, 1);
    let pair = fixture.report_requests().split_off(before);
    assert_eq!(pair.len(), 2);
    assert!(
        pair[1].at - pair[0].at >= 60,
        "{} s",
        pair[1].at - pair[0].at
    );

    // 5xx for longer than the 24-hour budget: dropped as retry_exhausted.
    let (_dir, store) = new_store();
    let outbox = outbox_with(&timer, 1);
    fixture.script(std::iter::repeat_n(Scripted::Bare(503), 200));
    let start = timer.now_unix();
    let before = fixture.report_requests().len();
    let summary = make_sender(&timer, &store, 14)
        .drain(&outbox, &decision_for(&store, &fixture))
        .await;
    let tries = fixture.report_requests().len() - before;
    assert_eq!(summary.dropped, 1);
    assert_eq!(summary.stopped, None);
    assert_eq!(
        outcomes(&store.log()),
        [LogOutcome::RetryExhausted.as_str()]
    );
    assert!(tries > 1 && tries < 200, "{tries} tries");
    assert!(timer.now_unix() - start <= RETRY_BUDGET_SECONDS as i64 + 2);

    // The token is never in the log or the test's own output.
    let log_text = std::fs::read_to_string(store.log().path()).unwrap_or_default();
    log.line(format!("{:?}", store.load().expect("load")));
    let own = std::fs::read_to_string(log.location().split(" (").next().unwrap_or_default())
        .unwrap_or_default();
    for secret in [token(), fake_token(1000)] {
        assert_eq!(occurrences_of(&log_text, &secret), 0);
        assert_eq!(occurrences_of(&own, &secret), 0, "see {}", log.location());
    }
}

/// The open gate's verdict with the consent receipt in `store`.
fn decision_for(store: &InstallationStore, fixture: &Fixture) -> GateDecision {
    decision_for_endpoint(store, &fixture.endpoint())
}

/// The verdict of a gate open for `endpoint` with the consent receipt in
/// `store`.
fn decision_for_endpoint(store: &InstallationStore, endpoint: &str) -> GateDecision {
    let record = store.load().expect("load");
    open_gate(endpoint).decide(record.as_ref().map(|record| &record.consent))
}

#[tokio::test]
async fn test_bi5_preview_matches_sent_bytes_and_log() {
    let mut log = TestLog::create("test_bi5_preview_matches_sent_bytes_and_log");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z") + 600);
    let fixture = Fixture::start(Arc::clone(&timer)).await;
    let (_dir, store) = new_store();
    let gate = open_gate(&fixture.endpoint());

    // Events during 14:00-15:00, one of them often enough to round to 10.
    let record = |outbox: &mut Outbox| {
        for _ in 0..12 {
            outbox.record(&event(0), &SubsystemFilter::All);
        }
        outbox.record(&event(1), &SubsystemFilter::All);
        outbox.record(&event(2), &SubsystemFilter::All);
    };
    let mut first = Outbox::new(reporting_client(), Arc::clone(&timer) as _);
    record(&mut first);
    assert!(
        first.preview().is_empty(),
        "nothing is final before the hour ends"
    );

    // At the hour boundary the window closes and the preview is final.
    timer.set(hour("2026-10-23T15:00:00Z"));
    assert_eq!(first.close_elapsed(), 3);
    let preview = first.preview();
    assert_eq!(preview.len(), 3);
    let outbox = Mutex::new(first);
    timer.set(hour("2026-10-23T15:00:00Z") + 317);
    let mut sender = make_sender(&timer, &store, 21);
    let summary = sender.drain(&outbox, &sender.decide(&gate)).await;
    assert_eq!(summary.delivered, 3);
    let bodies: Vec<Vec<u8>> = fixture.report_requests().into_iter().map(|r| r.body).collect();
    assert_eq!(
        bodies, preview,
        "the fixture received exactly the preview's bytes"
    );
    assert!(
        preview
            .iter()
            .filter(|bytes| String::from_utf8_lossy(bytes).contains("\"occurrences\":10"))
            .count()
            == 1,
        "the count was rounded down to a power of ten"
    );

    // The local log holds the same bytes, with the outcome and the time.
    let lines = store.log().read_lines().expect("read the log");
    assert_eq!(lines.len(), 3);
    for (line, bytes) in lines.iter().zip(&preview) {
        let report = String::from_utf8(bytes.clone()).expect("UTF-8");
        assert!(
            line.starts_with("{\"time\":\"2026-10-23T15:05:")
                && line.contains("\"outcome\":\"accepted\"")
                && line.ends_with(&format!(",\"report\":{report}}}")),
            "see {}",
            log.location()
        );
        log.line(line);
    }
    assert_eq!(
        occurrences_of(&lines.join("\n"), &token()),
        0,
        "no token in the log"
    );

    // A full cycle sends after the hour plus a 0-10 minute delay, and the
    // bytes equal the preview of a twin outbox fed the same events at the
    // same times (the aggregation is deterministic).
    timer.set(hour("2026-10-23T15:00:00Z") + 1200);
    let mut original = Outbox::new(reporting_client(), Arc::clone(&timer) as _);
    let mut twin = Outbox::new(reporting_client(), Arc::clone(&timer) as _);
    record(&mut original);
    record(&mut twin);
    let outbox = Mutex::new(original);
    let before = fixture.report_requests().len();
    let summary = sender.run_cycle(&outbox, &gate).await;
    assert_eq!(summary.delivered, 3);
    timer.set(hour("2026-10-23T16:00:00Z"));
    twin.close_elapsed();
    let sent = fixture.report_requests().split_off(before);
    let boundary = hour("2026-10-23T16:00:00Z");
    assert!(
        sent[0].at >= boundary && sent[0].at <= boundary + FLUSH_DELAY_MAX_SECONDS as i64,
        "the first request at +{} s",
        sent[0].at - boundary
    );
    assert_eq!(
        sent.into_iter().map(|r| r.body).collect::<Vec<_>>(),
        twin.preview()
    );

    // The log rotates at 1 MiB, once.
    let rotating = LocalLog::new(store.dir().join("rotation"));
    let line_bytes = preview[0].len() as u64 + 70;
    let appends = (2 * LOG_MAX_BYTES / line_bytes) + 50;
    for index in 0..appends {
        rotating
            .append(
                timer.now_unix() + index as i64,
                &LogOutcome::Accepted,
                &preview[0],
            )
            .expect("append");
    }
    let current = std::fs::metadata(rotating.path()).expect("current").len();
    let rotated = std::fs::metadata(rotating.rotated_path()).expect("rotated").len();
    log.line(format!("current {current} bytes, rotated {rotated} bytes"));
    assert!(current <= LOG_MAX_BYTES && rotated <= LOG_MAX_BYTES);
    assert!(
        rotated > LOG_MAX_BYTES - 2 * line_bytes,
        "the rotated file was full"
    );
    let names: Vec<String> = std::fs::read_dir(store.dir().join("rotation"))
        .expect("read dir")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "only log.jsonl and log.jsonl.1: {names:?}");
    // A body that is not one JSON value is refused, not written.
    assert!(
        rotating
            .append(timer.now_unix(), &LogOutcome::Accepted, b"{\"a\":\n1}")
            .is_err()
    );
}

#[tokio::test]
async fn test_bi5_installation_credential_is_private() {
    let mut log = TestLog::create("test_bi5_installation_credential_is_private");
    let (_dir, store) = new_store();
    let record = store.load().expect("load").expect("present");
    log.line(format!("{record:?}"));
    assert_eq!(
        occurrences_of(&format!("{record:?}"), &token()),
        0,
        "Debug is redacted"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &std::path::Path| {
            std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
        };
        assert_eq!(mode(&store.installation_path()), 0o600);
        assert_eq!(mode(store.dir()), 0o700);
        // A widened file is narrowed back on the next read.
        std::fs::set_permissions(
            store.installation_path(),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        store.load().expect("load");
        assert_eq!(mode(&store.installation_path()), 0o600);
        // A widened state directory is narrowed back on the next write.
        std::fs::set_permissions(store.dir(), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        store.save(&record).expect("save");
        assert_eq!(mode(store.dir()), 0o700);
        assert_eq!(mode(&store.installation_path()), 0o600);
    }
    // A damaged file is reported without its contents.
    std::fs::write(
        store.installation_path(),
        format!("{{\"token\":\"{}x\"", token()),
    )
    .expect("damage");
    let error = store.load().expect_err("malformed");
    assert_eq!(occurrences_of(&error.to_string(), &token()), 0);
    assert!(
        store.dir().read_dir().expect("dir").all(|entry| !entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .contains(".tmp-"))
    );
}

#[tokio::test]
async fn test_bi5_opt_out_deletes_locally_and_works_offline() {
    let _log = TestLog::create("test_bi5_opt_out_deletes_locally_and_works_offline");
    let timer = ManualTimer::at(hour("2026-10-23T15:00:00Z"));
    let mut fixture = Fixture::start(Arc::clone(&timer)).await;
    let endpoints = Endpoints::parse(&fixture.endpoint()).expect("loopback endpoint");
    let transport = HttpTransport::new().expect("client");

    // Online: the service deletes the installation, the file and log go.
    let (_dir, store) = new_store();
    store
        .log()
        .append(timer.now_unix(), &LogOutcome::Accepted, b"{\"k\":1}")
        .expect("append");
    let report = opt_out(&store, &transport, Some(&endpoints), false).await.expect("opt out");
    assert!(report.credential_removed && report.log_removed);
    assert_eq!(report.service, ServiceDeletion::Deleted);
    let deletes: Vec<Recorded> = fixture
        .requests()
        .into_iter()
        .filter(|request| request.path == INSTALLATION_SELF_PATH)
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(deletes[0].method, "DELETE");
    assert_eq!(deletes[0].authorization, bearer(&token()));
    assert!(!store.installation_path().exists());
    assert!(!store.log().path().exists());

    // Offline: the local credential is still deleted, the service row is not
    // (left to the 180-day idle rule), and --keep-log keeps the log.
    fixture.stop();
    tokio::task::yield_now().await;
    let (_dir, store) = new_store();
    store
        .log()
        .append(timer.now_unix(), &LogOutcome::Accepted, b"{\"k\":1}")
        .expect("append");
    let offline = Endpoints::parse(&unreachable_endpoint().await).expect("loopback endpoint");
    let report = opt_out(&store, &transport, Some(&offline), true).await.expect("opt out");
    assert!(report.credential_removed);
    assert!(!report.log_removed);
    assert_eq!(
        report.service,
        ServiceDeletion::NotDeleted(NotDeletedReason::Unreachable)
    );
    assert!(!store.installation_path().exists());
    assert!(store.log().path().exists());

    // Nothing to delete with: no request, and still no error.
    let report = opt_out(&store, &transport, Some(&offline), false).await.expect("opt out");
    assert!(!report.credential_removed);
    assert_eq!(
        report.service,
        ServiceDeletion::NotDeleted(NotDeletedReason::NoCredential)
    );

    // Opting out while a report is being retried ends the drain: no further
    // request, no log line, and the deleted installation file is not written
    // back by the sender.
    let base = ManualTimer::at(hour("2026-10-23T15:00:00Z"));
    let fixture = Fixture::start(Arc::clone(&base)).await;
    let (_dir, store) = new_store();
    let outbox = outbox_with(&base, 2);
    fixture.script(std::iter::repeat_n(Scripted::Bare(503), 5));
    let timer = Arc::new(OptOutDuringWait {
        inner: Arc::clone(&base),
        store: store.clone(),
        done: AtomicBool::new(false),
    });
    let mut sender = Sender::new(
        HttpTransport::new().expect("client"),
        store.clone(),
        Arc::clone(&timer) as _,
        Box::new(SeededRandom::new(31)),
    );
    let decision = decision_for(&store, &fixture);
    assert_eq!(decision.mode(), GateMode::Send);
    let summary = sender.drain(&outbox, &decision).await;
    assert!(
        timer.done.load(Ordering::SeqCst),
        "the opt-out ran mid-retry"
    );
    assert!(summary.withdrawn, "{summary:?}");
    assert_eq!(summary.requests, 1, "{summary:?}");
    assert_eq!(fixture.requests().len(), 1, "nothing after the opt-out");
    assert!(
        !store.installation_path().exists(),
        "the credential stays deleted"
    );
    assert!(!store.log().path().exists(), "the log stays deleted");
    assert_eq!(
        outbox.lock().expect("outbox").unsent_len(),
        1,
        "the drain ended"
    );
}

/// A manual timer that, during the first wait of a minute or more (a
/// backoff), deletes the installation file and the log as
/// `ah breakage-reports disable` does locally, so an opt-out lands while a
/// report is being retried.
struct OptOutDuringWait {
    inner: Arc<ManualTimer>,
    store: InstallationStore,
    done: AtomicBool,
}

impl Timer for OptOutDuringWait {
    fn now_unix(&self) -> i64 {
        self.inner.now_unix()
    }

    fn sleep(
        &self,
        seconds: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        if seconds >= 60 && !self.done.swap(true, Ordering::SeqCst) {
            self.store.delete().expect("delete the installation file");
            self.store.log().delete().expect("delete the log");
        }
        self.inner.sleep(seconds)
    }
}

/// An endpoint on a loopback port nothing listens on: bound, then released.
async fn unreachable_endpoint() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("address");
    drop(listener);
    format!("http://{addr}/api/v1/breakage-reports")
}

/// A [`RandomSource`] that always draws one end of its range.
struct EndOfRange {
    highest: bool,
}

impl RandomSource for EndOfRange {
    fn up_to(&mut self, max: u64) -> u64 {
        if self.highest { max } else { 0 }
    }
}

/// `backoff_delay` is "uniform in `[max(60, upper / 2), upper]` with
/// `upper = min(120 · 2^retry, 3600)` seconds" (its documentation and spec
/// § Implementation, BI5 `sender.rs`), the "exponential backoff from 1 minute
/// to 1 hour, with jitter" of spec § Sending: the lowest and the highest draw
/// of the random source reach exactly the two ends of that range for every
/// retry, and seeded draws stay inside it.
#[test]
fn test_bi5_backoff_delay_spans_the_documented_range() {
    let mut log = TestLog::create("test_bi5_backoff_delay_spans_the_documented_range");
    // The spec's numbers, written here so that a change of the constants fails.
    assert_eq!((BACKOFF_INITIAL_SECONDS, BACKOFF_MAX_SECONDS), (60, 3600));
    let mut seeded = SeededRandom::new(41);
    for retry in [0, 1, 2, 3, 4, 5, 6, 10, 16, 17, 31, 32, 63, 64, u32::MAX] {
        let upper = 2u64.saturating_pow(retry).saturating_mul(120).min(3600);
        let lower = (upper / 2).max(60);
        let lowest = backoff_delay(retry, &mut EndOfRange { highest: false });
        let highest = backoff_delay(retry, &mut EndOfRange { highest: true });
        log.line(format!(
            "retry {retry}: end draws {lowest} and {highest} s, range [{lower}, {upper}]"
        ));
        assert_eq!(
            (lowest.min(highest), lowest.max(highest)),
            (lower, upper),
            "retry {retry}: the two ends of the range; see {}",
            log.location()
        );
        for _ in 0..64 {
            let delay = backoff_delay(retry, &mut seeded);
            assert!(
                (lower..=upper).contains(&delay),
                "retry {retry}: {delay} s; see {}",
                log.location()
            );
        }
    }
}

/// `DrainSummary::requests` counts the "HTTP requests made (reports,
/// re-registrations)": a report answered `401 installation_unknown` is
/// re-registered once and resent (spec § Sending), three requests in all.
#[tokio::test]
async fn test_bi5_drain_counts_the_reregistration_request() {
    let mut log = TestLog::create("test_bi5_drain_counts_the_reregistration_request");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let fixture = Fixture::start(Arc::clone(&timer)).await;
    let (_dir, store) = new_store();
    let outbox = outbox_with(&timer, 1);
    fixture.script([problem(401, "installation_unknown", None), Scripted::Real]);
    let summary = make_sender(&timer, &store, 17)
        .drain(&outbox, &decision_for(&store, &fixture))
        .await;
    log.line(format!("{summary:?}"));
    let paths: Vec<String> = fixture.requests().into_iter().map(|request| request.path).collect();
    log.line(format!("{paths:?}"));
    assert_eq!(
        paths,
        [REPORTS_PATH, INSTALLATIONS_PATH, REPORTS_PATH],
        "the report, a registration, the same report again; see {}",
        log.location()
    );
    assert_eq!(summary.delivered, 1, "see {}", log.location());
    assert_eq!(
        summary.requests,
        3,
        "every request is counted, the registration too; see {}",
        log.location()
    );
}

/// spec § Sending: `401 installation_unknown` means "re-register once, if
/// consent is still valid, then resend", and § Implementation (BI5
/// `sender.rs`): "A transient failure of the re-registration (`429`, `5xx`,
/// no answer) is retried like the report". A registration refused with `429`
/// or `503` waits for its `Retry-After`, one refused with `500` or `502`
/// waits a backoff of 1 minute to 1 hour, and none of them stops the
/// installation: the report is resent, re-registered again and delivered with
/// the new token.
#[tokio::test]
async fn test_bi5_transient_registration_refusal_is_retried() {
    let mut log = TestLog::create("test_bi5_transient_registration_refusal_is_retried");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let service = RawService::start(Arc::clone(&timer)).await;
    for (refusal, retry_after) in [
        (
            RawAnswer::problem(429, "rate_limited").retry_after("900"),
            Some(900),
        ),
        (
            RawAnswer::problem(503, "ingest_paused").retry_after("900"),
            Some(900),
        ),
        (RawAnswer::bare(500), None),
        (RawAnswer::bare(502), None),
    ] {
        let status = refusal.status;
        let (_dir, store) = new_store();
        let outbox = outbox_with(&timer, 1);
        let before = service.requests().len();
        let issued_before = service.issued_tokens().len();
        // The report is unknown until a registration succeeds: the first
        // registration is refused, the second (unscripted) one is not.
        service.script(
            REPORTS_PATH,
            [
                RawAnswer::problem(401, "installation_unknown"),
                RawAnswer::problem(401, "installation_unknown"),
            ],
        );
        service.script(INSTALLATIONS_PATH, [refusal]);
        let summary = make_sender(&timer, &store, 23)
            .drain(&outbox, &decision_for_endpoint(&store, &service.endpoint()))
            .await;
        let made = service.requests().split_off(before);
        log.line(format!("registration refused with {status}: {summary:?}"));
        for request in &made {
            log.line(format!(
                "  {} {} at +{} s",
                request.method,
                request.path,
                request.at - made[0].at
            ));
        }
        assert_eq!(
            summary.stopped,
            None,
            "{status} is transient: sending goes on; see {}",
            log.location()
        );
        assert_eq!(
            summary.delivered,
            1,
            "{status}: the report was delivered; see {}",
            log.location()
        );
        let paths: Vec<&str> = made.iter().map(|request| request.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                REPORTS_PATH,
                INSTALLATIONS_PATH,
                REPORTS_PATH,
                INSTALLATIONS_PATH,
                REPORTS_PATH
            ],
            "{status}: report, refused registration, report, registration, report; see {}",
            log.location()
        );
        assert_eq!(summary.requests, made.len(), "see {}", log.location());
        assert!(made[1].authorization.is_none(), "registration is anonymous");
        let waited = made[2].at - made[1].at;
        match retry_after {
            Some(seconds) => assert!(
                waited >= seconds,
                "{status}: waited {waited} s for a Retry-After of {seconds} s; see {}",
                log.location()
            ),
            None => assert!(
                (60..=3600).contains(&waited),
                "{status}: a backoff of {waited} s; see {}",
                log.location()
            ),
        }
        // Sending goes on with the token of the registration that succeeded.
        let issued = service.issued_tokens().split_off(issued_before);
        assert_eq!(issued.len(), 1, "one registration succeeded");
        // Compared without printing: a failure must not echo a token.
        assert!(
            made[4].authorization == bearer(&issued[0]),
            "{status}: resent with the new token; see {}",
            log.location()
        );
        let record = store.load().expect("load").expect("present");
        assert_eq!(
            record.stopped,
            None,
            "{status}: no stop is recorded; see {}",
            log.location()
        );
        assert_eq!(
            record.token,
            InstallationToken::parse(&issued[0]).expect("a valid token")
        );
        assert_eq!(outcomes(&store.log()), ["accepted"]);
    }
}

/// spec § Implementation (BI5 `sender.rs`), on the re-registration after
/// `401 installation_unknown`: past the transient failures (`429`, `5xx`, no
/// answer), "another refusal stops as `installation_unknown`". A registration
/// refused with a status that is not transient (`400`, `404`, `422`), or
/// answered `201` without a well-formed token, stops sending at once: no
/// retry, the report logged as `installation_unknown`, the stop recorded in
/// the installation file so that a restart does not try again (spec
/// § Sending).
#[tokio::test]
async fn test_bi5_other_registration_refusal_stops_as_installation_unknown() {
    let mut log =
        TestLog::create("test_bi5_other_registration_refusal_stops_as_installation_unknown");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let service = RawService::start(Arc::clone(&timer)).await;
    for refusal in [
        RawAnswer::problem(400, "malformed_json"),
        RawAnswer::bare(404),
        RawAnswer::problem(422, "unknown_field"),
        RawAnswer::json(201, "{\"token\":\"not-a-token\"}".to_string()),
    ] {
        let status = refusal.status;
        let (_dir, store) = new_store();
        let outbox = outbox_with(&timer, 2);
        let before = service.requests().len();
        service.script(
            REPORTS_PATH,
            [RawAnswer::problem(401, "installation_unknown")],
        );
        service.script(INSTALLATIONS_PATH, [refusal]);
        let summary = make_sender(&timer, &store, 29)
            .drain(&outbox, &decision_for_endpoint(&store, &service.endpoint()))
            .await;
        log.line(format!("registration answered {status}: {summary:?}"));
        let paths: Vec<String> = service
            .requests()
            .split_off(before)
            .into_iter()
            .map(|request| request.path)
            .collect();
        assert_eq!(
            summary.stopped,
            Some(StoppedReason::InstallationUnknown),
            "{status}; see {}",
            log.location()
        );
        assert_eq!(
            paths,
            [REPORTS_PATH, INSTALLATIONS_PATH],
            "{status}: no request after the refusal; see {}",
            log.location()
        );
        assert_eq!(
            outbox.lock().expect("outbox").unsent_len(),
            1,
            "{status}: the second report stays queued"
        );
        assert_eq!(outcomes(&store.log()), ["installation_unknown"]);
        assert_eq!(
            store.load().expect("load").expect("present").stopped,
            Some(StoppedReason::InstallationUnknown),
            "{status}: the stop is recorded; see {}",
            log.location()
        );
    }
}

/// spec § Retention and deletion (opt-out deletes the installation locally,
/// then on the service, and when that fails `disable` "says that the
/// service-side row was not deleted") and § Endpoints (the `DELETE` route is
/// idempotent): the service-side row counts as deleted for a `2xx` and for
/// `401 installation_unknown` (already removed by the 180-day idle rule), and
/// as not deleted, with the status, for any other answer: a `401` with another
/// reason, a `403`, a `500`. The local credential and log are gone in every
/// case.
#[tokio::test]
async fn test_bi5_opt_out_reports_what_the_service_answered() {
    let mut log = TestLog::create("test_bi5_opt_out_reports_what_the_service_answered");
    let timer = ManualTimer::at(hour("2026-10-23T15:00:00Z"));
    let service = RawService::start(Arc::clone(&timer)).await;
    let endpoints = Endpoints::parse(&service.endpoint()).expect("loopback endpoint");
    let transport = HttpTransport::new().expect("client");
    for (answer, expected) in [
        (RawAnswer::bare(204), ServiceDeletion::Deleted),
        (
            RawAnswer::problem(401, "installation_unknown"),
            ServiceDeletion::Deleted,
        ),
        (
            RawAnswer::problem(401, "installation_credential_invalid"),
            ServiceDeletion::NotDeleted(NotDeletedReason::Refused(401)),
        ),
        (
            RawAnswer::problem(403, "installation_revoked"),
            ServiceDeletion::NotDeleted(NotDeletedReason::Refused(403)),
        ),
        (
            RawAnswer::bare(500),
            ServiceDeletion::NotDeleted(NotDeletedReason::Refused(500)),
        ),
    ] {
        let status = answer.status;
        let (_dir, store) = new_store();
        store
            .log()
            .append(timer.now_unix(), &LogOutcome::Accepted, b"{\"k\":1}")
            .expect("append");
        let before = service.requests().len();
        service.script(INSTALLATION_SELF_PATH, [answer]);
        let report = opt_out(&store, &transport, Some(&endpoints), false).await.expect("opt out");
        log.line(format!("DELETE answered {status}: {report:?}"));
        assert_eq!(
            report.service,
            expected,
            "answer {status}; see {}",
            log.location()
        );
        assert!(
            report.credential_removed && report.log_removed,
            "{status}: {report:?}"
        );
        assert!(
            !store.installation_path().exists(),
            "{status}: the credential is deleted"
        );
        assert!(!store.log().path().exists(), "{status}: the log is deleted");
        let made = service.requests().split_off(before);
        assert_eq!(
            made.len(),
            1,
            "{status}: one request; see {}",
            log.location()
        );
        assert_eq!(
            (made[0].method.as_str(), made[0].path.as_str()),
            ("DELETE", INSTALLATION_SELF_PATH)
        );
        // Compared without printing: a failure must not echo a token.
        assert!(
            made[0].authorization == bearer(&token()),
            "{status}: authenticated with the installation's token; see {}",
            log.location()
        );
    }
}

/// `DrainSummary::log_failures` counts the "Local log lines that could not be
/// written (the drain continues)"; spec § Local log has every report sent or
/// dropped logged. With a directory where `log.jsonl` should be, each of the
/// three lines fails and is counted once while every report is still sent;
/// with the log writable again, nothing is counted.
#[tokio::test]
async fn test_bi5_drain_counts_log_lines_it_could_not_write() {
    let mut log = TestLog::create("test_bi5_drain_counts_log_lines_it_could_not_write");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let fixture = Fixture::start(Arc::clone(&timer)).await;
    let (_dir, store) = new_store();
    std::fs::create_dir(store.log().path()).expect("a directory in the log's place");
    let outbox = outbox_with(&timer, 3);
    // Delivered, dropped with its reason (logged too), delivered.
    fixture.script([Scripted::Real, problem(422, "dynamic_segment", None)]);
    let summary = make_sender(&timer, &store, 19)
        .drain(&outbox, &decision_for(&store, &fixture))
        .await;
    log.line(format!("unwritable log: {summary:?}"));
    assert_eq!(
        fixture.report_requests().len(),
        3,
        "the drain went on; see {}",
        log.location()
    );
    assert_eq!(
        (summary.delivered, summary.dropped),
        (2, 1),
        "see {}",
        log.location()
    );
    assert_eq!(
        summary.log_failures,
        3,
        "one failure per line; see {}",
        log.location()
    );

    std::fs::remove_dir(store.log().path()).expect("remove the directory");
    let outbox = outbox_with(&timer, 1);
    let summary = make_sender(&timer, &store, 19)
        .drain(&outbox, &decision_for(&store, &fixture))
        .await;
    log.line(format!("writable log: {summary:?}"));
    assert_eq!(
        (summary.delivered, summary.log_failures),
        (1, 0),
        "see {}",
        log.location()
    );
    assert_eq!(outcomes(&store.log()), ["accepted"]);
}

/// The local log (spec § Local log) is only ever written as a regular file in
/// the state directory (`LocalLog`'s module documentation: created `0600` in
/// the `0700` state directory; `StateError::NotAFile`: "not a regular file (a
/// symlink, a directory)"): `append` refuses a directory or a symlink planted
/// at `log.jsonl` with `NotAFile`, and writes nothing through the symlink.
#[test]
fn test_bi5_local_log_append_refuses_a_non_regular_file() {
    let mut log = TestLog::create("test_bi5_local_log_append_refuses_a_non_regular_file");
    let dir = tempfile::tempdir().expect("tempdir");
    let local = LocalLog::new(dir.path().join("breakage-reports"));
    let now = hour("2026-10-23T15:00:00Z");
    // The control: a regular file takes the line (and the state directory is
    // created).
    local
        .append(now, &LogOutcome::Accepted, b"{\"k\":1}")
        .expect("append to a regular file");
    std::fs::remove_file(local.path()).expect("remove the log");

    std::fs::create_dir(local.path()).expect("a directory at the log path");
    let result = local.append(now, &LogOutcome::Accepted, b"{\"k\":2}");
    log.line(format!("directory: {result:?}"));
    assert!(
        matches!(result, Err(StateError::NotAFile)),
        "a directory is refused; see {}",
        log.location()
    );
    std::fs::remove_dir(local.path()).expect("remove the directory");

    #[cfg(unix)]
    {
        let target = dir.path().join("elsewhere.txt");
        std::fs::write(&target, b"untouched\n").expect("write the target");
        std::os::unix::fs::symlink(&target, local.path()).expect("plant a symlink");
        let result = local.append(now, &LogOutcome::Accepted, b"{\"k\":3}");
        log.line(format!("symlink: {result:?}"));
        assert!(
            matches!(result, Err(StateError::NotAFile)),
            "a symlink is refused; see {}",
            log.location()
        );
        assert_eq!(
            std::fs::read(target).expect("read the target"),
            b"untouched\n",
            "nothing was written through the symlink; see {}",
            log.location()
        );
    }
}

/// `ah breakage-reports log` prints every report sent or dropped (spec
/// § `ah breakage-reports`, § Local log), so `read_lines` reports a log it
/// cannot read as `StateError::Io` rather than as fewer lines: a `log.jsonl`
/// that is not UTF-8, a directory in the place of `log.jsonl.1`. Only an
/// absent file reads as no lines.
#[test]
fn test_bi5_local_log_read_reports_an_unreadable_log() {
    let mut log = TestLog::create("test_bi5_local_log_read_reports_an_unreadable_log");
    let dir = tempfile::tempdir().expect("tempdir");
    let local = LocalLog::new(dir.path().join("breakage-reports"));
    assert_eq!(
        local.read_lines().expect("no log yet"),
        Vec::<String>::new()
    );
    local
        .append(
            hour("2026-10-23T15:00:00Z"),
            &LogOutcome::Accepted,
            b"{\"k\":1}",
        )
        .expect("append");
    assert_eq!(local.read_lines().expect("one line").len(), 1);

    // A current log that is not UTF-8 (a damaged file).
    let mut bytes = std::fs::read(local.path()).expect("read the log");
    bytes.extend_from_slice(b"\xff\xfe\n");
    std::fs::write(local.path(), bytes).expect("damage the log");
    let result = local.read_lines();
    log.line(format!("not UTF-8: {:?}", result.as_ref().map(Vec::len)));
    assert!(
        matches!(result, Err(StateError::Io { .. })),
        "a damaged log is an error; see {}",
        log.location()
    );

    // A directory in the place of the rotated file.
    std::fs::remove_file(local.path()).expect("remove the damaged log");
    std::fs::create_dir(local.rotated_path()).expect("a directory at the rotated path");
    let result = local.read_lines();
    log.line(format!("directory: {:?}", result.as_ref().map(Vec::len)));
    assert!(
        matches!(result, Err(StateError::Io { .. })),
        "an unreadable rotated log is an error; see {}",
        log.location()
    );
}

/// `Outbox::open_keys`, which `ah breakage-reports preview` shows (spec
/// § Implementation, BI5b: "the open keys"), is the number of distinct
/// aggregation keys counted in the hour that has not ended: repeated events
/// share a key, a filtered-out subsystem adds none, the hour holds at most 32
/// (spec § Aggregation), and a closed hour leaves none.
#[test]
fn test_bi5_outbox_counts_the_open_hours_keys() {
    let mut log = TestLog::create("test_bi5_outbox_counts_the_open_hours_keys");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z") + 600);
    let mut outbox = Outbox::new(reporting_client(), Arc::clone(&timer) as _);
    assert_eq!(outbox.open_keys(), 0);
    for _ in 0..5 {
        outbox.record(&event(0), &SubsystemFilter::All);
    }
    outbox.record(&event(1), &SubsystemFilter::All);
    outbox.record(&event(2), &SubsystemFilter::All);
    log.line(format!("three keys: {}", outbox.open_keys()));
    assert_eq!(outbox.open_keys(), 3, "see {}", log.location());
    let nothing = SubsystemFilter::Only(BTreeSet::new());
    assert_eq!(
        outbox.record(&event(3), &nothing),
        OutboxRecord::SubsystemNotAllowed
    );
    assert_eq!(
        outbox.open_keys(),
        3,
        "a filtered-out event adds no key; see {}",
        log.location()
    );
    for index in 0..36 {
        outbox.record(&event(index), &SubsystemFilter::All);
    }
    log.line(format!(
        "36 distinct events: {} keys, {:?}",
        outbox.open_keys(),
        outbox.stats()
    ));
    assert_eq!(
        outbox.open_keys(),
        32,
        "the hour's cap; see {}",
        log.location()
    );
    assert_eq!(outbox.stats().overflow_events, 4);
    timer.set(hour("2026-10-23T15:00:00Z"));
    outbox.close_elapsed();
    assert_eq!(
        outbox.open_keys(),
        0,
        "a closed hour leaves no open key; see {}",
        log.location()
    );
}

/// The transport reads an answer body up to 16 KiB (spec § Implementation,
/// BI5 `transport.rs`: "16 KiB answer cap"), so an answer of a few KiB is read
/// whole: a `202` whose `disposition` follows 2 KiB of other members is logged
/// as `duplicate`, and a problem whose `type` follows a 2 KiB `detail` is
/// logged with its reason.
#[tokio::test]
async fn test_bi5_answer_bodies_are_read_up_to_16_kib() {
    let mut log = TestLog::create("test_bi5_answer_bodies_are_read_up_to_16_kib");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let service = RawService::start(Arc::clone(&timer)).await;
    let (_dir, store) = new_store();
    let outbox = outbox_with(&timer, 2);
    let padding = "x".repeat(2048);
    service.script(
        REPORTS_PATH,
        [
            RawAnswer::json(
                202,
                format!("{{\"note\":\"{padding}\",\"disposition\":\"duplicate\"}}"),
            ),
            RawAnswer::problem_body(
                422,
                format!(
                    "{{\"detail\":\"{padding}\",\"status\":422,\"title\":\"fixture\",\
                     \"type\":\"about:blank#dynamic_segment\"}}"
                ),
            ),
        ],
    );
    let summary = make_sender(&timer, &store, 37)
        .drain(&outbox, &decision_for_endpoint(&store, &service.endpoint()))
        .await;
    log.line(format!("{summary:?}"));
    assert_eq!(
        (summary.delivered, summary.dropped),
        (1, 1),
        "see {}",
        log.location()
    );
    assert_eq!(
        outcomes(&store.log()),
        ["duplicate", "dynamic_segment"],
        "both answers were read whole; see {}",
        log.location()
    );
}

/// The transport reads `Retry-After` "in delta-seconds (RFC 9110 §10.2.3)"
/// (`delay-seconds = 1*DIGIT`,
/// <https://www.rfc-editor.org/rfc/rfc9110#section-10.2.3>), and a value in
/// another form as absent. A `429` with `Retry-After: 7200` waits two hours,
/// while one with `+7200` (not delay-seconds) is retried after the ordinary
/// first backoff of 1-2 minutes (spec § Sending, `backoff_delay`).
#[tokio::test]
async fn test_bi5_retry_after_is_read_only_as_delay_seconds() {
    let mut log = TestLog::create("test_bi5_retry_after_is_read_only_as_delay_seconds");
    let timer = ManualTimer::at(hour("2026-10-23T14:00:00Z"));
    let service = RawService::start(Arc::clone(&timer)).await;
    for (text, expected) in [("7200", 7200..=7202), ("+7200", 60..=120)] {
        let (_dir, store) = new_store();
        let outbox = outbox_with(&timer, 1);
        let before = service.requests().len();
        service.script(
            REPORTS_PATH,
            [RawAnswer::problem(429, "rate_limited").retry_after(text)],
        );
        let summary = make_sender(&timer, &store, 43)
            .drain(&outbox, &decision_for_endpoint(&store, &service.endpoint()))
            .await;
        let made = service.requests().split_off(before);
        log.line(format!(
            "Retry-After {text}: {summary:?}, {} requests",
            made.len()
        ));
        assert_eq!(summary.delivered, 1, "see {}", log.location());
        assert_eq!(made.len(), 2, "see {}", log.location());
        let waited = made[1].at - made[0].at;
        log.line(format!("  waited {waited} s"));
        assert!(
            expected.contains(&waited),
            "Retry-After {text}: waited {waited} s; see {}",
            log.location()
        );
    }
}

/// One raw answer of [`RawService`], sent as written: a status, a body and,
/// when set, a `Retry-After` header with exactly this text.
#[derive(Debug, Clone)]
struct RawAnswer {
    status: u16,
    content_type: &'static str,
    retry_after: Option<&'static str>,
    body: String,
}

impl RawAnswer {
    /// A JSON body, as written.
    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "application/json",
            retry_after: None,
            body,
        }
    }

    /// An RFC 9457 Problem+JSON body, as written.
    fn problem_body(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "application/problem+json",
            retry_after: None,
            body,
        }
    }

    /// A small problem naming `reason` in the platform form
    /// (`type` = `about:blank#<reason>`, spec § Responses).
    fn problem(status: u16, reason: &str) -> Self {
        Self::problem_body(
            status,
            format!(
                "{{\"type\":\"about:blank#{reason}\",\"title\":\"fixture\",\"status\":{status}}}"
            ),
        )
    }

    /// A status with an empty body.
    fn bare(status: u16) -> Self {
        Self {
            status,
            content_type: "text/plain",
            retry_after: None,
            body: String::new(),
        }
    }

    /// The same answer with `Retry-After: <text>`.
    fn retry_after(self, text: &'static str) -> Self {
        Self {
            retry_after: Some(text),
            ..self
        }
    }
}

/// One request [`RawService`] received.
#[derive(Debug, Clone)]
struct RawRequest {
    method: String,
    path: String,
    authorization: Option<String>,
    /// The injected clock when it arrived.
    at: i64,
}

struct RawState {
    timer: Arc<ManualTimer>,
    /// The scripted answers of each path, in order.
    script: Mutex<HashMap<String, VecDeque<RawAnswer>>>,
    requests: Mutex<Vec<RawRequest>>,
    issued: Mutex<Vec<String>>,
    next_token_seed: AtomicU64,
}

/// The raw-answer loopback server of the module header: every route answers
/// from its script, and with its documented success once that is empty.
struct RawService {
    addr: SocketAddr,
    state: Arc<RawState>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl RawService {
    /// Start on `127.0.0.1`, reading time from `timer`.
    async fn start(timer: Arc<ManualTimer>) -> Self {
        let state = Arc::new(RawState {
            timer,
            script: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            issued: Mutex::new(Vec::new()),
            next_token_seed: AtomicU64::new(2000),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let addr = listener.local_addr().expect("local address");
        let router = axum::Router::new().fallback(raw_answer).with_state(Arc::clone(&state));
        let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await;
        });
        Self {
            addr,
            state,
            shutdown: Some(shutdown),
        }
    }

    /// The configured endpoint (the report route).
    fn endpoint(&self) -> String {
        format!("http://{}{REPORTS_PATH}", self.addr)
    }

    /// Queue answers for the next requests to `path`.
    fn script(&self, path: &str, answers: impl IntoIterator<Item = RawAnswer>) {
        self.state
            .script
            .lock()
            .expect("script")
            .entry(path.to_string())
            .or_default()
            .extend(answers);
    }

    /// Every request so far.
    fn requests(&self) -> Vec<RawRequest> {
        self.state.requests.lock().expect("requests").clone()
    }

    /// The tokens the registration route issued, in order.
    fn issued_tokens(&self) -> Vec<String> {
        self.state.issued.lock().expect("issued").clone()
    }
}

impl Drop for RawService {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

/// Record the request, then answer it from the script of its path or with the
/// route's documented success (spec § Endpoints, § Responses).
async fn raw_answer(
    axum::extract::State(state): axum::extract::State<Arc<RawState>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    let path = uri.path().to_string();
    state.requests.lock().expect("requests").push(RawRequest {
        method: method.to_string(),
        path: path.clone(),
        authorization: headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string),
        at: state.timer.now_unix(),
    });
    let scripted = state
        .script
        .lock()
        .expect("script")
        .get_mut(&path)
        .and_then(VecDeque::pop_front);
    let answer = scripted.unwrap_or_else(|| match (method.as_str(), path.as_str()) {
        ("POST", REPORTS_PATH) => {
            RawAnswer::json(202, "{\"disposition\":\"accepted\"}".to_string())
        }
        ("POST", INSTALLATIONS_PATH) => {
            let token = fake_token(state.next_token_seed.fetch_add(1, Ordering::SeqCst));
            state.issued.lock().expect("issued").push(token.clone());
            RawAnswer::json(201, serde_json::json!({ "token": token }).to_string())
        }
        ("DELETE", INSTALLATION_SELF_PATH) => RawAnswer::bare(204),
        _ => RawAnswer::problem(404, "not_found"),
    });
    let mut response = (
        StatusCode::from_u16(answer.status).expect("a status"),
        [("content-type", answer.content_type)],
        answer.body,
    )
        .into_response();
    if let Some(text) = answer.retry_after {
        response.headers_mut().insert("retry-after", HeaderValue::from_static(text));
    }
    response
}
