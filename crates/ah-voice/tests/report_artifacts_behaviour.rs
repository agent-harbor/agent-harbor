// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour of the voice reports and evidence artifacts that the golden tests leave open: the
//! benchmark report's JSON is machine-readable, parses back to the same report and is what the
//! JSON artifact holds; the pipeline suite names the TTS backend it could not run with; the
//! resource budget measures a full local manager call only when the config selects an available
//! ASR and an available TTS backend, and its Markdown summary gives a phase's CPU delta as user
//! plus system time; and the synthetic fixture evidence's aggregate hash is a BLAKE3 digest over
//! the manifest id, the TTS backend id and the generated artifacts. These tests were added to
//! kill surviving cargo-mutants mutants in the `benchmark`, `resource_budget` and `synthetic`
//! modules.

use ah_voice::backend::TtsOptions;
use ah_voice::{
    AudioOutput, BackendAvailability, BenchmarkMeasurementMode, BenchmarkResourceSampler,
    BenchmarkResourceSnapshot, FixedBenchmarkResourceSampler, FixtureRunEvidence,
    FixtureTtsBackend, SyntheticVoiceManifest, SyntheticVoicePhrase, SyntheticVoicePhraseCategory,
    TtsBackend, TtsCapabilities, VoiceBenchmarkCase, VoiceBenchmarkConfig, VoiceBenchmarkOptions,
    VoiceBenchmarkReport, VoiceBenchmarkSuite, VoiceConfig, VoiceResourceBudgetOptions,
    VoiceResourceBudgetPhase, VoiceResourceBudgetPhaseReport, VoiceResourceBudgetReport,
    generate_synthetic_voice_fixtures, run_voice_benchmark_with_sampler,
    run_voice_resource_budget_with_sampler,
};
use async_trait::async_trait;
use std::cell::Cell;
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-report-artifacts");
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

// --- Benchmark report ---------------------------------------------------------------------------

/// Reference text of the benchmark case; it contains both configured domain terms.
const CASE_TEXT: &str = "AgentHarborFS checks WebUI";

/// Id of a TTS backend that no `voice.backends.tts` entry declares.
const UNCONFIGURED_TTS_ID: &str = "unconfigured-tts";

/// The fixture-only voice config, with a fixture ASR backend that hears [`CASE_TEXT`] exactly.
fn fixture_voice_config() -> VoiceConfig {
    VoiceConfig::from_toml_str(&format!(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"
default_tts = "fixture-tts"
default_vad = "fixture-vad"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
transcript = "{CASE_TEXT}"

[[voice.backends.tts]]
id = "fixture-tts"
kind = "fixture"

[[voice.backends.vad]]
id = "fixture-vad"
kind = "fixture"
"#
    ))
    .expect("parse the fixture voice config")
}

/// A one-case benchmark over [`CASE_TEXT`] running `suites`.
fn benchmark_config(suites: Vec<VoiceBenchmarkSuite>) -> VoiceBenchmarkConfig {
    VoiceBenchmarkConfig {
        config_id: "report-artifacts".to_string(),
        sample_rate_hz: 16_000,
        suites,
        domain_terms: vec!["AgentHarborFS".to_string(), "WebUI".to_string()],
        cases: vec![VoiceBenchmarkCase {
            id: "agentharborfs-webui".to_string(),
            text: CASE_TEXT.to_string(),
        }],
    }
}

fn deterministic_benchmark_options() -> VoiceBenchmarkOptions {
    VoiceBenchmarkOptions {
        measurement_mode: BenchmarkMeasurementMode::Deterministic,
    }
}

