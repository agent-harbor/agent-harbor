// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour of the voice benchmark report, the real-corpus report and the
//! spoken summary of Markdown tables that the golden tests leave open: the
//! pipeline suite measures domain-term recovery after correcting with the
//! configured domain terms; a run's resource delta is `after - before` and is
//! unavailable when either snapshot lacks the measurement; the live sampler
//! reports the process resources Linux always provides; a real-corpus row
//! describes checked-in audio and reports a missing recording as unavailable
//! instead of failing the report; and a table's spoken summary counts only that
//! table's data rows. These tests were added to kill surviving cargo-mutants
//! mutants in the `benchmark`, `real_corpus` and `content` modules.

use ah_voice::real_corpus::RealCorpusBenchmarkRow;
use ah_voice::{
    AudioRecorder, BackendAvailability, BenchmarkMeasurementMode, BenchmarkResourceDelta,
    BenchmarkResourceReport, BenchmarkResourceSampler, BenchmarkResourceSnapshot,
    ContentAdaptationRule, DomainTermRecoveryEntry, DomainTermRecoveryMetrics,
    FixedBenchmarkResourceSampler, RealCorpusCase, RealCorpusManifest, RealCorpusRecordingStatus,
    VoiceBenchmarkCase, VoiceBenchmarkConfig, VoiceBenchmarkOptions, VoiceBenchmarkReport,
    VoiceBenchmarkSuite, VoiceConfig, adapt_tts_content, run_voice_benchmark_with_sampler,
};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-benchmark-reports");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

// --- Benchmark fixtures -----------------------------------------------------

/// Reference text of the benchmark case: it contains both configured domain
/// terms.
const CASE_TEXT: &str = "AgentHarborFS checks WebUI";

/// What the fixture ASR backend "hears" for [`CASE_TEXT`]: each domain term is
/// split in two, as recognisers commonly split compound terms, so the raw
/// transcript recovers neither term. Each split form is one edit away from its
/// term, within reach of the domain corrector's fuzzy matching.
const MISHEARD_TRANSCRIPT: &str = "agentharbor fs checks web ui";

/// A voice config whose only backend is the fixture ASR returning `transcript`.
fn fixture_asr_voice_config(transcript: &str) -> VoiceConfig {
    VoiceConfig::from_toml_str(&format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
transcript = "{transcript}"
"#
    ))
    .expect("parse fixture ASR voice config")
}

/// A one-case benchmark over [`CASE_TEXT`] with the domain terms
/// `AgentHarborFS` and `WebUI`.
fn benchmark_config(suites: Vec<VoiceBenchmarkSuite>) -> VoiceBenchmarkConfig {
    VoiceBenchmarkConfig {
        config_id: "benchmark-report-behaviour".to_string(),
        sample_rate_hz: 16_000,
        suites,
        domain_terms: vec!["AgentHarborFS".to_string(), "WebUI".to_string()],
        cases: vec![VoiceBenchmarkCase {
            id: "misheard-terms".to_string(),
            text: CASE_TEXT.to_string(),
        }],
    }
}

fn deterministic_options() -> VoiceBenchmarkOptions {
    VoiceBenchmarkOptions {
        measurement_mode: BenchmarkMeasurementMode::Deterministic,
    }
}

/// Run the ASR suite alone, over a fixture backend that hears the case
/// correctly, sampling process resources with `sampler`.
async fn run_asr_suite(sampler: &dyn BenchmarkResourceSampler) -> VoiceBenchmarkReport {
    run_voice_benchmark_with_sampler(
        &fixture_asr_voice_config(CASE_TEXT),
        &benchmark_config(vec![VoiceBenchmarkSuite::Asr]),
        deterministic_options(),
        sampler,
    )
    .await
    .expect("run the ASR benchmark suite")
}

/// The Markdown summary row of `suite`, if the summary has one.
fn markdown_row<'a>(markdown: &'a str, suite: &str) -> Option<&'a str> {
    let prefix = format!("| {suite} |");
    markdown.lines().find(|line| line.starts_with(&prefix))
}

/// Resource sampler that replays scripted snapshots in call order and repeats
/// the last one once the script runs out, so a test decides what a run
/// observes before and after its measured work.
struct ScriptedSampler {
    snapshots: Vec<BenchmarkResourceSnapshot>,
    calls: AtomicUsize,
}

impl ScriptedSampler {
    fn new(snapshots: Vec<BenchmarkResourceSnapshot>) -> Self {
        assert!(!snapshots.is_empty(), "a scripted sampler needs a snapshot");
        Self {
            snapshots,
            calls: AtomicUsize::new(0),
        }
    }
}

