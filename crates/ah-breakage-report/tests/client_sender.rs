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

mod client_common;
mod common;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ah_breakage_report::client::{
    ConsentGate, ConsentReceipt, Endpoints, FLUSH_DELAY_MAX_SECONDS, GateDecision, GateMode,
    HttpTransport, InstallationRecord, InstallationStore, InstallationToken, KillSwitches,
    LOG_MAX_BYTES, LocalLog, LogOutcome, MIN_REQUEST_SPACING_SECONDS, NotDeletedReason, Outbox,
    RETRY_BUDGET_SECONDS, Sender, ServiceDeletion, StoppedReason, SubsystemFilter, Timer, opt_out,
};
use ah_config_types::breakage_reports::{BreakageReportsConfig, BreakageReportsLayer};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
use client_common::{
    Fixture, INSTALLATION_SELF_PATH, INSTALLATIONS_PATH, ManualTimer, Recorded, Scripted,
    SeededRandom, event, fake_token, hour, reporting_client,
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
    let record = store.load().expect("load");
    open_gate(&fixture.endpoint()).decide(record.as_ref().map(|record| &record.consent))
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
