// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §3.3 ("Runner heartbeats and lifecycle
//! reports"), through the public API of `runner_reports` and
//! `runner_settings`: what a heartbeat says of the session cgroup (rule 1),
//! the spool's cap and its emptying (detail "Spool"), how rehydration tells a
//! delivered spool from an undelivered one (detail "Spool cleanup"), and the
//! upper bound of `supervision.stale-after` (detail "Settings";
//! `specs/configuration-keys-inventory.md` § 6j).
//!
//! Real boundaries: the production reporter (`RunnerReporter`), cgroup reader
//! (`read_containment_state`), spool (`RunnerReportSpool`), rehydration pass
//! (`clean_spool_directory`) and settings parser
//! (`RunnerSupervisionSettings::from_host_config`), on real files in a
//! temporary directory.
//!
//! Not real, and why: the session cgroup is a temporary directory holding
//! `cgroup.events` and `memory.events` in the kernel's flat-keyed layout. The
//! reader reads only those two files, and a test may not create a cgroup on a
//! shared host. The obligations rehydration consults are values
//! (`SpoolObligation`), as `clean_spool_directory` takes them: no production
//! rehydration path calls it yet (§3.3 "Spool cleanup").

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::session_supervision::{
    RunnerContainmentState, RunnerReport, RunnerReportKind,
};
use ah_session_supervision::runner_reports::{
    RunnerReportSpool, RunnerReporter, SpoolCleanupOutcome, SpoolCleanupRecord, SpoolObligation,
    SpoolRemovalReason, clean_spool_directory, read_containment_state,
};
use ah_session_supervision::runner_settings::{
    DEFAULT_REPORT_SPOOL_MAX_BYTES, DEFAULT_REPORT_SPOOL_RETENTION, KEY_STALE_AFTER,
    MIN_REPORT_SPOOL_MAX_BYTES, RunnerSupervisionSettings,
};
use serde_json::json;

/// Why the runners of the spool tests have no session cgroup.
const NO_CGROUP: &str = "this test's runner has no session cgroup";

/// The unique log of one test: its details go to the file, and a failing
/// assertion names the file and its size instead of printing them.
struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/runner-reports");
        fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }
}

/// A report of the runner of `session` under `epoch`, made by the production
/// reporter and pinned to `sent_at_ms`, so that two reports of one kind and
/// epoch differ exactly where a test says they do.
fn report(session: &str, epoch: u64, kind: RunnerReportKind, sent_at_ms: u64) -> RunnerReport {
    let reporter = RunnerReporter::new(session, Some(epoch), None, Some(NO_CGROUP.to_string()));
    let mut report = match kind {
        RunnerReportKind::Heartbeat => reporter.heartbeat(),
        RunnerReportKind::Ended => reporter.ended(json!({"class": "vanished"})),
    };
    report.sent_at_ms = sent_at_ms;
    report
}

/// The outcome `records` give the spool of `session`, if they hold one.
fn outcome_of(records: &[SpoolCleanupRecord], session: &str) -> Option<SpoolCleanupOutcome> {
    records
        .iter()
        .find(|record| record.session_id.as_deref() == Some(session))
        .map(|record| record.outcome.clone())
}