impl BenchmarkResourceSampler for ScriptedSampler {
    fn snapshot(&self) -> BenchmarkResourceSnapshot {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.snapshots[call.min(self.snapshots.len() - 1)].clone()
    }
}

/// Domain-term recovery of [`MISHEARD_TRANSCRIPT`] against [`CASE_TEXT`] once
/// the transcript is corrected with the configured terms: neither term is in
/// the raw transcript, both are in the corrected one.
fn recovery_after_correcting_both_terms() -> DomainTermRecoveryMetrics {
    DomainTermRecoveryMetrics {
        terms: vec![
            DomainTermRecoveryEntry {
                term: "AgentHarborFS".to_string(),
                in_reference: true,
                raw_recovered: false,
                corrected_recovered: true,
            },
            DomainTermRecoveryEntry {
                term: "WebUI".to_string(),
                in_reference: true,
                raw_recovered: false,
                corrected_recovered: true,
            },
        ],
        reference_term_count: 2,
        raw_recovered_count: 0,
        corrected_recovered_count: 2,
        raw_recall: 0.0,
        corrected_recall: 1.0,
        recall_delta: 1.0,
    }
}

// --- Benchmark: domain correction in the pipeline suite ---------------------

/// The benchmark reports domain-term recovery "before and after correction"
/// (Voice-Backend-System.md, Benchmark Harness metrics). For the pipeline
/// suite, "after correction" is the pipeline's own corrected transcript, so the
/// pipeline has to correct with the configured domain terms: the terms the ASR
/// suite recovers by correcting a transcript must be recovered by the pipeline
/// suite from the same transcript too.
// Kills: benchmark.rs:856 delete field `correction` from the pipeline's VoicePipelineOptions
#[tokio::test]
async fn pipeline_suite_corrects_misheard_terms_with_configured_domain_terms() {
    let mut log =
        TestLog::new("pipeline_suite_corrects_misheard_terms_with_configured_domain_terms");
    let report = run_voice_benchmark_with_sampler(
        &fixture_asr_voice_config(MISHEARD_TRANSCRIPT),
        &benchmark_config(vec![
            VoiceBenchmarkSuite::Asr,
            VoiceBenchmarkSuite::Pipeline,
        ]),
        deterministic_options(),
        &FixedBenchmarkResourceSampler::deterministic(),
    )
    .await
    .expect("run the ASR and pipeline benchmark suites");
    log.record(report.to_json_pretty().expect("serialize benchmark report"));

    let [asr, pipeline] = report.runs.as_slice() else {
        panic!(
            "expected one ASR and one pipeline run, log={}",
            log.path.display()
        );
    };
    assert_eq!(
        (asr.suite, pipeline.suite),
        (VoiceBenchmarkSuite::Asr, VoiceBenchmarkSuite::Pipeline),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        (&pipeline.availability, &pipeline.error),
        (&BackendAvailability::Available, &None),
        "the pipeline run should complete, log={}",
        log.path.display()
    );
    // The scenario: raw recognition recovers neither term, and correcting with
    // the configured terms recovers both.
    let expected = Some(recovery_after_correcting_both_terms());
    assert_eq!(asr.domain_recovery, expected, "log={}", log.path.display());
    assert_eq!(
        pipeline.domain_recovery,
        expected,
        "the pipeline suite must correct with the configured domain terms, log={}",
        log.path.display()
    );
}

// --- Benchmark: resource deltas ---------------------------------------------

/// A run's resource delta is the signed change from the snapshot taken before
/// its measured work to the one taken after it, field by field (a closed file
/// descriptor is a negative change). The Markdown summary shows the same
/// deltas, with CPU as user plus system time.
// Kills: benchmark.rs:1178 replace option_delta -> Option<i64> with Some(0)
#[tokio::test]
async fn resource_delta_is_after_minus_before_in_report_and_markdown() {
    let mut log = TestLog::new("resource_delta_is_after_minus_before_in_report_and_markdown");
    let before = BenchmarkResourceSnapshot {
        rss_bytes: Some(1_000_000),
        cpu_user_ms: Some(20),
        cpu_system_ms: Some(5),
        threads: Some(3),
        file_descriptors: Some(7),
    };
    let after = BenchmarkResourceSnapshot {
        rss_bytes: Some(1_250_000),
        cpu_user_ms: Some(32),
        cpu_system_ms: Some(9),
        threads: Some(5),
        file_descriptors: Some(6),
    };
    let report = run_asr_suite(&ScriptedSampler::new(vec![before.clone(), after.clone()])).await;
    let markdown = report.to_markdown();
    log.record(report.to_json_pretty().expect("serialize benchmark report"));
    log.record(&markdown);

    let [run] = report.runs.as_slice() else {
        panic!("expected one ASR run, log={}", log.path.display());
    };
    assert_eq!(
        run.resources,
        BenchmarkResourceReport {
            before,
            after,
            delta: BenchmarkResourceDelta {
                rss_bytes: Some(250_000),
                cpu_user_ms: Some(12),
                cpu_system_ms: Some(4),
                threads: Some(2),
                file_descriptors: Some(-1),
            },
        },
        "log={}",
        log.path.display()
    );
    let row = markdown_row(&markdown, "asr")
        .unwrap_or_else(|| panic!("no ASR row in the summary, log={}", log.path.display()));
    // Columns: RSS delta, CPU delta (12 user + 4 system), threads, descriptors.
    assert!(
        row.ends_with("| 250000 | 16 | 2 | -1 |"),
        "unexpected resource columns in {row:?}, log={}",
        log.path.display()
    );
}

