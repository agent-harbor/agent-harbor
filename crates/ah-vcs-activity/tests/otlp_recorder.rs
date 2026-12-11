// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M2: the OTLP recording of a report (`specs/VCS-Activity-Metrics.md`
//! § "Where the series are exported", § "Privacy and export controls";
//! `ah_vcs_activity::export::OtlpRecorder`), received by a real in-process
//! OTLP/HTTP collector.
//!
//! * `vam_otlp_recorder_records_each_series_under_its_labels_and_retires_it`:
//!   every per-author series reaches the collector under exactly its report
//!   labels and value, the fixed series beside them, and the summary counts
//!   what was recorded; a series the next report no longer holds is sent once
//!   more at 0 and counted as retired.
//! * `vam_otlp_recorder_leaves_out_a_pair_the_scrubber_would_change`: a pair
//!   whose label the telemetry shield would redact is not recorded at all,
//!   and its series are counted in `series_dropped`.
//! * `vam_otlp_recorder_counts_what_a_full_series_budget_refuses`: past its
//!   series budget (`max-series` plus the fixed series) the pipeline refuses
//!   series, and the summary counts every refusal.
//!
//! # Mocks
//!
//! None: `ah_otel`'s export pipeline sends to
//! `ah_otel::test_support::OtlpHttpReceiver`, a real HTTP collector; the
//! reports are values.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::telemetry::OtelConfig;
use ah_domain_types::telemetry_badge::BadgeWindow;
use ah_otel::test_support::OtlpHttpReceiver;
use ah_otel::{
    ContentPolicy, ExportPipeline, ExporterSettings, KnownValueScanner, TelemetryEmitter,
    TelemetryShield,
};
use ah_vcs_activity::count::Counts;
use ah_vcs_activity::export::{
    ACTIVITY_INFO, AUTHOR_COMMITS, AUTHOR_LINES, AUTHOR_MERGES, SERIES_DROPPED,
};
use ah_vcs_activity::report::ChangeKind;
use ah_vcs_activity::{OtlpRecorder, RecordSummary, Report};

const REPO: &str = "github.com/acme/widgets";
const ALICE: &str = "alice@example.com";

/// An export pipeline to `receiver` (a 50 ms export cycle).
fn pipeline(receiver: &OtlpHttpReceiver) -> Arc<ExportPipeline> {
    let config: OtelConfig = toml::from_str(&format!(
        "enabled = true\nendpoint = \"{}\"\nscheduled_delay_ms = 50\nexport_timeout_ms = 2000",
        receiver.endpoint()
    ))
    .expect("table");
    let settings = ExporterSettings::from_config(&config, |_| None).expect("settings");
    ExportPipeline::start_with_instance_id(settings, Some("vam-test-instance".into()))
        .expect("pipeline")
}

/// A recorder over `pipeline` with `shield`, bounded to `max_series`.
fn recorder(
    pipeline: &Arc<ExportPipeline>,
    shield: TelemetryShield,
    max_series: usize,
) -> OtlpRecorder {
    let emitter = TelemetryEmitter::new(Arc::clone(pipeline), shield, ContentPolicy::default());
    OtlpRecorder::new(emitter, max_series)
}

/// A report of `author`'s commits (2), Rust lines added (5) and merges (1)
/// in `REPO` over the last 7 days: three per-author series and the eight
/// fixed ones.
fn report_of(author: &str) -> Report {
    let mut counts = Counts::default();
    counts.commits.insert((REPO.into(), author.into(), BadgeWindow::Days7), 2);
    counts.lines.insert(
        (
            REPO.into(),
            author.into(),
            "rust".into(),
            ChangeKind::Added,
            BadgeWindow::Days7,
        ),
        5,
    );
    counts.merges.insert((REPO.into(), author.into(), BadgeWindow::Days7), 1);
    Report::from_counts(1_800_000_000, &counts)
}

