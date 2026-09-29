// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::BTreeSet,
    error::Error,
    fs::File,
    io::Write,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ah_active_proxy_bench::{
    ArchitectureContract, ArchitectureError, BenchmarkError, BenchmarkPlan, BenchmarkReport,
    CostHarness, Distribution, FixtureCommand, FixtureLifecycleProbe, FixtureOperation,
    InvocationGranularity, MeasurementKind, ProcessTrust, ResponseDataPath, RuntimeBoundary,
    TransactionOwnership, TransportContract, validate_normative_documents,
};

type TestResult = Result<(), Box<dyn Error>>;

const SPEC: &str = include_str!("../../../specs/Active-Proxy.md");
const ADR: &str = include_str!("../../../specs/Active-Proxy-Subprocess-ADR.md");
const RETAINED_M0_BASELINE: &[u8] = include_bytes!(
    "../../../specs/evidence/active-proxy/m0/windows-x86_64-native-2026-08-27-final-review.json"
);

#[test]
fn test_active_proxy_architecture_contract_is_self_consistent() {
    run_logged(
        "test-active-proxy-architecture-contract-is-self-consistent",
        |log| {
            let contract = ArchitectureContract::v1();
            contract.validate()?;
            validate_normative_documents(SPEC, ADR)?;
            writeln!(
                log,
                "contract={}\nspec_bytes={}\nadr_bytes={}",
                serde_json::to_string_pretty(&contract)?,
                SPEC.len(),
                ADR.len()
            )?;

            let rejected = [
                contract_with(|candidate| {
                    candidate.transport = TransportContract::SharedUiPluginProtocol;
                })
                .validate(),
                contract_with(|candidate| {
                    candidate.runtime = RuntimeBoundary::ProcessPerItem;
                })
                .validate(),
                contract_with(|candidate| {
                    candidate.transaction_owner = TransactionOwnership::PluginOwnedProviderEncoding;
                })
                .validate(),
                contract_with(|candidate| {
                    candidate.response_data_path = ResponseDataPath::CentralManagerQueue;
                })
                .validate(),
                contract_with(|candidate| {
                    candidate.process_trust = ProcessTrust::SubprocessIsSecuritySandbox;
                })
                .validate(),
                contract_with(|candidate| {
                    candidate.unified_extras_management_plane = false;
                })
                .validate(),
                contract_with(|candidate| {
                    candidate.prewarm_during_session_preparation = false;
                })
                .validate(),
            ];
            ensure(
                rejected.iter().all(Result::is_err),
                "every contradictory M0 architecture must be rejected",
            )?;
            writeln!(log, "contradictory_proposals_rejected={}", rejected.len())?;
            let weakened_spec = SPEC.replace(
                "The stable extension boundary is a complete provider-neutral logical item, not",
                "The extension boundary may be a partial item, not",
            );
            ensure(
                matches!(
                    validate_normative_documents(&weakened_spec, ADR),
                    Err(ArchitectureError::MissingNormativeClause { .. })
                ),
                "document validator accepted a weakened extension boundary",
            )?;
            Ok(())
        },
    );
}

#[test]
fn test_active_proxy_invokes_only_complete_logical_items() {
    run_logged(
        "test-active-proxy-invokes-only-complete-logical-items",
        |log| {
            ArchitectureContract::v1().validate()?;
            for granularity in [
                InvocationGranularity::TransportFrame,
                InvocationGranularity::ProviderDelta,
                InvocationGranularity::Token,
            ] {
                let result =
                    contract_with(|candidate| candidate.invocation = granularity).validate();
                ensure(
                    matches!(
                        result,
                        Err(ArchitectureError::IncompleteInvocation(actual)) if actual == granularity
                    ),
                    "partial invocation proposal was not rejected with the typed error",
                )?;
                writeln!(log, "rejected={granularity:?}")?;
            }
            ensure(
                ADR.contains(
                    "one RPC per complete eligible logical item and never per token, delta, SSE event, or WebSocket frame",
                ),
                "ADR lost the complete-item-only decision",
            )?;
            Ok(())
        },
    );
}