/// "Reports should be machine-readable JSON plus a compact Markdown summary"
/// (Voice-Backend-System.md, Benchmark Harness). The report's pretty JSON parses back to the same
/// report, every suite's metrics included, and `write_artifacts` writes that JSON and the Markdown
/// summary, creating the directories they go in.
// Kills: benchmark.rs:327 replace VoiceBenchmarkReport::to_json_pretty with Ok("xyzzy".into())
#[tokio::test]
async fn benchmark_report_json_parses_back_to_the_report_and_is_the_json_artifact() {
    let mut log =
        TestLog::new("benchmark_report_json_parses_back_to_the_report_and_is_the_json_artifact");
    let report = run_voice_benchmark_with_sampler(
        &fixture_voice_config(),
        &benchmark_config(vec![
            VoiceBenchmarkSuite::Asr,
            VoiceBenchmarkSuite::Tts,
            VoiceBenchmarkSuite::Vad,
            VoiceBenchmarkSuite::Pipeline,
        ]),
        deterministic_benchmark_options(),
        &FixedBenchmarkResourceSampler::deterministic(),
    )
    .await
    .expect("run every benchmark suite");
    let json = report.to_json_pretty().expect("serialize the benchmark report");
    log.record(&json);

    assert_eq!(
        report.runs.len(),
        4,
        "one run per suite, log={}",
        log.path.display()
    );
    let parsed: VoiceBenchmarkReport = serde_json::from_str(&json).unwrap_or_else(|err| {
        panic!(
            "the benchmark report JSON must be machine-readable: {err}, log={}",
            log.path.display()
        )
    });
    assert_eq!(
        parsed,
        report,
        "the JSON must parse back to the same report, log={}",
        log.path.display()
    );
    assert!(
        json.lines().count() > 1,
        "pretty JSON spans several lines, log={}",
        log.path.display()
    );

    let out_dir = tempfile::tempdir().expect("create the benchmark artifact dir");
    let json_path = out_dir.path().join("json").join("voice-bench.json");
    let markdown_path = out_dir.path().join("markdown").join("voice-bench.md");
    report
        .write_artifacts(&json_path, &markdown_path)
        .expect("write the benchmark artifacts");
    let written_json = std::fs::read_to_string(&json_path).expect("read the JSON artifact");
    let written_markdown =
        std::fs::read_to_string(&markdown_path).expect("read the Markdown artifact");
    log.record(&written_markdown);

    let from_artifact: VoiceBenchmarkReport =
        serde_json::from_str(&written_json).unwrap_or_else(|err| {
            panic!(
                "the JSON artifact must be machine-readable: {err}, log={}",
                log.path.display()
            )
        });
    assert_eq!(
        from_artifact,
        report,
        "the JSON artifact must hold the report, log={}",
        log.path.display()
    );
    assert_eq!(
        written_markdown,
        report.to_markdown(),
        "the Markdown artifact must hold the report's summary, log={}",
        log.path.display()
    );
}

/// Unavailable backends are reported, not silently passed: when the TTS backend the pipeline
/// selects cannot be built (here, no `voice.backends.tts` entry declares it), the pipeline run is
/// reported unavailable, neither measured nor failed, with a reason that names that backend.
// Kills: benchmark.rs:1044 replace unavailable_reason_tts -> String with String::new()
#[tokio::test]
async fn pipeline_suite_names_the_tts_backend_it_could_not_build() {
    let mut log = TestLog::new("pipeline_suite_names_the_tts_backend_it_could_not_build");
    let mut voice_config = fixture_voice_config();
    // `VoiceConfig::from_toml_str` refuses an undeclared default, but a config built or changed in
    // code can select one, and the benchmark runs any `VoiceConfig`.
    voice_config.pipeline.default_tts = Some(UNCONFIGURED_TTS_ID.to_string());
    let report = run_voice_benchmark_with_sampler(
        &voice_config,
        &benchmark_config(vec![VoiceBenchmarkSuite::Pipeline]),
        deterministic_benchmark_options(),
        &FixedBenchmarkResourceSampler::deterministic(),
    )
    .await
    .expect("run the pipeline benchmark suite");
    log.record(format!("report={report:#?}"));

    let [run] = report.runs.as_slice() else {
        panic!("expected one pipeline run, log={}", log.path.display());
    };
    assert_eq!(
        run.suite,
        VoiceBenchmarkSuite::Pipeline,
        "log={}",
        log.path.display()
    );
    assert_eq!(
        (&run.latency, &run.error),
        (&None, &None),
        "an unavailable pipeline is neither measured nor failed, log={}",
        log.path.display()
    );
    let BackendAvailability::Unavailable { reason } = &run.availability else {
        panic!(
            "the pipeline cannot run without its TTS backend: {:?}, log={}",
            run.availability,
            log.path.display()
        );
    };
    assert!(
        reason.contains(UNCONFIGURED_TTS_ID),
        "the unavailability reason must name the TTS backend, reason={reason:?}, log={}",
        log.path.display()
    );
}

// --- Resource budget ----------------------------------------------------------------------------

