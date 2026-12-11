// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable, fail-closed runner for the tracked TLA+ supervision model.
//!
//! Model checking is deliberately a library operation. The CLI and the test
//! suite share this implementation so an expected-failure control cannot be
//! weakened by a second invocation path.

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const TLA2TOOLS_VERSION: &str = "1.7.2";
pub const TLA2TOOLS_SHA256: &str =
    "fa18543e44ed5974a85bd2c60c0dc16620ae117680ea8e693d2691999ed90b22";

const MODEL_RELATIVE_PATH: &str =
    "specs/Public/Formal/Agent-Session-Supervision/AgentSessionSupervision.tla";
const FORMAL_RELATIVE_DIR: &str = "specs/Public/Formal/Agent-Session-Supervision";

/// How many TLC processes the suite runs at once.
///
/// Four, derived rather than picked: the twenty tracked cases sum to about 41s
/// of single-worker TLC, and `SafetyOnly` alone is 14.8s of that, so a fifth
/// concurrent JVM cannot pull the wall below the heaviest single model
/// (41/4 = 10.3s is already under it). Running more would only take cores from
/// the rest of the test suite for no gain.
const MODEL_SUITE_CONCURRENCY: usize = 4;

const TOOL_ERROR_MARKERS: &[&str] = &[
    "Exception in thread",
    "Could not find or load main class",
    "Unable to access jarfile",
    "Parsing or semantic analysis failed",
    "TLC threw an unexpected exception",
    "java.lang.",
];

/// Required outcome for a tracked configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedModelOutcome {
    Success,
    InvariantViolation { property: &'static str },
    TemporalViolation { property: &'static str },
}

/// One positive model or expected-failure mutation control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCase {
    pub config: &'static str,
    pub expected: ExpectedModelOutcome,
}

/// The complete M0 suite. Additions are intentionally explicit: a new `.cfg`
/// file that is not included here is rejected by the repository-level test.
#[derive(Debug, Clone, Copy)]
pub struct ModelSuite;

impl ModelSuite {
    pub const CASES: [ModelCase; 20] = [
        ModelCase {
            config: "AgentSessionSupervision.cfg",
            expected: ExpectedModelOutcome::Success,
        },
        ModelCase {
            config: "SafetyOnly.cfg",
            expected: ExpectedModelOutcome::Success,
        },
        ModelCase {
            config: "ContinuationLiveness.cfg",
            expected: ExpectedModelOutcome::Success,
        },
        ModelCase {
            config: "CombinedFair.cfg",
            expected: ExpectedModelOutcome::Success,
        },
        ModelCase {
            config: "PostForkCleanup.cfg",
            expected: ExpectedModelOutcome::Success,
        },
        ModelCase {
            config: "NegativeFalseCompletion.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "NoFalseCompletion",
            },
        },
        ModelCase {
            config: "NegativeStaleEpoch.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "NoUnauthorizedOutputAccepted",
            },
        },
        ModelCase {
            config: "NegativeMissingIntent.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "NoResourceWithoutIntent",
            },
        },
        ModelCase {
            config: "NegativePrematureCleanup.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "NoPrematureRelease",
            },
        },
        ModelCase {
            config: "NegativeNoHealing.cfg",
            expected: ExpectedModelOutcome::TemporalViolation {
                property: "EventuallyContinuity",
            },
        },
        ModelCase {
            config: "NegativeUnauthorizedAgentExpansion.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "NoUnauthorizedContinuation",
            },
        },
        ModelCase {
            config: "NegativeDuplicateChild.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "ForkCreatesAtMostOneChild",
            },
        },
        ModelCase {
            config: "NegativeParentMutation.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "ForkPreservesParent",
            },
        },
        ModelCase {
            config: "NegativePrematureAssignmentRetirement.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "NoPrematureAssignmentRetirement",
            },
        },
        ModelCase {
            config: "NegativeFencedExecutionCleanup.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "ConfirmedAssignmentAbsenceHasNoExtantExecution",
            },
        },
        ModelCase {
            config: "NegativeUnfencedTarget.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "ProfileTransitionFencesSource",
            },
        },
        ModelCase {
            config: "NegativeFenceBeforeIntent.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "TargetIntentBeforeSourcePreparation",
            },
        },
        ModelCase {
            config: "NegativeUnverifiedTarget.cfg",
            expected: ExpectedModelOutcome::InvariantViolation {
                property: "TargetVerifiedBeforeAdoption",
            },
        },
        ModelCase {
            config: "NegativeChildNoRecovery.cfg",
            expected: ExpectedModelOutcome::TemporalViolation {
                property: "EventuallyAllOpenObligationsProgress",
            },
        },
        ModelCase {
            config: "NegativeTargetLeak.cfg",
            expected: ExpectedModelOutcome::TemporalViolation {
                property: "EventuallyTerminalObligationsClean",
            },
        },
    ];
}