#[test]
fn verify_active_proxy_subprocess_cost_baseline() {
    run_logged("verify-active-proxy-subprocess-cost-baseline", |log| {
        let plan = BenchmarkPlan::smoke();
        let fixture = FixtureCommand::new(env!("CARGO_BIN_EXE_active-proxy-bench-fixture"));
        let report = CostHarness::new(fixture, plan.clone())?.run()?;
        serde_json::to_writer_pretty(&mut *log, &report)?;
        writeln!(log)?;

        ensure(
            report.schema_version == 1,
            "unexpected report schema version",
        )?;
        ensure(
            !report.includes_network_latency,
            "local IPC report claimed network latency",
        )?;
        ensure(
            !report.platform.os.is_empty()
                && !report.platform.architecture.is_empty()
                && !report.platform.family.is_empty(),
            "platform identity is incomplete",
        )?;
        ensure(
            report.release_budget.item_bytes == 64 * 1024
                && report.release_budget.warm_noop_p95_micros == 5_000
                && report.release_budget.warm_noop_p99_micros == 20_000
                && !report.release_budget.cold_start_on_response_path,
            "M0 release budget drifted",
        )?;
        ensure(
            report.release_budget_measurement().is_some(),
            "report omitted the release-budget warm dimension",
        )?;

        let kinds = report
            .measurements
            .iter()
            .map(|measurement| measurement.kind)
            .collect::<BTreeSet<_>>();
        let expected = BTreeSet::from([
            MeasurementKind::ColdSpawnAndHandshake,
            MeasurementKind::WarmNoopRpc,
            MeasurementKind::JsonEncode,
            MeasurementKind::JsonDecode,
            MeasurementKind::OrderedPluginChain,
            MeasurementKind::ConcurrentSessions,
            MeasurementKind::TimeoutEnforcement,
            MeasurementKind::Cancellation,
            MeasurementKind::CrashAndRestart,
        ]);
        ensure(kinds == expected, "report omitted a required cost category")?;

        for item_bytes in &plan.item_sizes_bytes {
            for kind in [
                MeasurementKind::WarmNoopRpc,
                MeasurementKind::JsonEncode,
                MeasurementKind::JsonDecode,
            ] {
                ensure(
                    report.measurements.iter().any(|measurement| {
                        measurement.kind == kind && measurement.item_bytes == Some(*item_bytes)
                    }),
                    "report omitted a required payload-size dimension",
                )?;
            }
        }
        for depth in &plan.ordered_chain_depths {
            ensure(
                report.measurements.iter().any(|measurement| {
                    measurement.kind == MeasurementKind::OrderedPluginChain
                        && measurement.chain_depth == Some(*depth)
                        && measurement.item_bytes == Some(64 * 1024)
                }),
                "report omitted an ordered chain depth",
            )?;
        }
        for sessions in &plan.concurrent_session_counts {
            ensure(
                report.measurements.iter().any(|measurement| {
                    measurement.kind == MeasurementKind::ConcurrentSessions
                        && measurement.concurrent_sessions == Some(*sessions)
                        && measurement.item_bytes == Some(64 * 1024)
                }),
                "report omitted a concurrent-session count",
            )?;
        }
        ensure(
            report.measurements.iter().all(|measurement| {
                measurement.distribution.samples > 0 && !measurement.outcome.is_empty()
            }),
            "a measurement omitted its distribution or semantic outcome",
        )?;

        let encoded = serde_json::to_vec(&report)?;
        let decoded = serde_json::from_slice(&encoded)?;
        ensure(report == decoded, "benchmark report does not round trip")?;
        Ok(())
    });
}