/// §3.3 rule 1: a heartbeat carries "the state of its containment: the
/// session cgroup, whether it is populated, and its `memory.events` OOM
/// counters". The state names the cgroup it was read from, so the daemon
/// knows which cgroup the counters are about, on the wire too; and it still
/// names the cgroup when the cgroup's files cannot be read, beside why
/// (`read_containment_state`: "a file that cannot be read is named in
/// `unavailable` and its fields are left out").
///
/// Kills `runner_reports.rs:157:9: delete field cgroup from struct
/// RunnerContainmentState expression in read_containment_state`: the state,
/// and so every heartbeat of a runner with a session cgroup, would name no
/// cgroup.
#[test]
fn test_session_supervision_heartbeat_names_the_session_cgroup_it_read() {
    let log = TestLog::new("test_session_supervision_heartbeat_names_the_session_cgroup_it_read");
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let cgroup = dir.path().join("ah-session-s-1");
    fs::create_dir(&cgroup).expect("create the fake session cgroup");
    // The flat-keyed files of a cgroup v2 directory, in the kernel's layout.
    fs::write(cgroup.join("cgroup.events"), "populated 0\nfrozen 0\n")
        .expect("write cgroup.events");
    fs::write(
        cgroup.join("memory.events"),
        "low 0\nhigh 0\nmax 3\noom 2\noom_kill 2\noom_group_kill 1\n",
    )
    .expect("write memory.events");
    let named = Some(cgroup.display().to_string());

    let state = read_containment_state(&cgroup);
    log.record(format!("state read from {}: {state:?}", cgroup.display()));
    let expected = RunnerContainmentState {
        cgroup: named.clone(),
        populated: Some(false),
        oom_kill: Some(2),
        oom_group_kill: Some(1),
        unavailable: None,
    };
    assert_eq!(
        state,
        expected,
        "the state read from the fake session cgroup; {}",
        log.hint()
    );

    // The heartbeat of a runner with that cgroup carries it, and so does the
    // report the daemon decodes from the wire.
    let heartbeat = RunnerReporter::new("s-1", Some(4), Some(cgroup.clone()), None).heartbeat();
    log.record(format!("heartbeat: {heartbeat:?}"));
    assert_eq!(
        heartbeat.containment,
        expected,
        "the heartbeat's containment state; {}",
        log.hint()
    );
    let wire = heartbeat.to_json().expect("a valid heartbeat encodes");
    let decoded = RunnerReport::from_json(wire.as_bytes()).expect("the heartbeat decodes");
    assert_eq!(
        decoded.containment.cgroup,
        named,
        "the cgroup of the decoded heartbeat; {}",
        log.hint()
    );

    // A cgroup whose files cannot be read is still named, beside why.
    fs::remove_file(cgroup.join("cgroup.events")).expect("remove cgroup.events");
    fs::remove_file(cgroup.join("memory.events")).expect("remove memory.events");
    let unreadable = read_containment_state(&cgroup);
    log.record(format!("state of the unreadable cgroup: {unreadable:?}"));
    assert_eq!(
        unreadable.cgroup,
        named,
        "the cgroup whose files cannot be read is named; {}",
        log.hint()
    );
    assert_eq!(
        (
            unreadable.populated,
            unreadable.oom_kill,
            unreadable.oom_group_kill
        ),
        (None, None, None),
        "nothing is reported of files that cannot be read; {}",
        log.hint()
    );
    let why = unreadable.unavailable.unwrap_or_default();
    assert!(
        why.contains("cgroup.events") && why.contains("memory.events"),
        "the files that cannot be read are named, got {why:?}; {}",
        log.hint()
    );
}