fn deterministic_budget_options() -> VoiceResourceBudgetOptions {
    VoiceResourceBudgetOptions {
        measurement_mode: BenchmarkMeasurementMode::Deterministic,
    }
}

/// Resource sampler whose every snapshot is one fixed step past the previous one: 8,192 bytes
/// more RSS, 12 ms more user and 4 ms more system CPU time, one more thread and two more open
/// file descriptors. A phase measured between two consecutive snapshots changes by one step.
#[derive(Default)]
struct SteppingSampler {
    calls: Cell<u64>,
}

impl BenchmarkResourceSampler for SteppingSampler {
    fn snapshot(&self) -> BenchmarkResourceSnapshot {
        let step = self.calls.get();
        self.calls.set(step + 1);
        BenchmarkResourceSnapshot {
            rss_bytes: Some(1_000_000 + step * 8_192),
            cpu_user_ms: Some(20 + step * 12),
            cpu_system_ms: Some(5 + step * 4),
            threads: Some(3 + step),
            file_descriptors: Some(7 + step * 2),
        }
    }
}

/// The trimmed cells of the Markdown phase-delta row of the phase with id `phase_id`, in column
/// order: phase, availability, RSS delta, CPU delta ms, thread delta, FD delta, budget note.
fn budget_phase_cells<'a>(markdown: &'a str, phase_id: &str) -> Option<Vec<&'a str>> {
    let prefix = format!("| `{phase_id}` |");
    let row = markdown.lines().find(|line| line.starts_with(&prefix))?;
    Some(row.trim_matches('|').split('|').map(str::trim).collect())
}

/// The budget report's entry for `phase`.
fn phase_report<'a>(
    report: &'a VoiceResourceBudgetReport,
    phase: VoiceResourceBudgetPhase,
    log: &TestLog,
) -> &'a VoiceResourceBudgetPhaseReport {
    report
        .phases
        .iter()
        .find(|candidate| candidate.phase == phase)
        .unwrap_or_else(|| {
            panic!(
                "the budget report has no {phase} phase, log={}",
                log.path.display()
            )
        })
}

/// Each budget phase is measured between a snapshot taken before its work and one taken after.
/// The Markdown summary that `ah voice budget` writes next to the JSON report gives each phase's
/// deltas, with CPU as the user plus the system time the phase took, as in the benchmark report.
// Kills: resource_budget.rs:246 replace + with - in VoiceResourceBudgetReport::to_markdown
#[tokio::test]
async fn budget_markdown_cpu_delta_is_user_plus_system_time() {
    let mut log = TestLog::new("budget_markdown_cpu_delta_is_user_plus_system_time");
    let report = run_voice_resource_budget_with_sampler(
        &VoiceConfig::fixture_defaults(),
        deterministic_budget_options(),
        &SteppingSampler::default(),
    )
    .await
    .expect("run the fixture resource budget");
    let markdown = report.to_markdown();
    log.record(format!("report={report:#?}"));
    log.record(&markdown);

    assert_eq!(
        report.phases.len(),
        7,
        "every budget phase is reported, log={}",
        log.path.display()
    );
    for phase in &report.phases {
        let id = phase.phase.to_string();
        assert_eq!(
            phase.availability,
            BackendAvailability::Available,
            "fixture phase {id} should run, log={}",
            log.path.display()
        );
        // One sampler step: 12 ms of user and 4 ms of system CPU time.
        assert_eq!(
            (
                phase.resources.delta.cpu_user_ms,
                phase.resources.delta.cpu_system_ms
            ),
            (Some(12), Some(4)),
            "phase {id}, log={}",
            log.path.display()
        );
        let cells = budget_phase_cells(&markdown, &id).unwrap_or_else(|| {
            panic!("no Markdown row for phase {id}, log={}", log.path.display())
        });
        // RSS, CPU (12 ms user + 4 ms system), thread and descriptor deltas.
        assert_eq!(
            cells.get(2..6),
            Some(&["8192", "16", "1", "2"][..]),
            "phase {id}: unexpected delta columns in {cells:?}, log={}",
            log.path.display()
        );
    }
}

/// A voice config that selects the fixture ASR backend and no TTS backend, as
/// `ah voice budget --config` reads it.
fn asr_only_voice_config() -> VoiceConfig {
    VoiceConfig::from_toml_str(
        r#"
[voice]
enabled = true

[voice.pipeline]
default_asr = "fixture-asr"

[[voice.backends.asr]]
id = "fixture-asr"
kind = "fixture"
"#,
    )
    .expect("parse the ASR-only voice config")
}