#[test]
fn retained_active_proxy_m0_cost_evidence_matches_contract() {
    run_logged(
        "retained-active-proxy-m0-cost-evidence-matches-contract",
        |log| {
            let report = serde_json::from_slice::<BenchmarkReport>(RETAINED_M0_BASELINE)?;
            ensure(report.schema_version == 1, "retained report schema drifted")?;
            ensure(
                report.plan == BenchmarkPlan::baseline(),
                "retained report no longer uses the exact 20-sample baseline plan",
            )?;
            ensure(
                report.platform.os == "windows"
                    && report.platform.architecture == "x86_64"
                    && report.platform.family == "windows"
                    && report.platform.pointer_width_bits == 64
                    && report.platform.executable_suffix == ".exe",
                "retained report platform identity does not match its canonical path",
            )?;
            ensure(
                !report.includes_network_latency,
                "retained local IPC report claims network latency",
            )?;
            ensure(
                report.release_budget.item_bytes == 64 * 1024
                    && report.release_budget.warm_noop_p95_micros == 5_000
                    && report.release_budget.warm_noop_p99_micros == 20_000
                    && !report.release_budget.cold_start_on_response_path,
                "retained report release budget drifted",
            )?;

            let mut expected_dimensions = BTreeSet::from([
                (MeasurementKind::ColdSpawnAndHandshake, None, None, None),
                (MeasurementKind::TimeoutEnforcement, None, None, None),
                (MeasurementKind::Cancellation, None, None, None),
                (MeasurementKind::CrashAndRestart, None, None, None),
            ]);
            for &item_bytes in &report.plan.item_sizes_bytes {
                for kind in [
                    MeasurementKind::JsonEncode,
                    MeasurementKind::JsonDecode,
                    MeasurementKind::WarmNoopRpc,
                ] {
                    expected_dimensions.insert((kind, Some(item_bytes), None, None));
                }
            }
            for &chain_depth in &report.plan.ordered_chain_depths {
                expected_dimensions.insert((
                    MeasurementKind::OrderedPluginChain,
                    Some(64 * 1024),
                    Some(chain_depth),
                    None,
                ));
            }
            for &concurrent_sessions in &report.plan.concurrent_session_counts {
                expected_dimensions.insert((
                    MeasurementKind::ConcurrentSessions,
                    Some(64 * 1024),
                    None,
                    Some(concurrent_sessions),
                ));
            }
            let actual_dimensions = report
                .measurements
                .iter()
                .map(|measurement| {
                    (
                        measurement.kind,
                        measurement.item_bytes,
                        measurement.chain_depth,
                        measurement.concurrent_sessions,
                    )
                })
                .collect::<BTreeSet<_>>();
            ensure(
                report.measurements.len() == expected_dimensions.len()
                    && actual_dimensions == expected_dimensions,
                "retained report has missing, duplicate, or unexpected dimensions",
            )?;

            for measurement in &report.measurements {
                let expected_samples = if measurement.kind == MeasurementKind::ConcurrentSessions {
                    report.plan.samples
                        * measurement
                            .concurrent_sessions
                            .ok_or("concurrency measurement omitted its session count")?
                } else {
                    report.plan.samples
                };
                ensure(
                    measurement.distribution.samples == expected_samples,
                    "retained report sample count drifted",
                )?;
                let expected_outcome = match measurement.kind {
                    MeasurementKind::ColdSpawnAndHandshake => "spawned_and_initialized",
                    MeasurementKind::WarmNoopRpc => "unchanged",
                    MeasurementKind::JsonEncode => "encoded",
                    MeasurementKind::JsonDecode => "decoded",
                    MeasurementKind::OrderedPluginChain => "all_stages_unchanged_in_order",
                    MeasurementKind::ConcurrentSessions => "isolated_sessions_completed",
                    MeasurementKind::TimeoutEnforcement => "deadline_expired_and_child_terminated",
                    MeasurementKind::Cancellation => "pending_request_cancelled",
                    MeasurementKind::CrashAndRestart => {
                        "crash_observed_and_replacement_initialized"
                    }
                };
                ensure(
                    measurement.outcome == expected_outcome,
                    "retained report semantic outcome drifted",
                )?;
            }

            let warm_64k = report
                .release_budget_measurement()
                .ok_or("retained report omitted the 64-KiB warm dimension")?;
            ensure(
                warm_64k.distribution.p50_nanos == 1_033_900
                    && warm_64k.distribution.p95_nanos == 1_090_200
                    && warm_64k.distribution.p99_nanos == 1_108_300,
                "retained report no longer matches its cited 64-KiB distribution",
            )?;
            ensure(
                warm_64k.distribution.p95_nanos
                    <= report.release_budget.warm_noop_p95_micros * 1_000
                    && warm_64k.distribution.p99_nanos
                        <= report.release_budget.warm_noop_p99_micros * 1_000,
                "retained M0 developer baseline exceeds the frozen warm budget",
            )?;

            let encoded = serde_json::to_vec(&report)?;
            let decoded = serde_json::from_slice::<BenchmarkReport>(&encoded)?;
            ensure(
                report == decoded,
                "retained report does not round trip through the frozen schema",
            )?;
            writeln!(
                log,
                "schema={} platform={}-{} samples={} dimensions={} warm_64k_p50_ns={} warm_64k_p95_ns={} warm_64k_p99_ns={}",
                report.schema_version,
                report.platform.os,
                report.platform.architecture,
                report.plan.samples,
                report.measurements.len(),
                warm_64k.distribution.p50_nanos,
                warm_64k.distribution.p95_nanos,
                warm_64k.distribution.p99_nanos,
            )?;
            Ok(())
        },
    );
}