/// §3.3 "Spool": "a single report larger than the cap is still kept, alone,
/// so the cap never costs the latest report" (`RunnerReportSpool::new`: "at
/// least one report's worth is always kept, however small the cap"). Under
/// the smallest cap `supervision.report-spool-max-bytes` accepts (4096
/// bytes), an end record of a few KiB displaces the heartbeat before it and
/// stays, alone; appended to an empty spool, it stays too.
///
/// Kills `runner_reports.rs:298:27: replace > with >= in
/// RunnerReportSpool::append`: the trimming would go on past the last report
/// and leave the spool empty.
#[test]
fn test_session_supervision_spool_keeps_a_lone_report_larger_than_its_cap() {
    let log =
        TestLog::new("test_session_supervision_spool_keeps_a_lone_report_larger_than_its_cap");
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&json!({
        "supervision": {
            "report-spool": true,
            "report-spool-max-bytes": MIN_REPORT_SPOOL_MAX_BYTES,
        }
    }));
    log.record(format!("settings: {settings:?}; warnings: {warnings:?}"));
    assert!(
        warnings.is_empty(),
        "the smallest cap is accepted; {}",
        log.hint()
    );
    let manifest = dir.path().join("ses-cap.json");
    let spool = RunnerReportSpool::configured(&settings, Some(manifest.as_path()), "ses-cap")
        .expect("the spool is on");

    let reporter = RunnerReporter::new("ses-cap", Some(7), None, Some(NO_CGROUP.to_string()));
    let heartbeat = reporter.heartbeat();
    // An end record with its evidence, larger alone than the whole cap.
    let ended = reporter.ended(json!({
        "class": "vanished",
        "evidence": "x".repeat(2 * MIN_REPORT_SPOOL_MAX_BYTES as usize),
    }));
    let ended_line = ended.to_json().expect("the end report encodes").len() as u64 + 1;
    log.record(format!(
        "cap {} bytes; end report line {ended_line} bytes",
        settings.report_spool_max_bytes
    ));
    assert!(
        ended_line > settings.report_spool_max_bytes,
        "the end report must be larger than the cap; {}",
        log.hint()
    );

    spool.append(&heartbeat).expect("spool the heartbeat");
    spool.append(&ended).expect("spool the end report");
    let kept = spool.reports().expect("read the spool");
    log.record(format!(
        "kept after the end report: {:?}",
        kept.iter().map(|spooled| spooled.kind).collect::<Vec<_>>()
    ));
    assert_eq!(
        kept,
        vec![ended.clone()],
        "the end report larger than the cap is kept, alone; {}",
        log.hint()
    );
    assert_eq!(
        spool.latest().expect("read the spool"),
        Some(ended.clone()),
        "the end report is the one to send first; {}",
        log.hint()
    );
    let size = fs::metadata(spool.path()).expect("the spool exists").len();
    assert_eq!(
        size,
        ended_line,
        "the spool holds the end report's line and nothing else; {}",
        log.hint()
    );

    // In a spool that held nothing before, the same.
    spool.clear().expect("clear the spool");
    spool.append(&ended).expect("spool the end report alone");
    assert_eq!(
        spool.reports().expect("read the spool"),
        vec![ended],
        "an end report larger than the cap is kept in an empty spool; {}",
        log.hint()
    );
}