/// The full local manager call composes ASR and TTS (it transcribes the user's turns and speaks
/// the manager's replies), so the budget measures it only when the config selects an available
/// ASR and an available TTS backend. With no TTS backend selected, the call phase is reported
/// unavailable, like the TTS-loaded phase, while the selected ASR backend is still measured.
// Kills: resource_budget.rs:120 replace && with || in VoiceBackendHealthReport::selected_available
// Kills: resource_budget.rs:614 replace || with && in measure_full_manager_call
#[tokio::test]
async fn budget_does_not_measure_a_full_manager_call_without_a_selected_tts_backend() {
    let mut log =
        TestLog::new("budget_does_not_measure_a_full_manager_call_without_a_selected_tts_backend");
    let report = run_voice_resource_budget_with_sampler(
        &asr_only_voice_config(),
        deterministic_budget_options(),
        &FixedBenchmarkResourceSampler::deterministic(),
    )
    .await
    .expect("run the ASR-only resource budget");
    log.record(format!("report={report:#?}"));
    log.record(report.to_markdown());

    assert_eq!(
        report.health.selected_tts,
        None,
        "the config selects no TTS backend, log={}",
        log.path.display()
    );
    let asr_loaded = phase_report(&report, VoiceResourceBudgetPhase::AsrLoaded, &log);
    assert_eq!(
        asr_loaded.availability,
        BackendAvailability::Available,
        "the selected fixture ASR backend is measured, log={}",
        log.path.display()
    );
    for phase in [
        VoiceResourceBudgetPhase::TtsLoaded,
        VoiceResourceBudgetPhase::FullLocalManagerCall,
    ] {
        let availability = &phase_report(&report, phase, &log).availability;
        assert!(
            matches!(
                availability,
                BackendAvailability::Unavailable { reason } if reason.contains("TTS")
            ),
            "phase {phase} needs a selected TTS backend and must be reported unavailable, \
             availability={availability:?}, log={}",
            log.path.display()
        );
    }
}

// --- Synthetic fixture evidence -----------------------------------------------------------------

/// Sample rate of the evidence manifests.
const EVIDENCE_SAMPLE_RATE_HZ: u32 = 16_000;
/// Spoken text of the one-phrase evidence manifests.
const KICKOFF_TEXT: &str = "Start a manager task to review the WebUI failures.";
/// Another kickoff phrase, which changes the generated artifact.
const OTHER_KICKOFF_TEXT: &str = "Kick off an AgentHarborFS repair task for the ZFS workspace.";

/// A manifest with one manager-kickoff phrase speaking `text`.
fn kickoff_manifest(manifest_id: &str, text: &str) -> SyntheticVoiceManifest {
    SyntheticVoiceManifest::new(
        manifest_id,
        EVIDENCE_SAMPLE_RATE_HZ,
        vec![SyntheticVoicePhrase::new(
            "manager-kickoff",
            text,
            SyntheticVoicePhraseCategory::ManagerTaskKickoff,
        )],
    )
}

/// Generate `manifest` through `tts` into a fresh directory and return the evidence.
async fn generate_evidence(
    manifest: &SyntheticVoiceManifest,
    tts: &dyn TtsBackend,
) -> FixtureRunEvidence {
    let output_dir = tempfile::tempdir().expect("create a fixture output dir");
    generate_synthetic_voice_fixtures(manifest, tts, output_dir.path())
        .await
        .expect("generate the synthetic voice fixtures")
}