/// Machine-readable evidence for one TLC invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCaseReport {
    pub config: String,
    pub config_sha256: String,
    pub expected_outcome: String,
    pub observed_outcome: String,
    pub generated_states: Option<u64>,
    pub distinct_states: Option<u64>,
    pub exit_code: Option<i32>,
    pub log_path: PathBuf,
}

/// Hash-anchored evidence for the complete positive and mutation-control run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCheckReport {
    pub tla2tools_version: String,
    pub tla2tools_sha256: String,
    pub model_sha256: String,
    pub evidence_root: PathBuf,
    pub cases: Vec<ModelCaseReport>,
}

/// Run every tracked positive and expected-failure model configuration.
///
/// `evidence_root`, when supplied, must be on native storage. When omitted a
/// unique persistent directory is allocated under the OS native temporary
/// directory. Each case also receives isolated Java and TLC state directories
/// so concurrent invocations cannot race on extracted standard modules.
pub fn run_model_suite(
    repository_root: impl AsRef<Path>,
    evidence_root: Option<&Path>,
) -> Result<ModelCheckReport> {
    let repository_root = repository_root.as_ref();
    let formal_dir = repository_root.join(FORMAL_RELATIVE_DIR);
    let model_path = repository_root.join(MODEL_RELATIVE_PATH);
    let jar_path = required_path_from_env("AH_TLA2TOOLS_JAR")?;
    let java = std::env::var_os("AH_TLA_JAVA").unwrap_or_else(|| OsString::from("java"));

    let jar_hash = sha256_file(&jar_path)
        .with_context(|| format!("hash pinned TLA+ Tools jar at {}", jar_path.display()))?;
    if jar_hash != TLA2TOOLS_SHA256 {
        bail!(
            "TLA+ Tools jar hash mismatch for {}: expected {}, found {}",
            jar_path.display(),
            TLA2TOOLS_SHA256,
            jar_hash
        );
    }
    let model_hash = sha256_file(&model_path)
        .with_context(|| format!("hash supervision model at {}", model_path.display()))?;
    let evidence_root = match evidence_root {
        Some(path) => {
            fs::create_dir_all(path)
                .with_context(|| format!("create evidence directory {}", path.display()))?;
            path.to_path_buf()
        }
        None => create_unique_native_directory("ah-session-supervision-tlc-evidence")?,
    };

    // The tracked cases are independent: each gets its own evidence directory,
    // its own Java temp directory (which is where TLC unpacks the standard
    // modules it needs) and its own TLC metadir, and TLC only ever reads the
    // model and the config out of `formal_dir`. Running them one after another
    // therefore cost the SUM of all twenty — 41s measured on a 24-core box,
    // against the test suite's 60s per-test budget, which is why the assurance
    // gate reported a timeout instead of a result. Spread across threads the
    // wall is the heaviest single model (14.8s) rather than the sum, and that
    // is the only bound that survives new controls being registered — which
    // they will be, since the count is asserted and every new `.cfg` has to be
    // added here.
    //
    // Results are collected by index so the report preserves the declared case
    // order, and the first failure in that order is the one returned: an
    // expected-failure control that stops failing must be reported as itself,
    // not as whichever thread happened to finish first.
    let slots: Vec<Mutex<Option<Result<ModelCaseReport>>>> =
        ModelSuite::CASES.iter().map(|_| Mutex::new(None)).collect();
    let next_case = AtomicUsize::new(0);
    let worker_count = MODEL_SUITE_CONCURRENCY.min(ModelSuite::CASES.len()).max(1);
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    let index = next_case.fetch_add(1, Ordering::Relaxed);
                    let Some(case) = ModelSuite::CASES.get(index) else {
                        break;
                    };
                    let outcome = run_case(
                        &java,
                        &jar_path,
                        &formal_dir,
                        &model_path,
                        &evidence_root,
                        *case,
                    );
                    *slots[index].lock().expect("model case slot poisoned") = Some(outcome);
                }
            });
        }
    });
    let mut cases = Vec::with_capacity(ModelSuite::CASES.len());
    for (index, slot) in slots.into_iter().enumerate() {
        let outcome = slot.into_inner().expect("model case slot poisoned").with_context(|| {
            format!(
                "model case {} was never run",
                ModelSuite::CASES[index].config
            )
        })?;
        cases.push(outcome?);
    }

    let report = ModelCheckReport {
        tla2tools_version: TLA2TOOLS_VERSION.to_string(),
        tla2tools_sha256: jar_hash,
        model_sha256: model_hash,
        evidence_root: evidence_root.clone(),
        cases,
    };
    let report_path = evidence_root.join("model-check-report.json");
    let encoded = serde_json::to_vec_pretty(&report).context("encode model-check report")?;
    fs::write(&report_path, encoded)
        .with_context(|| format!("write model-check report to {}", report_path.display()))?;
    Ok(report)
}