/// A measurement missing from either snapshot (a platform that cannot report
/// it) leaves that delta unavailable, shown as `-` in the Markdown summary,
/// instead of reporting a zero change that was never measured.
// Kills: benchmark.rs:1178 replace option_delta -> Option<i64> with Some(0)
#[tokio::test]
async fn resource_delta_is_unavailable_when_a_snapshot_lacks_the_measurement() {
    let mut log =
        TestLog::new("resource_delta_is_unavailable_when_a_snapshot_lacks_the_measurement");
    let before = BenchmarkResourceSnapshot {
        rss_bytes: Some(1_000_000),
        cpu_user_ms: Some(20),
        cpu_system_ms: None,
        threads: None,
        file_descriptors: Some(7),
    };
    let after = BenchmarkResourceSnapshot {
        rss_bytes: Some(1_004_096),
        cpu_user_ms: Some(26),
        cpu_system_ms: Some(9),
        threads: Some(4),
        file_descriptors: None,
    };
    let report = run_asr_suite(&ScriptedSampler::new(vec![before, after])).await;
    let markdown = report.to_markdown();
    log.record(report.to_json_pretty().expect("serialize benchmark report"));
    log.record(&markdown);

    let [run] = report.runs.as_slice() else {
        panic!("expected one ASR run, log={}", log.path.display());
    };
    assert_eq!(
        run.resources.delta,
        BenchmarkResourceDelta {
            rss_bytes: Some(4_096),
            cpu_user_ms: Some(6),
            cpu_system_ms: None,
            threads: None,
            file_descriptors: None,
        },
        "log={}",
        log.path.display()
    );
    let row = markdown_row(&markdown, "asr")
        .unwrap_or_else(|| panic!("no ASR row in the summary, log={}", log.path.display()));
    // CPU is user plus system time, so it is unavailable without system time.
    assert!(
        row.ends_with("| 4096 | - | - | - |"),
        "unexpected resource columns in {row:?}, log={}",
        log.path.display()
    );
}

// --- Benchmark: live process resources ---------------------------------------

/// The names of the measurements `snapshot` lacks.
#[cfg(target_os = "linux")]
fn missing_measurements(snapshot: &BenchmarkResourceSnapshot) -> Vec<&'static str> {
    [
        ("rss_bytes", snapshot.rss_bytes),
        ("cpu_user_ms", snapshot.cpu_user_ms),
        ("cpu_system_ms", snapshot.cpu_system_ms),
        ("threads", snapshot.threads),
        ("file_descriptors", snapshot.file_descriptors),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.is_none().then_some(name))
    .collect()
}

/// The live sampler measures this process ("Resource impact: RSS, CPU,
/// threads, file descriptors", Voice-Backend-System.md, Benchmark Harness):
/// RSS and CPU times come from `getrusage`, the thread count and the open
/// descriptors from `/proc`, all of which Linux always provides. Only presence
/// and bounds that hold for any running process are asserted, never volatile
/// values.
// Kills: benchmark.rs:1182 replace system_resource_snapshot with Default::default()
#[cfg(target_os = "linux")]
#[test]
fn system_sampler_measures_rss_cpu_threads_and_descriptors_on_linux() {
    let mut log = TestLog::new("system_sampler_measures_rss_cpu_threads_and_descriptors_on_linux");
    let snapshot = ah_voice::SystemBenchmarkResourceSampler.snapshot();
    log.record(format!("snapshot={snapshot:?}"));

    assert_eq!(
        missing_measurements(&snapshot),
        Vec::<&str>::new(),
        "snapshot={snapshot:?}, log={}",
        log.path.display()
    );
    // A running process has resident memory, at least one thread, and the
    // descriptor through which it lists its own descriptors.
    assert!(
        snapshot.rss_bytes.is_some_and(|bytes| bytes > 0)
            && snapshot.threads.is_some_and(|threads| threads >= 1)
            && snapshot.file_descriptors.is_some_and(|count| count >= 1),
        "snapshot={snapshot:?}, log={}",
        log.path.display()
    );
}