#[test]
fn active_proxy_benchmark_plan_rejects_unsafe_dimensions_before_spawn() {
    run_logged(
        "active-proxy-benchmark-plan-rejects-unsafe-dimensions-before-spawn",
        |log| {
            let cases = [
                mutate_plan(|plan| plan.samples = 0),
                mutate_plan(|plan| plan.samples = 10_001),
                mutate_plan(|plan| plan.item_sizes_bytes.clear()),
                mutate_plan(|plan| plan.item_sizes_bytes = vec![16 * 1024 * 1024 + 1]),
                mutate_plan(|plan| plan.item_sizes_bytes = vec![1024; 65]),
                mutate_plan(|plan| plan.ordered_chain_depths.clear()),
                mutate_plan(|plan| plan.ordered_chain_depths = vec![0]),
                mutate_plan(|plan| plan.ordered_chain_depths = vec![65]),
                mutate_plan(|plan| plan.ordered_chain_depths = vec![1; 65]),
                mutate_plan(|plan| plan.concurrent_session_counts.clear()),
                mutate_plan(|plan| plan.concurrent_session_counts = vec![0]),
                mutate_plan(|plan| plan.concurrent_session_counts = vec![65]),
                mutate_plan(|plan| plan.concurrent_session_counts = vec![1; 65]),
                mutate_plan(|plan| plan.timeout_millis = 0),
                mutate_plan(|plan| plan.timeout_millis = 60_001),
                mutate_plan(|plan| plan.fixture_rpc_timeout_millis = 9),
                mutate_plan(|plan| plan.fixture_rpc_timeout_millis = 120_001),
                mutate_plan(|plan| plan.fixture_process_timeout_millis = 9),
                mutate_plan(|plan| plan.fixture_process_timeout_millis = 120_001),
            ];
            for (index, plan) in cases.iter().enumerate() {
                let result = CostHarness::new(
                    FixtureCommand::new("this-fixture-must-never-be-spawned"),
                    plan.clone(),
                );
                ensure(
                    matches!(result, Err(BenchmarkError::InvalidPlan(_))),
                    "invalid plan reached fixture construction",
                )?;
                writeln!(log, "case_{index}=rejected")?;
            }

            let valid_boundaries = [
                mutate_plan(|plan| plan.samples = 10_000),
                mutate_plan(|plan| plan.item_sizes_bytes = vec![16 * 1024 * 1024]),
                mutate_plan(|plan| plan.item_sizes_bytes = vec![1; 64]),
                mutate_plan(|plan| plan.ordered_chain_depths = vec![64]),
                mutate_plan(|plan| plan.ordered_chain_depths = vec![1; 64]),
                mutate_plan(|plan| plan.concurrent_session_counts = vec![64]),
                mutate_plan(|plan| plan.concurrent_session_counts = vec![1; 64]),
                mutate_plan(|plan| plan.timeout_millis = 60_000),
                mutate_plan(|plan| plan.fixture_rpc_timeout_millis = 10),
                mutate_plan(|plan| plan.fixture_rpc_timeout_millis = 120_000),
                mutate_plan(|plan| plan.fixture_process_timeout_millis = 10),
                mutate_plan(|plan| plan.fixture_process_timeout_millis = 120_000),
            ];
            for (index, plan) in valid_boundaries.iter().enumerate() {
                ensure(
                    plan.validate().is_ok(),
                    "a documented inclusive benchmark-plan boundary was rejected",
                )?;
                writeln!(log, "valid_boundary_{index}=accepted")?;
            }
            Ok(())
        },
    );
}

#[test]
fn active_proxy_distribution_uses_nearest_rank_percentiles() {
    run_logged(
        "active-proxy-distribution-uses-nearest-rank-percentiles",
        |log| {
            let durations = (1..=100).map(Duration::from_nanos).collect::<Vec<_>>();
            let distribution = Distribution::from_durations(&durations)?;
            writeln!(log, "distribution={distribution:#?}")?;
            ensure(distribution.samples == 100, "sample count changed")?;
            ensure(distribution.min_nanos == 1, "minimum changed")?;
            ensure(distribution.p50_nanos == 50, "p50 is not nearest-rank")?;
            ensure(distribution.p95_nanos == 95, "p95 is not nearest-rank")?;
            ensure(distribution.p99_nanos == 99, "p99 is not nearest-rank")?;
            ensure(distribution.max_nanos == 100, "maximum changed")?;

            let non_divisible = Distribution::from_durations(&[
                Duration::from_nanos(3),
                Duration::from_nanos(1),
                Duration::from_nanos(2),
            ])?;
            writeln!(log, "non_divisible={non_divisible:#?}")?;
            ensure(non_divisible.min_nanos == 1, "unsorted minimum changed")?;
            ensure(
                non_divisible.p50_nanos == 2,
                "p50 rounded down instead of up",
            )?;
            ensure(
                non_divisible.p95_nanos == 3,
                "p95 rounded down instead of up",
            )?;
            ensure(
                non_divisible.p99_nanos == 3,
                "p99 rounded down instead of up",
            )?;
            ensure(non_divisible.max_nanos == 3, "unsorted maximum changed")?;
            Ok(())
        },
    );
}