fn run_case(
    java: &OsString,
    jar_path: &Path,
    formal_dir: &Path,
    model_path: &Path,
    evidence_root: &Path,
    case: ModelCase,
) -> Result<ModelCaseReport> {
    let stem = case.config.trim_end_matches(".cfg");
    let case_root = create_unique_child_directory(evidence_root, stem)?;
    let java_tmp = case_root.join("java-tmp");
    let tlc_state = case_root.join("tlc-state");
    fs::create_dir_all(&java_tmp).context("create isolated Java temp directory")?;
    fs::create_dir_all(&tlc_state).context("create isolated TLC state directory")?;

    let config_path = formal_dir.join(case.config);
    let config_document = fs::read_to_string(&config_path)
        .with_context(|| format!("read TLC config at {}", config_path.display()))?;
    let config_hash = sha256_file(&config_path)
        .with_context(|| format!("hash TLC config at {}", config_path.display()))?;
    let output = Command::new(java)
        .arg(format!("-Djava.io.tmpdir={}", java_tmp.display()))
        .arg("-cp")
        .arg(jar_path)
        .arg("tlc2.TLC")
        .arg("-workers")
        .arg("1")
        .arg("-metadir")
        .arg(&tlc_state)
        .arg("-config")
        .arg(case.config)
        .arg(model_path.file_name().ok_or_else(|| anyhow!("model path has no filename"))?)
        .current_dir(formal_dir)
        .reliable_output()
        .with_context(|| format!("launch pinned TLC for {} using {:?}", case.config, java))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = combined_output(&output);
    let log_path = case_root.join(format!("{stem}.log"));
    fs::write(
        &log_path,
        format!(
            "tla2tools_version={TLA2TOOLS_VERSION}\n\
             tla2tools_sha256={TLA2TOOLS_SHA256}\n\
             config={}\n\
             config_sha256={}\n\
             exit_code={:?}\n\
             --- stdout/stderr ---\n{}",
            case.config,
            config_hash,
            output.status.code(),
            combined
        ),
    )
    .with_context(|| format!("write TLC log to {}", log_path.display()))?;

    let (generated_states, distinct_states) = validate_case_outcome(
        case,
        output.status.code(),
        &stdout,
        &stderr,
        &config_document,
        &log_path,
    )?;
    let observed_outcome = match case.expected {
        ExpectedModelOutcome::Success => "success".to_string(),
        ExpectedModelOutcome::InvariantViolation { property } => {
            format!("expected invariant violation: {property}")
        }
        ExpectedModelOutcome::TemporalViolation { property } => {
            format!("expected temporal violation: {property}")
        }
    };
    Ok(ModelCaseReport {
        config: case.config.to_string(),
        config_sha256: config_hash,
        expected_outcome: expected_outcome_label(case.expected),
        observed_outcome,
        generated_states,
        distinct_states,
        exit_code: output.status.code(),
        log_path,
    })
}