/// `BenchmarkMeasurementMode::System` preserves live process resource
/// snapshots: a system-mode run records measured snapshots before and after
/// its work, and so a delta for every resource.
// Kills: benchmark.rs:1182 replace system_resource_snapshot with Default::default()
#[cfg(target_os = "linux")]
#[tokio::test]
async fn system_measurement_mode_records_live_resource_snapshots_on_linux() {
    let mut log = TestLog::new("system_measurement_mode_records_live_resource_snapshots_on_linux");
    let report = ah_voice::run_voice_benchmark(
        &fixture_asr_voice_config(CASE_TEXT),
        &benchmark_config(vec![VoiceBenchmarkSuite::Asr]),
        VoiceBenchmarkOptions {
            measurement_mode: BenchmarkMeasurementMode::System,
        },
    )
    .await
    .expect("run the ASR benchmark suite in system mode");
    log.record(report.to_json_pretty().expect("serialize benchmark report"));

    assert_eq!(
        report.measurement_mode,
        BenchmarkMeasurementMode::System,
        "log={}",
        log.path.display()
    );
    let [run] = report.runs.as_slice() else {
        panic!("expected one ASR run, log={}", log.path.display());
    };
    let resources = &run.resources;
    assert_eq!(
        (
            missing_measurements(&resources.before),
            missing_measurements(&resources.after)
        ),
        (Vec::new(), Vec::new()),
        "before and after snapshots should be measured, log={}",
        log.path.display()
    );
    let delta = &resources.delta;
    assert!(
        [
            delta.rss_bytes,
            delta.cpu_user_ms,
            delta.cpu_system_ms,
            delta.threads,
            delta.file_descriptors,
        ]
        .iter()
        .all(Option::is_some),
        "every measured resource should have a delta, delta={delta:?}, log={}",
        log.path.display()
    );
}

// --- Real corpus report ------------------------------------------------------

/// Reference text of the real-corpus cases.
const CORPUS_REFERENCE: &str = "Harbor snapshot the AgentHarborFS workspace";