#[test]
fn active_proxy_cost_cli_preserves_create_only_evidence() {
    run_logged(
        "active-proxy-cost-cli-preserves-create-only-evidence",
        |log| {
            let output_path = unique_artifact_path("cost-cli-create-only", "json")?;
            let output_text = output_path.to_str().ok_or("artifact path is not valid Unicode")?;
            let arguments = [
                "--quick",
                "--fixture",
                env!("CARGO_BIN_EXE_active-proxy-bench-fixture"),
                "--output",
                output_text,
            ];
            let first = run_command_bounded(
                Command::new(env!("CARGO_BIN_EXE_active-proxy-cost-bench")).args(arguments),
                Duration::from_secs(15),
            )?;
            writeln!(
                log,
                "first_status={}\nfirst_stdout={}\nfirst_stderr={}",
                first.status,
                String::from_utf8_lossy(&first.stdout),
                String::from_utf8_lossy(&first.stderr)
            )?;
            ensure(first.status.success(), "first CLI report creation failed")?;
            let report = serde_json::from_slice::<ah_active_proxy_bench::BenchmarkReport>(
                &std::fs::read(&output_path)?,
            )?;
            ensure(
                report.release_budget_measurement().is_some(),
                "CLI report omitted release-budget measurement",
            )?;

            let second = run_command_bounded(
                Command::new(env!("CARGO_BIN_EXE_active-proxy-cost-bench")).args(arguments),
                Duration::from_secs(15),
            )?;
            writeln!(
                log,
                "second_status={}\nsecond_stdout={}\nsecond_stderr={}",
                second.status,
                String::from_utf8_lossy(&second.stdout),
                String::from_utf8_lossy(&second.stderr)
            )?;
            ensure(!second.status.success(), "CLI overwrote existing evidence")?;
            ensure(
                String::from_utf8_lossy(&second.stderr).contains("refusing to overwrite"),
                "CLI did not explain its create-only failure",
            )?;
            Ok(())
        },
    );
}

#[test]
fn active_proxy_harness_bounds_fixture_responses_before_json_decode() {
    run_logged(
        "active-proxy-harness-bounds-fixture-responses-before-json-decode",
        |log| {
            let fixture = FixtureCommand::new(env!("CARGO_BIN_EXE_active-proxy-bench-fixture"))
                .with_argument("--oversized-initialize-response");
            let error = CostHarness::new(fixture, BenchmarkPlan::smoke())?
                .run()
                .expect_err("oversized fixture response unexpectedly reached JSON decoding");
            writeln!(log, "error={error}")?;
            ensure(
                matches!(
                    error,
                    BenchmarkError::Protocol(ref message)
                        if message == "fixture response exceeded the 1-MiB line limit"
                ),
                "harness did not reject the oversized response at its read cap",
            )?;
            Ok(())
        },
    );
}

#[test]
fn active_proxy_fixture_enforces_state_and_error_protocol() {
    run_logged(
        "active-proxy-fixture-enforces-state-and-error-protocol",
        |log| {
            let pre_initialize_cases = [
                ("item/evaluate", serde_json::json!({ "payload": "x" })),
                ("item/cancel", serde_json::json!({ "requestId": 1 })),
                ("test/sleep", serde_json::json!({ "millis": 0 })),
                ("test/crash", serde_json::json!({})),
                ("shutdown", serde_json::json!({})),
            ];
            for (index, (method, params)) in pre_initialize_cases.into_iter().enumerate() {
                let output = run_fixture(
                    &[],
                    &[serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": index + 1,
                        "method": method,
                        "params": params,
                    })],
                )?;
                writeln!(
                    log,
                    "preinit_method={method} status={} stdout={} stderr={}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                )?;
                ensure(
                    output.status.success(),
                    "pre-initialize request terminated fixture",
                )?;
                let responses = parse_fixture_responses(&output.stdout)?;
                ensure(
                    responses.len() == 1,
                    "pre-initialize request omitted its error",
                )?;
                ensure(
                    responses[0]["error"]["code"].as_i64() == Some(-32_601),
                    "pre-initialize request escaped the state guard",
                )?;
            }

            let output = run_fixture(
                &[],
                &[
                    serde_json::json!({
                        "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {},
                    }),
                    serde_json::json!({
                        "jsonrpc": "2.0", "id": 2, "method": "item/cancel",
                        "params": { "requestId": 999 },
                    }),
                    serde_json::json!({
                        "jsonrpc": "2.0", "id": 3, "method": "not/a/method", "params": {},
                    }),
                ],
            )?;
            ensure(
                output.status.success(),
                "fixture error responses terminated the process",
            )?;
            let responses = parse_fixture_responses(&output.stdout)?;
            ensure(responses.len() == 3, "fixture omitted a protocol response")?;
            ensure(
                responses[0]["result"]["protocol"].as_u64() == Some(1),
                "initialize response changed",
            )?;
            ensure(
                responses[1]["error"]["code"].as_i64() == Some(-32_002),
                "non-pending cancellation error code changed",
            )?;
            ensure(
                responses[2]["error"]["code"].as_i64() == Some(-32_601),
                "unknown-method error code changed",
            )?;
            Ok(())
        },
    );
}