/// The latest point of every series of `instrument` the collector holds,
/// by attributes.
fn points(
    receiver: &OtlpHttpReceiver,
    instrument: &str,
) -> BTreeMap<BTreeMap<String, String>, f64> {
    receiver
        .latest_points(instrument)
        .into_iter()
        .map(|point| (point.attributes, point.value))
        .collect()
}

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// Every per-author series is recorded under exactly its labels and value,
/// the fixed series with it; a series gone from the next report is sent once
/// more at 0 and retired.
#[tokio::test(flavor = "multi_thread")]
async fn vam_otlp_recorder_records_each_series_under_its_labels_and_retires_it() {
    let receiver = OtlpHttpReceiver::start().await;
    let pipeline = pipeline(&receiver);
    let recorder = recorder(&pipeline, TelemetryShield::without_session_secrets(), 100);

    let summary = recorder.record(&report_of(ALICE));
    assert_eq!(
        summary,
        RecordSummary {
            recorded: 3,
            retired: 0,
            scrubbed: 0,
            refused: 0
        }
    );
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    let pair = [("repo", REPO), ("author", ALICE), ("window", "7d")];
    assert_eq!(
        points(&receiver, AUTHOR_COMMITS.name),
        BTreeMap::from([(labels(&pair), 2.0)])
    );
    assert_eq!(
        points(&receiver, AUTHOR_MERGES.name),
        BTreeMap::from([(labels(&pair), 1.0)])
    );
    let mut line_labels = pair.to_vec();
    line_labels.extend([("file_type", "rust"), ("change", "added")]);
    assert_eq!(
        points(&receiver, AUTHOR_LINES.name),
        BTreeMap::from([(labels(&line_labels), 5.0)])
    );
    assert_eq!(
        points(&receiver, ACTIVITY_INFO.name),
        BTreeMap::from([(
            labels(&[("counting_rules", "2"), ("file_type_map", "2")]),
            1.0
        )])
    );

    // The next report holds none of Alice's series: each is retired at 0.
    let summary = recorder.record(&Report::from_counts(1_800_000_060, &Counts::default()));
    assert_eq!((summary.recorded, summary.retired), (0, 3), "{summary:?}");
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    assert_eq!(
        points(&receiver, AUTHOR_COMMITS.name),
        BTreeMap::from([(labels(&pair), 0.0)])
    );
}

/// A pair whose author label the shield would redact is left out whole and
/// counted in `ah_vcs_activity_series_dropped`; the other pairs are recorded.
#[tokio::test(flavor = "multi_thread")]
async fn vam_otlp_recorder_leaves_out_a_pair_the_scrubber_would_change() {
    let secret = "token-0123456789@example.com";
    let receiver = OtlpHttpReceiver::start().await;
    let pipeline = pipeline(&receiver);
    let scanner = KnownValueScanner::new([(secret.to_string(), "[AH_TKN_0000]".to_string())])
        .expect("scanner");
    let recorder = recorder(
        &pipeline,
        TelemetryShield::ready(vec![Arc::new(scanner)]),
        100,
    );
    let mut report = report_of(ALICE);
    report.series.extend(report_of(secret).series);

    let summary = recorder.record(&report);
    assert_eq!(
        (summary.recorded, summary.scrubbed, summary.refused),
        (3, 3, 0),
        "{summary:?}"
    );
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    let authors: Vec<String> = points(&receiver, AUTHOR_COMMITS.name)
        .into_keys()
        .filter_map(|labels| labels.get("author").cloned())
        .collect();
    assert_eq!(authors, vec![ALICE.to_string()]);
    assert_eq!(
        points(&receiver, SERIES_DROPPED.name),
        BTreeMap::from([(BTreeMap::new(), 3.0)])
    );
}

/// With room for one per-author series (plus the eight fixed ones), a report
/// of three per-author series fills the budget: the per-author series come
/// first, and the two fixed series past the budget are refused and counted.
#[tokio::test(flavor = "multi_thread")]
async fn vam_otlp_recorder_counts_what_a_full_series_budget_refuses() {
    let receiver = OtlpHttpReceiver::start().await;
    let pipeline = pipeline(&receiver);
    let recorder = recorder(&pipeline, TelemetryShield::without_session_secrets(), 1);

    let summary = recorder.record(&report_of(ALICE));
    assert_eq!(
        summary,
        RecordSummary {
            recorded: 3,
            retired: 0,
            scrubbed: 0,
            refused: 2
        }
    );
}