/// A corpus with one human-spoken case whose recording is `audio_file` under
/// the corpus root.
fn human_spoken_manifest(case_id: &str, audio_file: &str, sha256: &str) -> RealCorpusManifest {
    RealCorpusManifest {
        schema_version: 1,
        corpus_id: "benchmark-report-behaviour".to_string(),
        cases: vec![RealCorpusCase {
            id: case_id.to_string(),
            reference: CORPUS_REFERENCE.to_string(),
            phenomena: vec!["project_term_pronunciation".to_string()],
            recording_status: RealCorpusRecordingStatus::HumanSpoken,
            audio_file: Some(PathBuf::from(audio_file)),
            sha256: Some(sha256.to_string()),
            notes: None,
        }],
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// The row of a checked-in recording describes that audio: available, with the
/// duration decoded from the WAV and the BLAKE3 hash of the file, and no
/// unavailability reason.
// Kills: real_corpus.rs:186 delete ! in corpus_row
#[test]
fn real_corpus_row_describes_checked_in_recording() {
    let mut log = TestLog::new("real_corpus_row_describes_checked_in_recording");
    let root = tempfile::tempdir().expect("create real corpus root");
    // 8,000 samples at 16 kHz: half a second of audio.
    let wav = AudioRecorder::encode_wav(&[0.2; 8_000], 16_000).expect("encode recording WAV");
    std::fs::write(root.path().join("recording.wav"), &wav).expect("write recording WAV");
    let manifest = human_spoken_manifest("checked-in", "recording.wav", &sha256_hex(&wav));

    let report = manifest.report(root.path()).expect("build real corpus report");
    log.record(serde_json::to_string_pretty(&report).expect("serialize real corpus report"));

    assert_eq!(
        report.integrity.unavailable_cases,
        Vec::<String>::new(),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        report.benchmark_rows,
        [RealCorpusBenchmarkRow {
            case_id: "checked-in".to_string(),
            reference_len: CORPUS_REFERENCE.len(),
            audio_available: true,
            recording_status: RealCorpusRecordingStatus::HumanSpoken,
            duration_ms: Some(500),
            blake3: Some(blake3::hash(&wav).to_hex().to_string()),
            reason: None,
        }],
        "log={}",
        log.path.display()
    );
}

/// A case whose manifest names a recording that is not on disk is reported as
/// an unavailable row, and listed as an unavailable case: a missing recording
/// is a gap the report shows, not an error that withholds the report.
// Kills: real_corpus.rs:186 delete ! in corpus_row
#[test]
fn real_corpus_reports_missing_recording_as_unavailable_row() {
    let mut log = TestLog::new("real_corpus_reports_missing_recording_as_unavailable_row");
    let root = tempfile::tempdir().expect("create real corpus root");
    let manifest = human_spoken_manifest("missing-recording", "missing.wav", &"0".repeat(64));

    let report = manifest.report(root.path()).unwrap_or_else(|err| {
        log.record(format!("error={err}"));
        panic!(
            "a missing recording must not fail the report: {err}, log={}",
            log.path.display()
        )
    });
    log.record(serde_json::to_string_pretty(&report).expect("serialize real corpus report"));

    assert_eq!(
        report.integrity.unavailable_cases,
        ["missing-recording"],
        "log={}",
        log.path.display()
    );
    let [row] = report.benchmark_rows.as_slice() else {
        panic!("expected one corpus row, log={}", log.path.display());
    };
    assert_eq!(
        (
            row.case_id.as_str(),
            row.audio_available,
            row.duration_ms,
            row.blake3.as_deref()
        ),
        ("missing-recording", false, None, None),
        "log={}",
        log.path.display()
    );
    assert!(
        row.reason.as_deref().is_some_and(|reason| reason.contains("absent")),
        "the row should say the audio file is absent, row={row:?}, log={}",
        log.path.display()
    );
}

// --- TTS content adaptation: Markdown tables ---------------------------------

fn assert_spoken_adaptation(
    test_name: &str,
    input: &str,
    expected: &str,
    expected_rules: &[ContentAdaptationRule],
) {
    let mut log = TestLog::new(test_name);
    let adaptation = adapt_tts_content(input);
    log.record(format!("input={input:?}"));
    log.record(format!("adaptation={adaptation:?}"));

    assert_eq!(adaptation.text, expected, "log={}", log.path.display());
    assert_eq!(
        adaptation.rules_applied,
        expected_rules,
        "log={}",
        log.path.display()
    );
}

/// A Markdown table is spoken as a one-sentence summary ("Tables → Summarized",
/// Voice-Backend-System.md, TTS Content Adaptation) that counts the table's
/// own data rows, however far into the response the table starts; the prose
/// around it is spoken as written.
// Kills: content.rs:89 replace + with * in adapt_markdown_tables
#[test]
fn table_after_prose_paragraphs_is_summarized_with_its_own_row_count() {
    assert_spoken_adaptation(
        "table_after_prose_paragraphs_is_summarized_with_its_own_row_count",
        concat!(
            "Backend probe finished.\n",
            "\n",
            "Two backends were checked.\n",
            "\n",
            "| Backend | Status |\n",
            "| --- | --- |\n",
            "| piper | unavailable |\n",
            "\n",
            "Install piper to enable local speech.",
        ),
        concat!(
            "Backend probe finished.\n",
            "\n",
            "Two backends were checked.\n",
            "\n",
            "Table with 2 columns and 1 data row.\n",
            "\n",
            "Install piper to enable local speech.",
        ),
        &[ContentAdaptationRule::MarkdownTable],
    );
}

/// Each table of a response is summarized on its own, and the sentence after
/// the last table is still spoken.
// Kills: content.rs:89 replace + with * in adapt_markdown_tables
#[test]
fn each_table_is_summarized_separately_and_following_text_is_kept() {
    assert_spoken_adaptation(
        "each_table_is_summarized_separately_and_following_text_is_kept",
        concat!(
            "Backends:\n",
            "| Backend | Status |\n",
            "| --- | --- |\n",
            "| piper | unavailable |\n",
            "| fixture | available |\n",
            "Models:\n",
            "| Model | Size |\n",
            "| --- | --- |\n",
            "| tiny | 75 MB |\n",
            "Run ah voice models to fetch more.",
        ),
        concat!(
            "Backends:\n",
            "Table with 2 columns and 2 data rows.\n",
            "Models:\n",
            "Table with 2 columns and 1 data row.\n",
            "Run ah voice models to fetch more.",
        ),
        &[
            ContentAdaptationRule::MarkdownTable,
            ContentAdaptationRule::MarkdownTable,
        ],
    );
}