#[test]
fn active_proxy_harness_rejects_each_invalid_evaluation_field_independently() {
    run_logged(
        "active-proxy-harness-rejects-each-invalid-evaluation-field-independently",
        |log| {
            for mode in [
                "--wrong-evaluation-decision",
                "--wrong-evaluation-payload-bytes",
            ] {
                let pid_directory = unique_artifact_directory(mode.trim_start_matches("--"))?;
                std::fs::create_dir_all(&pid_directory)?;
                let fixture = FixtureCommand::new(env!("CARGO_BIN_EXE_active-proxy-bench-fixture"))
                    .with_argument(mode)
                    .with_argument("--pid-directory")
                    .with_argument(pid_directory.as_os_str());
                let error = CostHarness::new(fixture, BenchmarkPlan::smoke())?
                    .probe_fixture_lifecycle(FixtureLifecycleProbe::Evaluate)
                    .expect_err("malformed evaluation response was accepted");
                writeln!(log, "mode={mode} error={error:#}")?;
                ensure(
                    matches!(
                        error,
                        BenchmarkError::Protocol(ref message)
                            if message == "fixture returned an invalid no-op evaluation"
                    ),
                    "malformed evaluation response returned the wrong typed error",
                )?;
                assert_recorded_children_reaped(&pid_directory, 1, log)?;
            }
            Ok(())
        },
    );
}

#[test]
fn active_proxy_harness_bounds_initialize_response_wait_and_reaps_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-initialize-response-wait-and-reaps-child",
        "--hang-on-initialize",
        FixtureLifecycleProbe::Initialize,
        FixtureOperation::Initialize,
        false,
    );
}

#[test]
fn active_proxy_harness_bounds_backpressured_request_write_and_reaps_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-backpressured-request-write-and-reaps-child",
        "--stop-reading-after-initialize",
        FixtureLifecycleProbe::Evaluate,
        FixtureOperation::Evaluate,
        true,
    );
}

#[test]
fn active_proxy_harness_bounds_evaluate_response_wait_and_reaps_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-evaluate-response-wait-and-reaps-child",
        "--hang-on-evaluate",
        FixtureLifecycleProbe::Evaluate,
        FixtureOperation::Evaluate,
        false,
    );
}

#[test]
fn active_proxy_harness_bounds_cancel_response_wait_and_reaps_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-cancel-response-wait-and-reaps-child",
        "--hang-on-cancel",
        FixtureLifecycleProbe::Cancellation,
        FixtureOperation::Cancellation,
        false,
    );
}

#[test]
fn active_proxy_harness_bounds_shutdown_response_wait_and_reaps_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-shutdown-response-wait-and-reaps-child",
        "--hang-on-shutdown",
        FixtureLifecycleProbe::Shutdown,
        FixtureOperation::ShutdownRequest,
        false,
    );
}

#[test]
fn active_proxy_harness_bounds_shutdown_exit_wait_and_reaps_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-shutdown-exit-wait-and-reaps-child",
        "--hang-after-shutdown-response",
        FixtureLifecycleProbe::Shutdown,
        FixtureOperation::ShutdownWait,
        false,
    );
}

#[test]
fn active_proxy_harness_bounds_crash_wait_and_reaps_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-crash-wait-and-reaps-child",
        "--hang-on-crash-exit",
        FixtureLifecycleProbe::CrashWait,
        FixtureOperation::CrashWait,
        false,
    );
}

#[test]
fn active_proxy_harness_bounds_concurrent_sessions_and_reaps_every_child() {
    run_deadline_regression(
        "active-proxy-harness-bounds-concurrent-sessions-and-reaps-every-child",
        "--hang-on-evaluate",
        FixtureLifecycleProbe::ConcurrentEvaluate,
        FixtureOperation::Evaluate,
        false,
    );
}

#[test]
fn active_proxy_harness_reports_concurrent_shutdown_failures_and_reaps_every_child() {
    run_deadline_regression(
        "active-proxy-harness-reports-concurrent-shutdown-failures-and-reaps-every-child",
        "--hang-on-shutdown",
        FixtureLifecycleProbe::ConcurrentShutdown,
        FixtureOperation::ShutdownRequest,
        false,
    );
}