fn validate_case_outcome(
    case: ModelCase,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    config_document: &str,
    log_path: &Path,
) -> Result<(Option<u64>, Option<u64>)> {
    let log_size = fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
    let failure = |detail: &str| {
        anyhow!(
            "TLC outcome validation failed for {}: {detail}; log={} bytes={log_size}",
            case.config,
            log_path.display()
        )
    };

    if !stderr.trim().is_empty() {
        return Err(failure("unexpected stderr output"));
    }
    if !stdout.starts_with("TLC2 Version ") {
        return Err(failure("missing TLC version banner"));
    }
    for marker in [
        "Running breadth-first search Model-Checking",
        "Computing initial states...",
        "Finished computing initial states:",
    ] {
        if !stdout.contains(marker) {
            return Err(failure(&format!("missing model-check marker {marker:?}")));
        }
    }
    if !stdout.lines().any(|line| line.starts_with("Finished in ")) {
        return Err(failure("missing TLC completion timing"));
    }
    if let Some(marker) = TOOL_ERROR_MARKERS.iter().find(|marker| stdout.contains(**marker)) {
        bail!(
            "TLC tool failure for {} ({marker}); log={} bytes={log_size}",
            case.config,
            log_path.display()
        );
    }

    let statistics = parse_final_state_statistics(stdout)
        .ok_or_else(|| failure("missing canonical final state statistics"))?;
    if statistics.0 == 0 || statistics.1 == 0 {
        return Err(failure("TLC explored no states"));
    }
    let error_lines: Vec<_> = stdout.lines().filter(|line| line.starts_with("Error:")).collect();

    match case.expected {
        ExpectedModelOutcome::Success => {
            if exit_code != Some(0) {
                return Err(failure(&format!(
                    "success used exit code {exit_code:?}, expected 0"
                )));
            }
            if !has_exactly_one_line(stdout, "Model checking completed. No error has been found.") {
                return Err(failure("missing or duplicate canonical success marker"));
            }
            if !error_lines.is_empty() {
                return Err(failure("success output contains an error record"));
            }
        }
        ExpectedModelOutcome::InvariantViolation { property } => {
            if exit_code != Some(12) {
                return Err(failure(&format!(
                    "invariant violation used exit code {exit_code:?}, expected 12"
                )));
            }
            ensure_config_declares(config_document, "INVARIANTS", property, &failure)?;
            let violation = format!("Error: Invariant {property} is violated.");
            let trace = "Error: The behavior up to this point is:";
            if error_lines != [violation.as_str(), trace] {
                return Err(failure(
                    "output is not the exact canonical invariant violation",
                ));
            }
            if !has_state_trace(stdout) {
                return Err(failure("invariant violation has no state trace"));
            }
        }
        ExpectedModelOutcome::TemporalViolation { property } => {
            if exit_code != Some(13) {
                return Err(failure(&format!(
                    "temporal violation used exit code {exit_code:?}, expected 13"
                )));
            }
            ensure_config_declares_only(config_document, "PROPERTIES", property, &failure)?;
            let violation = "Error: Temporal properties were violated.";
            let trace = "Error: The following behavior constitutes a counter-example:";
            if error_lines != [violation, trace] {
                return Err(failure(
                    "output is not the exact canonical temporal violation",
                ));
            }
            if !has_state_trace(stdout)
                || !(stdout.lines().any(|line| line.starts_with("Back to state "))
                    || stdout.lines().any(|line| line.contains(": Stuttering")))
            {
                return Err(failure(
                    "temporal violation has no lasso/stuttering counterexample",
                ));
            }
        }
    }
    Ok((Some(statistics.0), Some(statistics.1)))
}

fn expected_outcome_label(expected: ExpectedModelOutcome) -> String {
    match expected {
        ExpectedModelOutcome::Success => "success".to_string(),
        ExpectedModelOutcome::InvariantViolation { property } => {
            format!("invariant-violation:{property}")
        }
        ExpectedModelOutcome::TemporalViolation { property } => {
            format!("temporal-violation:{property}")
        }
    }
}

fn combined_output(output: &Output) -> String {
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    if !combined.ends_with('\n') {
        combined.push('\n');
    }
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    combined
}

fn has_exactly_one_line(output: &str, expected: &str) -> bool {
    output.lines().filter(|line| *line == expected).count() == 1
}

fn has_state_trace(output: &str) -> bool {
    output.lines().any(|line| line.starts_with("State 1: "))
}

fn parse_final_state_statistics(output: &str) -> Option<(u64, u64)> {
    output.lines().filter_map(parse_state_statistics_line).next_back()
}