/// Whether `hash` is a BLAKE3 digest in lowercase hex: 32 bytes, 64 hex digits.
fn is_blake3_hex_digest(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The fixture TTS backend under another backend id. It synthesizes the same audio, so evidence
/// generated through it differs from the fixture backend's only in the backend id.
struct RelabelledFixtureTts {
    id: &'static str,
    inner: FixtureTtsBackend,
}

#[async_trait]
impl TtsBackend for RelabelledFixtureTts {
    fn id(&self) -> &str {
        self.id
    }

    fn capabilities(&self) -> TtsCapabilities {
        TtsCapabilities {
            backend_id: self.id.to_string(),
            ..self.inner.capabilities()
        }
    }

    async fn synthesize(&self, text: &str, options: TtsOptions) -> ah_voice::Result<AudioOutput> {
        let audio = self.inner.synthesize(text, options).await?;
        Ok(AudioOutput {
            backend_id: self.id.to_string(),
            ..audio
        })
    }
}

/// The evidence's `hash_algorithm` is the "content hash algorithm used by artifact and aggregate
/// hashes": the aggregate hash is a BLAKE3 digest in hex, and generating the same manifest
/// through the same backend again gives the same aggregate hash.
// Kills: synthetic.rs:365 replace aggregate_hash -> String with "xyzzy".into()
#[tokio::test]
async fn fixture_evidence_aggregate_hash_is_a_stable_blake3_hex_digest() {
    let mut log = TestLog::new("fixture_evidence_aggregate_hash_is_a_stable_blake3_hex_digest");
    let manifest = kickoff_manifest("report-artifacts-evidence", KICKOFF_TEXT);
    let first = generate_evidence(&manifest, &FixtureTtsBackend::default()).await;
    let second = generate_evidence(&manifest, &FixtureTtsBackend::default()).await;
    log.record(format!("first={first:#?}"));
    log.record(format!("second aggregate_hash={}", second.aggregate_hash));

    assert_eq!(first.hash_algorithm, "blake3", "log={}", log.path.display());
    assert!(
        is_blake3_hex_digest(&first.aggregate_hash),
        "aggregate hash {:?} is not a BLAKE3 hex digest, log={}",
        first.aggregate_hash,
        log.path.display()
    );
    assert_eq!(
        second.aggregate_hash,
        first.aggregate_hash,
        "the aggregate hash must be deterministic, log={}",
        log.path.display()
    );
}

/// The aggregate hash is "over manifest id, backend id, and artifact hashes"
/// (`FixtureRunEvidence::aggregate_hash`): evidence that differs only in its manifest id, only in
/// the TTS backend that synthesized the same audio, or only in a generated artifact has another
/// aggregate hash, so the hash identifies one fixture set.
// Kills: synthetic.rs:365 replace aggregate_hash -> String with "xyzzy".into()
#[tokio::test]
async fn fixture_evidence_aggregate_hash_covers_manifest_id_backend_id_and_artifacts() {
    let mut log =
        TestLog::new("fixture_evidence_aggregate_hash_covers_manifest_id_backend_id_and_artifacts");
    let fixture_tts = FixtureTtsBackend::default();
    let relabelled_tts = RelabelledFixtureTts {
        id: "relabelled-fixture-tts",
        inner: FixtureTtsBackend::default(),
    };
    let base =
        generate_evidence(&kickoff_manifest("evidence-v1", KICKOFF_TEXT), &fixture_tts).await;
    let other_manifest_id =
        generate_evidence(&kickoff_manifest("evidence-v2", KICKOFF_TEXT), &fixture_tts).await;
    let other_backend = generate_evidence(
        &kickoff_manifest("evidence-v1", KICKOFF_TEXT),
        &relabelled_tts,
    )
    .await;
    let other_artifact = generate_evidence(
        &kickoff_manifest("evidence-v1", OTHER_KICKOFF_TEXT),
        &fixture_tts,
    )
    .await;
    let variants = [
        ("manifest id", &other_manifest_id),
        ("TTS backend id", &other_backend),
        ("artifact", &other_artifact),
    ];
    log.record(format!("base={base:#?}"));
    for (input, variant) in variants {
        log.record(format!("other {input}={variant:#?}"));
    }

    // Each variant changes exactly one input of the aggregate hash.
    assert_eq!(
        (
            other_manifest_id.manifest_id.as_str(),
            &other_manifest_id.artifacts
        ),
        ("evidence-v2", &base.artifacts),
        "log={}",
        log.path.display()
    );
    assert_eq!(
        (
            other_backend.tts_backend_id.as_str(),
            &other_backend.artifacts
        ),
        ("relabelled-fixture-tts", &base.artifacts),
        "the relabelled backend must synthesize the same artifacts, log={}",
        log.path.display()
    );
    assert_ne!(
        other_artifact.artifacts,
        base.artifacts,
        "log={}",
        log.path.display()
    );
    for (input, variant) in variants {
        assert_ne!(
            variant.aggregate_hash,
            base.aggregate_hash,
            "changing only the {input} must change the aggregate hash, log={}",
            log.path.display()
        );
    }
}