#[test]
fn active_proxy_harness_force_termination_closes_pipes_and_reaps_child() {
    run_successful_lifecycle_probe(
        "active-proxy-harness-force-termination-closes-pipes-and-reaps-child",
        &[],
        FixtureLifecycleProbe::ForceTerminate,
    );
}

#[test]
fn active_proxy_harness_distinguishes_fast_response_from_timeout() {
    run_successful_lifecycle_probe(
        "active-proxy-harness-distinguishes-fast-response-from-timeout",
        &["--respond-immediately-to-sleep"],
        FixtureLifecycleProbe::TimeoutResponse,
    );
}

fn run_successful_lifecycle_probe(
    test_name: &str,
    fixture_arguments: &[&str],
    probe: FixtureLifecycleProbe,
) {
    run_logged(test_name, |log| {
        let pid_directory = unique_artifact_directory(test_name)?;
        std::fs::create_dir_all(&pid_directory)?;
        let mut plan = BenchmarkPlan::smoke();
        plan.samples = 1;
        plan.concurrent_session_counts = vec![1];
        plan.fixture_rpc_timeout_millis = 250;
        plan.fixture_process_timeout_millis = 1_000;
        plan.timeout_millis = 25;
        let mut fixture = FixtureCommand::new(env!("CARGO_BIN_EXE_active-proxy-bench-fixture"));
        for argument in fixture_arguments {
            fixture = fixture.with_argument(argument);
        }
        fixture = fixture
            .with_argument("--stall-millis")
            .with_argument("4000")
            .with_argument("--pid-directory")
            .with_argument(pid_directory.as_os_str());
        CostHarness::new(fixture, plan)?.probe_fixture_lifecycle(probe)?;
        assert_recorded_children_reaped(&pid_directory, 1, log)?;
        Ok(())
    });
}

fn run_deadline_regression(
    test_name: &str,
    fixture_mode: &str,
    probe: FixtureLifecycleProbe,
    expected_operation: FixtureOperation,
    use_write_pressure: bool,
) {
    run_logged(test_name, |log| {
        let pid_directory = unique_artifact_directory(test_name)?;
        std::fs::create_dir_all(&pid_directory)?;
        let mut plan = BenchmarkPlan::smoke();
        plan.samples = 1;
        plan.item_sizes_bytes = vec![if use_write_pressure {
            16 * 1024 * 1024
        } else {
            1024
        }];
        plan.ordered_chain_depths = vec![1];
        plan.concurrent_session_counts = vec![3];
        plan.fixture_rpc_timeout_millis = 125;
        plan.fixture_process_timeout_millis = 1_000;
        plan.timeout_millis = 25;
        let fixture = FixtureCommand::new(env!("CARGO_BIN_EXE_active-proxy-bench-fixture"))
            .with_argument(fixture_mode)
            // If the harness regresses, the fixture resumes after four seconds
            // instead of orphaning a permanent sleeper in the test runner.
            .with_argument("--stall-millis")
            .with_argument("4000")
            .with_argument("--pid-directory")
            .with_argument(pid_directory.as_os_str());
        let started = Instant::now();
        let error = CostHarness::new(fixture, plan)?
            .probe_fixture_lifecycle(probe)
            .expect_err("stalled fixture unexpectedly completed its lifecycle probe");
        let elapsed = started.elapsed();
        writeln!(log, "error={error:#}\nelapsed={elapsed:?}")?;
        match error {
            BenchmarkError::FixtureDeadlineExceeded {
                operation,
                timeout_millis,
                child_pid,
            } => {
                ensure(
                    operation == expected_operation,
                    "deadline named the wrong lifecycle phase",
                )?;
                ensure(
                    timeout_millis == 125 || timeout_millis == 1_000,
                    "deadline reported the wrong configured timeout",
                )?;
                ensure(
                    child_pid.is_some(),
                    "deadline omitted the fixture process identifier",
                )?;
            }
            other => return Err(format!("expected typed fixture deadline, got {other:#}").into()),
        }
        ensure(
            elapsed >= Duration::from_millis(75),
            "deadline fired implausibly before the configured timeout",
        )?;
        ensure(
            elapsed < Duration::from_secs(2),
            "deadline/cleanup exceeded its CI-tolerant wall-clock bound",
        )?;
        let expected_children = if matches!(
            probe,
            FixtureLifecycleProbe::ConcurrentEvaluate | FixtureLifecycleProbe::ConcurrentShutdown
        ) {
            3
        } else {
            1
        };
        assert_recorded_children_reaped(&pid_directory, expected_children, log)?;
        Ok(())
    });
}