fn parse_state_statistics_line(line: &str) -> Option<(u64, u64)> {
    let parts: Vec<_> = line.split(", ").collect();
    if parts.len() != 3 {
        return None;
    }
    let generated = parse_statistic(parts[0].strip_suffix(" states generated")?)?;
    let distinct = parse_statistic(parts[1].strip_suffix(" distinct states found")?)?;
    parse_statistic(parts[2].strip_suffix(" states left on queue.")?)?;
    Some((generated, distinct))
}

fn parse_statistic(value: &str) -> Option<u64> {
    if value.is_empty()
        || !value.chars().all(|character| character.is_ascii_digit() || character == ',')
    {
        return None;
    }
    value.replace(',', "").parse().ok()
}

fn ensure_config_declares(
    config: &str,
    section: &str,
    expected: &str,
    failure: &impl Fn(&str) -> anyhow::Error,
) -> Result<()> {
    let declarations = parse_config_section(config, section);
    if declarations.iter().filter(|name| name.as_str() == expected).count() != 1 {
        return Err(failure(&format!(
            "configuration does not declare {section} entry {expected:?} exactly once"
        )));
    }
    Ok(())
}

fn ensure_config_declares_only(
    config: &str,
    section: &str,
    expected: &str,
    failure: &impl Fn(&str) -> anyhow::Error,
) -> Result<()> {
    let declarations = parse_config_section(config, section);
    if declarations != [expected] {
        return Err(failure(&format!(
            "configuration must declare only {section} entry {expected:?}; found {declarations:?}"
        )));
    }
    Ok(())
}

fn parse_config_section(config: &str, wanted: &str) -> Vec<String> {
    let mut active = false;
    let mut declarations = Vec::new();
    for raw_line in config.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("\\*") {
            continue;
        }
        if let Some(section) = config_section_header(line) {
            active = section == wanted;
            continue;
        }
        if active {
            declarations.push(line.to_string());
        }
    }
    declarations
}

fn config_section_header(line: &str) -> Option<&str> {
    let first = line.split_whitespace().next()?;
    [
        "CONSTANT",
        "CONSTANTS",
        "SPECIFICATION",
        "INIT",
        "NEXT",
        "INVARIANT",
        "INVARIANTS",
        "PROPERTY",
        "PROPERTIES",
        "CHECK_DEADLOCK",
        "SYMMETRY",
        "CONSTRAINT",
        "CONSTRAINTS",
        "ACTION_CONSTRAINT",
    ]
    .contains(&first)
    .then_some(first)
}