/// §3.3 "Spool cleanup": rehydration removes a terminal session's spool at
/// once when "its latest report was delivered (the stored report is that
/// report, or the end record of its epoch)", and an undelivered one only once
/// it is older than `supervision.report-spool-retention`. A stored end record
/// of the spool's epoch is delivery; a stored heartbeat that is not the
/// spool's latest report, or the end record of another epoch, is not.
///
/// Kills `runner_reports.rs:434:29: replace == with != in delivered`: the
/// spool whose epoch's end record the daemon stored would be kept, and the
/// spool whose latest heartbeat never reached the daemon would be removed as
/// delivered.
#[test]
fn test_session_supervision_spool_cleanup_judges_delivery_by_the_stored_report() {
    let log =
        TestLog::new("test_session_supervision_spool_cleanup_judges_delivery_by_the_stored_report");
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let spool_of = |session: &str| {
        RunnerReportSpool::new(
            RunnerReportSpool::path_for(dir.path(), session),
            DEFAULT_REPORT_SPOOL_MAX_BYTES,
        )
    };
    // (session, the spool's latest report, the report the daemon stored)
    let cases = [
        // The daemon stored the end record of the spool's epoch.
        (
            "ses-end-stored",
            report("ses-end-stored", 7, RunnerReportKind::Heartbeat, 1_000),
            report("ses-end-stored", 7, RunnerReportKind::Ended, 2_000),
        ),
        // The daemon stored an earlier heartbeat of the epoch, not the
        // spool's latest one.
        (
            "ses-older-beat",
            report("ses-older-beat", 7, RunnerReportKind::Heartbeat, 2_000),
            report("ses-older-beat", 7, RunnerReportKind::Heartbeat, 1_000),
        ),
        // The daemon stored the end record of an earlier epoch.
        (
            "ses-other-epoch",
            report("ses-other-epoch", 8, RunnerReportKind::Heartbeat, 2_000),
            report("ses-other-epoch", 7, RunnerReportKind::Ended, 1_000),
        ),
    ];
    let mut obligations = BTreeMap::new();
    for (session, spooled, stored) in cases {
        spool_of(session).append(&spooled).expect("spool the report");
        log.record(format!("{session}: spooled {spooled:?}; stored {stored:?}"));
        obligations.insert(
            session.to_string(),
            SpoolObligation {
                terminal: true,
                stored: Some(stored),
            },
        );
    }
    let lookup = |session: &str| obligations.get(session).cloned();
    let retention = DEFAULT_REPORT_SPOOL_RETENTION;

    let records = clean_spool_directory(dir.path(), lookup, retention, SystemTime::now());
    log.record(format!("inside the retention: {records:?}"));
    assert_eq!(
        outcome_of(&records, "ses-end-stored"),
        Some(SpoolCleanupOutcome::Removed(SpoolRemovalReason::Delivered)),
        "the stored end record of the spool's epoch is delivery; {}",
        log.hint()
    );
    assert!(
        !spool_of("ses-end-stored").path().exists(),
        "the delivered spool is gone; {}",
        log.hint()
    );
    for session in ["ses-older-beat", "ses-other-epoch"] {
        assert!(
            matches!(
                outcome_of(&records, session),
                Some(SpoolCleanupOutcome::Kept(_))
            ),
            "{session}: an undelivered spool stays inside the retention; {}",
            log.hint()
        );
        assert!(
            spool_of(session).path().exists(),
            "{session}: the undelivered spool is still there; {}",
            log.hint()
        );
    }

    // They were kept as undelivered: past the retention they go.
    let later = SystemTime::now() + retention + Duration::from_secs(1);
    let records = clean_spool_directory(dir.path(), lookup, retention, later);
    log.record(format!("past the retention: {records:?}"));
    for session in ["ses-older-beat", "ses-other-epoch"] {
        assert!(
            matches!(
                outcome_of(&records, session),
                Some(SpoolCleanupOutcome::Removed(
                    SpoolRemovalReason::RetentionExpired { .. }
                ))
            ),
            "{session}: an undelivered spool goes past the retention; {}",
            log.hint()
        );
        assert!(
            !spool_of(session).path().exists(),
            "{session}: the expired spool is gone; {}",
            log.hint()
        );
    }
}