fn assert_recorded_children_reaped(
    directory: &std::path::Path,
    expected_children: usize,
    log: &mut File,
) -> TestResult {
    let mut pids = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        let pid = std::fs::read_to_string(&path)?.trim().parse::<u32>()?;
        pids.push(pid);
        #[cfg(target_os = "linux")]
        ensure(
            !PathBuf::from(format!("/proc/{pid}")).exists(),
            "a reaped fixture process still exists in /proc",
        )?;
        #[cfg(target_os = "windows")]
        {
            let filter = format!("PID eq {pid}");
            let output = Command::new("tasklist.exe")
                .args(["/FI", &filter, "/FO", "CSV", "/NH"])
                .output()?;
            writeln!(
                log,
                "tasklist_pid={pid} status={} stdout={} stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            )?;
            ensure(
                output.status.success(),
                "tasklist failed while checking child cleanup",
            )?;
            let pid_column = format!(",\"{pid}\",");
            ensure(
                !String::from_utf8_lossy(&output.stdout).contains(&pid_column),
                "a reaped fixture process is still present in the Windows process table",
            )?;
        }
    }
    ensure(
        pids.len() == expected_children,
        "fixture PID evidence count changed",
    )?;
    writeln!(log, "reaped_pids={pids:?}")?;
    Ok(())
}

fn contract_with(change: impl FnOnce(&mut ArchitectureContract)) -> ArchitectureContract {
    let mut contract = ArchitectureContract::v1();
    change(&mut contract);
    contract
}

fn mutate_plan(change: impl FnOnce(&mut BenchmarkPlan)) -> BenchmarkPlan {
    let mut plan = BenchmarkPlan::smoke();
    change(&mut plan);
    plan
}

fn ensure(condition: bool, message: &'static str) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn run_logged(test_name: &str, test: impl FnOnce(&mut File) -> TestResult) {
    let (mut log, path) = unique_log(test_name).expect("create unique test log");
    let outcome = catch_unwind(AssertUnwindSafe(|| test(&mut log)));
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => fail_with_log(log, path, format!("{error:#}")),
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("test panicked with a non-string payload")
                .to_owned();
            fail_with_log(log, path, message);
        }
    }
}

fn unique_log(test_name: &str) -> std::io::Result<(File, PathBuf)> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-active-proxy-bench");
    std::fs::create_dir_all(&directory)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let path = directory.join(format!(
        "{test_name}-{}-{timestamp}.log",
        std::process::id()
    ));
    let log = File::options().write(true).create_new(true).open(&path)?;
    Ok((log, path))
}

fn unique_artifact_path(test_name: &str, extension: &str) -> std::io::Result<PathBuf> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-artifacts/ah-active-proxy-bench");
    std::fs::create_dir_all(&directory)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    Ok(directory.join(format!(
        "{test_name}-{}-{timestamp}.{extension}",
        std::process::id()
    )))
}

fn unique_artifact_directory(test_name: &str) -> std::io::Result<PathBuf> {
    let marker = unique_artifact_path(test_name, "pid-directory")?;
    Ok(marker.with_extension(""))
}

fn run_command_bounded(
    command: &mut Command,
    deadline: Duration,
) -> Result<Output, Box<dyn Error>> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    wait_child_bounded(command.spawn()?, deadline)
}

fn run_fixture(
    arguments: &[&str],
    requests: &[serde_json::Value],
) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_active-proxy-bench-fixture"));
    command
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().ok_or("fixture child omitted stdin")?;
    for request in requests {
        serde_json::to_writer(&mut stdin, request)?;
        stdin.write_all(b"\n")?;
    }
    stdin.flush()?;
    drop(stdin);
    wait_child_bounded(child, Duration::from_secs(5))
}

fn parse_fixture_responses(bytes: &[u8]) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    String::from_utf8(bytes.to_vec())?
        .lines()
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn wait_child_bounded(mut child: Child, deadline: Duration) -> Result<Output, Box<dyn Error>> {
    let started = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if started.elapsed() >= deadline {
            let pid = child.id();
            let kill_error = child.kill().err();
            let output = child.wait_with_output()?;
            return Err(format!(
                "command child {pid} exceeded {deadline:?}; kill_error={kill_error:?}; stdout={}; stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn fail_with_log(mut log: File, path: PathBuf, error: String) -> ! {
    let _ = writeln!(log, "FAILURE: {error}");
    let _ = log.flush();
    drop(log);
    let bytes = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
    panic!(
        "Active Proxy M0 test failed; full output: {} ({bytes} bytes)",
        path.display()
    );
}