fn required_path_from_env(name: &str) -> Result<PathBuf> {
    let value = std::env::var_os(name).ok_or_else(|| {
        anyhow!("{name} is not set; enter the pinned Agent Harbor development environment")
    })?;
    let path = PathBuf::from(value);
    if !path.is_file() {
        bail!("{name} does not name a file: {}", path.display());
    }
    Ok(path)
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn create_unique_native_directory(prefix: &str) -> Result<PathBuf> {
    create_unique_child_directory(&std::env::temp_dir(), prefix)
}

fn create_unique_child_directory(parent: &Path, prefix: &str) -> Result<PathBuf> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_nanos();
    for attempt in 0..100_u8 {
        let candidate = parent.join(format!("{prefix}-{}-{nonce}-{attempt}", std::process::id()));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("create unique directory {}", candidate.display()));
            }
        }
    }
    bail!(
        "could not allocate unique directory under {}",
        parent.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_log(name: &str, detail: &str) -> PathBuf {
        let log_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-session-supervision");
        fs::create_dir_all(&log_root).expect("create supervision unit-test log root");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let log = log_root.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        fs::write(&log, detail).expect("write supervision unit-test log");
        log
    }

    fn case(expected: ExpectedModelOutcome) -> ModelCase {
        ModelCase {
            config: "Fixture.cfg",
            expected,
        }
    }

    fn prelude() -> &'static str {
        "TLC2 Version 2.17 of 02 February 2022\n\
         Running breadth-first search Model-Checking with 1 worker.\n\
         Computing initial states...\n\
         Finished computing initial states: 1 distinct state generated.\n"
    }

    fn statistics_and_finish() -> &'static str {
        "3,825 states generated, 1,234 distinct states found, 0 states left on queue.\n\
         Finished in 01s at (fixture)\n"
    }

    #[test]
    fn parses_tlc_state_statistics_with_thousands_separators() {
        let input = "3,825 states generated, 1,234 distinct states found, 0 states left on queue.";
        let actual = parse_final_state_statistics(input);
        let _log = test_log(
            "parses_tlc_state_statistics_with_thousands_separators",
            &format!("input={input}\nactual={actual:?}\n"),
        );
        assert_eq!(actual, Some((3825, 1234)));
    }

    #[test]
    fn accepts_only_canonical_outcome_shapes() {
        let log = test_log("accepts_only_canonical_outcome_shapes", "parser fixture\n");
        let success = format!(
            "{}Model checking completed. No error has been found.\n{}",
            prelude(),
            statistics_and_finish()
        );
        assert!(
            validate_case_outcome(
                case(ExpectedModelOutcome::Success),
                Some(0),
                &success,
                "",
                "SPECIFICATION Spec\n",
                &log,
            )
            .is_ok()
        );

        let invariant = format!(
            "{}Error: Invariant Safe is violated.\n\
             Error: The behavior up to this point is:\n\
             State 1: <Initial predicate>\n{}",
            prelude(),
            statistics_and_finish()
        );
        assert!(
            validate_case_outcome(
                case(ExpectedModelOutcome::InvariantViolation { property: "Safe" }),
                Some(12),
                &invariant,
                "",
                "INVARIANTS\n  Safe\n",
                &log,
            )
            .is_ok()
        );

        let temporal = format!(
            "{}Error: Temporal properties were violated.\n\
             Error: The following behavior constitutes a counter-example:\n\
             State 1: <Initial predicate>\n\
             State 2: Stuttering\n{}",
            prelude(),
            statistics_and_finish()
        );
        assert!(
            validate_case_outcome(
                case(ExpectedModelOutcome::TemporalViolation {
                    property: "EventuallyLive",
                }),
                Some(13),
                &temporal,
                "",
                "PROPERTIES\n  EventuallyLive\n",
                &log,
            )
            .is_ok()
        );
    }

    #[test]
    fn rejects_expected_name_injected_through_stderr() {
        let log = test_log(
            "rejects_expected_name_injected_through_stderr",
            "negative fixture\n",
        );
        let stdout = format!("{}{}", prelude(), statistics_and_finish());
        assert!(
            validate_case_outcome(
                case(ExpectedModelOutcome::InvariantViolation { property: "Safe" }),
                Some(12),
                &stdout,
                "Error: Invariant Safe is violated.\n",
                "INVARIANTS\n  Safe\n",
                &log,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_canonical_text_with_wrong_exit_code() {
        let log = test_log(
            "rejects_canonical_text_with_wrong_exit_code",
            "negative fixture\n",
        );
        let stdout = format!(
            "{}Error: Invariant Safe is violated.\n\
             Error: The behavior up to this point is:\n\
             State 1: <Initial predicate>\n{}",
            prelude(),
            statistics_and_finish()
        );
        assert!(
            validate_case_outcome(
                case(ExpectedModelOutcome::InvariantViolation { property: "Safe" }),
                Some(1),
                &stdout,
                "",
                "INVARIANTS\n  Safe\n",
                &log,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_missing_statistics_or_trace() {
        let log = test_log("rejects_missing_statistics_or_trace", "negative fixture\n");
        let missing_statistics = format!(
            "{}Error: Invariant Safe is violated.\n\
             Error: The behavior up to this point is:\n\
             State 1: <Initial predicate>\n\
             Finished in 01s at (fixture)\n",
            prelude()
        );
        let missing_trace = format!(
            "{}Error: Invariant Safe is violated.\n\
             Error: The behavior up to this point is:\n{}",
            prelude(),
            statistics_and_finish()
        );
        for stdout in [missing_statistics, missing_trace] {
            assert!(
                validate_case_outcome(
                    case(ExpectedModelOutcome::InvariantViolation { property: "Safe" }),
                    Some(12),
                    &stdout,
                    "",
                    "INVARIANTS\n  Safe\n",
                    &log,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn rejects_tool_error_even_when_it_mentions_expected_property() {
        let log = test_log(
            "rejects_tool_error_even_when_it_mentions_expected_property",
            "negative fixture\n",
        );
        let stdout = format!(
            "{}Error: Parsing or semantic analysis failed. Safe\n{}",
            prelude(),
            statistics_and_finish()
        );
        assert!(
            validate_case_outcome(
                case(ExpectedModelOutcome::InvariantViolation { property: "Safe" }),
                Some(12),
                &stdout,
                "",
                "INVARIANTS\n  Safe\n",
                &log,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_temporal_output_without_single_named_config_property() {
        let log = test_log(
            "rejects_temporal_output_without_single_named_config_property",
            "negative fixture\n",
        );
        let stdout = format!(
            "{}Error: Temporal properties were violated.\n\
             Error: The following behavior constitutes a counter-example:\n\
             State 1: <Initial predicate>\n\
             State 2: Stuttering\n{}",
            prelude(),
            statistics_and_finish()
        );
        for config in [
            "PROPERTIES\n  OtherProperty\n",
            "PROPERTIES\n  EventuallyLive\n  OtherProperty\n",
        ] {
            assert!(
                validate_case_outcome(
                    case(ExpectedModelOutcome::TemporalViolation {
                        property: "EventuallyLive",
                    }),
                    Some(13),
                    &stdout,
                    "",
                    config,
                    &log,
                )
                .is_err()
            );
        }
    }

    /// A positive configuration passes only on TLC's canonical success line,
    /// printed exactly once (Agent Session Supervision §12.4: a check is
    /// credible "only when the positive models pass"; the runner is
    /// fail-closed). Exit code 0 with no `Error:` record is not that line, and
    /// neither is output that repeats it or mentions it inside another line.
    ///
    /// Kills `model_check.rs:529:5: replace has_exactly_one_line -> bool with
    /// true`: with it every refused output below is accepted as a success.
    #[test]
    fn rejects_success_without_exactly_one_canonical_marker() {
        let marker = "Model checking completed. No error has been found.";
        let accepted = format!("{}{marker}\n{}", prelude(), statistics_and_finish());
        let refused = [
            (
                "missing",
                format!("{}{}", prelude(), statistics_and_finish()),
            ),
            (
                "duplicated",
                format!(
                    "{}{marker}\n{marker}\n{}",
                    prelude(),
                    statistics_and_finish()
                ),
            ),
            (
                "not-a-whole-line",
                format!(
                    "{}Progress: {marker} (partial)\n{}",
                    prelude(),
                    statistics_and_finish()
                ),
            ),
        ];
        let log = test_log(
            "rejects_success_without_exactly_one_canonical_marker",
            &format!("accepted={accepted:?}\nrefused={refused:#?}\n"),
        );
        let outcome = |stdout: &str| {
            validate_case_outcome(
                case(ExpectedModelOutcome::Success),
                Some(0),
                stdout,
                "",
                "SPECIFICATION Spec\n",
                &log,
            )
        };

        // Positive control: the same output with the marker exactly once is
        // accepted, so each refusal below is the marker's and nothing else's.
        assert_eq!(
            outcome(accepted.as_str()).map_err(|error| format!("{error:#}")),
            Ok((Some(3825), Some(1234))),
            "the canonical success output was refused; log={}",
            log.display()
        );
        for (label, stdout) in &refused {
            let error = outcome(stdout.as_str()).err().unwrap_or_else(|| {
                panic!(
                    "{label} success marker was accepted as a passing model; log={}",
                    log.display()
                )
            });
            assert!(
                error.to_string().contains("missing or duplicate canonical success marker"),
                "{label} success marker was refused for another reason: {error:#}; log={}",
                log.display()
            );
        }
    }

    /// A run counts only if its final state statistics show an exploration:
    /// zero generated states or zero distinct states is refused, whatever the
    /// exit code and the verdict line say (Agent Session Supervision §12.4:
    /// TLC must exhaust the configured finite state spaces, and the runner
    /// records the explored-state statistics as the run's evidence).
    ///
    /// Kills `model_check.rs:443:26: replace || with && in
    /// validate_case_outcome`: with it only a run where both counts are zero
    /// is refused, so each one-zero run below passes as a success.
    #[test]
    fn rejects_final_statistics_with_either_state_count_zero() {
        let success_with = |statistics: &str| {
            format!(
                "{}Model checking completed. No error has been found.\n\
                 {statistics}\n\
                 Finished in 01s at (fixture)\n",
                prelude()
            )
        };
        let accepted = success_with(
            "3,825 states generated, 1,234 distinct states found, 0 states left on queue.",
        );
        let refused = [
            (
                "no-distinct-states",
                success_with(
                    "3,825 states generated, 0 distinct states found, 0 states left on queue.",
                ),
            ),
            (
                "no-generated-states",
                success_with(
                    "0 states generated, 1,234 distinct states found, 0 states left on queue.",
                ),
            ),
            (
                "no-states",
                success_with(
                    "0 states generated, 0 distinct states found, 0 states left on queue.",
                ),
            ),
        ];
        let log = test_log(
            "rejects_final_statistics_with_either_state_count_zero",
            &format!("accepted={accepted:?}\nrefused={refused:#?}\n"),
        );
        let outcome = |stdout: &str| {
            validate_case_outcome(
                case(ExpectedModelOutcome::Success),
                Some(0),
                stdout,
                "",
                "SPECIFICATION Spec\n",
                &log,
            )
        };

        // Positive control: the same output with both counts non-zero is
        // accepted, so each refusal below is the statistics' and nothing else's.
        assert_eq!(
            outcome(accepted.as_str()).map_err(|error| format!("{error:#}")),
            Ok((Some(3825), Some(1234))),
            "a run that explored states was refused; log={}",
            log.display()
        );
        for (label, stdout) in &refused {
            let error = outcome(stdout.as_str()).err().unwrap_or_else(|| {
                panic!(
                    "{label}: a run with a zero state count was accepted; log={}",
                    log.display()
                )
            });
            assert!(
                error.to_string().contains("TLC explored no states"),
                "{label}: refused for another reason: {error:#}; log={}",
                log.display()
            );
        }
    }

    /// A `\*` comment line or a blank line in a TLC configuration is not a
    /// declaration. A temporal control must declare only its named property
    /// (Agent Session Supervision §12.4: every negative control "fails for its
    /// named invariant or temporal property"). A comment or a blank line in
    /// its `PROPERTIES` section does not make it declare a second property,
    /// and a commented-out property does not count as declared.
    ///
    /// Kills `model_check.rs:595:28: replace || with && in
    /// parse_config_section`: with it no line is skipped, so the comment and
    /// the blank lines become `PROPERTIES` entries and both accepted
    /// configurations below are refused.
    #[test]
    fn config_comments_and_blank_lines_are_not_declarations() {
        let temporal = format!(
            "{}Error: Temporal properties were violated.\n\
             Error: The following behavior constitutes a counter-example:\n\
             State 1: <Initial predicate>\n\
             State 2: Stuttering\n{}",
            prelude(),
            statistics_and_finish()
        );
        let accepted = [
            (
                "comment",
                concat!(
                    "SPECIFICATION Spec\n",
                    "\n",
                    "PROPERTIES\n",
                    "    \\* The control disables healing, so this property must fail.\n",
                    "    EventuallyLive\n",
                ),
            ),
            (
                "blank-lines",
                concat!(
                    "SPECIFICATION Spec\n",
                    "\n",
                    "PROPERTIES\n",
                    "\n",
                    "    EventuallyLive\n",
                    "\n",
                ),
            ),
        ];
        let commented_out = concat!(
            "SPECIFICATION Spec\n",
            "\n",
            "PROPERTIES\n",
            "    \\* EventuallyLive\n",
            "    OtherProperty\n",
        );
        let log = test_log(
            "config_comments_and_blank_lines_are_not_declarations",
            &format!("accepted={accepted:#?}\ncommented_out={commented_out:?}\n"),
        );
        let outcome = |config: &str| {
            validate_case_outcome(
                case(ExpectedModelOutcome::TemporalViolation {
                    property: "EventuallyLive",
                }),
                Some(13),
                &temporal,
                "",
                config,
                &log,
            )
        };

        for (label, config) in accepted {
            assert_eq!(
                outcome(config).map_err(|error| format!("{error:#}")),
                Ok((Some(3825), Some(1234))),
                "{label}: the control declares only its property but was refused; log={}",
                log.display()
            );
        }
        let error = outcome(commented_out).err().unwrap_or_else(|| {
            panic!(
                "a commented-out property was taken as declared; log={}",
                log.display()
            )
        });
        assert!(
            error.to_string().contains("configuration must declare only PROPERTIES entry"),
            "commented-out property refused for another reason: {error:#}; log={}",
            log.display()
        );
    }
}