/// §3.3 "Spool": once a report is written to a connection the spool is
/// emptied, and `RunnerReportSpool::clear` says whether it was ("An absent
/// spool is already clear"; its error is "The removal error"). A spool that
/// cannot be removed is reported, never taken for gone: its runner warns that
/// it could not empty it, and rehydration records a failed removal rather
/// than a removed spool. The control: a spool that is absent, never written
/// or already removed, is clear.
///
/// The removal fails because a non-empty directory holds the spool's path:
/// `std::fs::remove_file` is `unlink(2)` on Unix, which refuses a directory
/// for every user, root included (`EISDIR` on Linux), so no permission bit is
/// involved and the test runs the same as root.
///
/// Kills `runner_reports.rs:513:23: replace match guard error.kind() !=
/// io::ErrorKind::NotFound with false in remove_if_present`: every removal
/// error would be swallowed, and `clear` would report a spool cleared that is
/// still there.
#[test]
fn test_session_supervision_spool_clear_reports_a_removal_that_fails() {
    let log = TestLog::new("test_session_supervision_spool_clear_reports_a_removal_that_fails");
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let spool = RunnerReportSpool::new(
        RunnerReportSpool::path_for(dir.path(), "ses-clear"),
        DEFAULT_REPORT_SPOOL_MAX_BYTES,
    );

    // Control: never written, the spool is already clear; written and
    // cleared, it is gone, and clearing it again is still clear.
    assert!(
        !spool.path().exists(),
        "the spool starts absent; {}",
        log.hint()
    );
    spool.clear().unwrap_or_else(|error| {
        panic!(
            "an absent spool is already clear, got {error}; {}",
            log.hint()
        )
    });
    spool
        .append(&report("ses-clear", 7, RunnerReportKind::Heartbeat, 1_000))
        .expect("spool a heartbeat");
    spool
        .clear()
        .unwrap_or_else(|error| panic!("a written spool is cleared, got {error}; {}", log.hint()));
    assert!(
        !spool.path().exists(),
        "the cleared spool is gone; {}",
        log.hint()
    );
    spool
        .clear()
        .unwrap_or_else(|error| panic!("a removed spool is clear, got {error}; {}", log.hint()));
    log.record("control: the absent spool and the removed one are clear");

    // A non-empty directory where the spool file goes: unlink(2) refuses it.
    fs::create_dir(spool.path()).expect("put a directory where the spool file goes");
    fs::write(spool.path().join("not-a-report"), b"x").expect("fill the directory");
    let Err(error) = spool.clear() else {
        panic!(
            "a spool that cannot be removed was reported cleared; {}",
            log.hint()
        );
    };
    log.record(format!(
        "clear() with a directory at {}: {error} (kind {:?}, os error {:?})",
        spool.path().display(),
        error.kind(),
        error.raw_os_error()
    ));
    assert_ne!(
        error.kind(),
        io::ErrorKind::NotFound,
        "the removal error is reported as it is; {}",
        log.hint()
    );
    assert!(
        spool.path().exists(),
        "what holds the spool's path is still there; {}",
        log.hint()
    );
}

/// §3.3 "Settings": the stale threshold is "at least two intervals and under
/// 120 s, inside the salvage window" (`specs/configuration-keys-inventory.md`
/// § 6j, `supervision.stale-after`: "at least two intervals and under
/// 120 s"). The duration syntax writes whole seconds, so 119 s
/// (`MAX_STALE_AFTER`, "the longest stale threshold accepted") is accepted,
/// written as a duration or as a bare number of seconds; 120 s is refused and
/// the default (three intervals) stands.
///
/// Kills `runner_settings.rs:426:43: replace > with >= in parse_stale_after`:
/// 119 s would be refused.
#[test]
fn test_session_supervision_stale_after_accepts_119_seconds_and_refuses_120() {
    let log =
        TestLog::new("test_session_supervision_stale_after_accepts_119_seconds_and_refuses_120");
    for raw in [json!("119s"), json!(119)] {
        let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&json!({
            "supervision": { "stale-after": raw }
        }));
        log.record(format!(
            "stale-after = {raw}: {:?}; warnings: {warnings:?}",
            settings.stale_after
        ));
        assert!(
            warnings.is_empty(),
            "stale-after = {raw} is inside the salvage window; {}",
            log.hint()
        );
        assert_eq!(
            settings.stale_after,
            Duration::from_secs(119),
            "stale-after = {raw} is used as given; {}",
            log.hint()
        );
    }

    let (settings, warnings) = RunnerSupervisionSettings::from_host_config(&json!({
        "supervision": { "stale-after": "120s" }
    }));
    log.record(format!(
        "stale-after = \"120s\": {:?}; warnings: {warnings:?}",
        settings.stale_after
    ));
    assert_eq!(
        warnings.iter().map(|warning| warning.key).collect::<Vec<_>>(),
        vec![KEY_STALE_AFTER],
        "120 s is outside the salvage window; {}",
        log.hint()
    );
    assert_eq!(
        settings.stale_after,
        RunnerSupervisionSettings::default().stale_after,
        "the default stands; {}",
        log.hint()
    );
}
