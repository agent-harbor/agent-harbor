// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-tagged cost harness for the M0 subprocess architecture decision.
//!
//! The harness intentionally measures a tiny purpose-built child rather than a
//! production plugin host that does not exist yet. Its report schema survives
//! later host implementations: cold start, warm RPC, serialization, ordered
//! chains, concurrent sessions, timeout, cancellation, and crash/restart remain
//! independently visible instead of being hidden behind one average.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    runtime::Builder,
    time::timeout,
};

/// Payload sizes required by Active Proxy M0.
pub const REQUIRED_ITEM_SIZES_BYTES: &[usize] =
    &[1024, 4 * 1024, 16 * 1024, 64 * 1024, 1024 * 1024];

const REPORT_SCHEMA_VERSION: u32 = 1;
const MAX_BENCHMARK_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
const MAX_SAMPLES_PER_DIMENSION: usize = 10_000;
const MAX_DIMENSION_VALUES: usize = 64;
const MAX_CHAIN_DEPTH: usize = 64;
const MAX_CONCURRENT_SESSIONS: usize = 64;
const MAX_TIMEOUT_MILLIS: u64 = 60_000;
const MIN_LIFECYCLE_DEADLINE_MILLIS: u64 = 10;
const MAX_LIFECYCLE_DEADLINE_MILLIS: u64 = 120_000;
const MAX_FIXTURE_REQUEST_LINE_BYTES: usize = MAX_BENCHMARK_PAYLOAD_BYTES + 64 * 1024;
const MAX_FIXTURE_RESPONSE_LINE_BYTES: usize = 1024 * 1024;

/// The release latency envelope pinned by Active Proxy M0.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseBudget {
    /// Payload to which the warm no-op latency budget applies.
    pub item_bytes: usize,
    pub warm_noop_p95_micros: u64,
    pub warm_noop_p99_micros: u64,
    /// Cold startup is measured but excluded from the response critical path.
    pub cold_start_on_response_path: bool,
}

impl ReleaseBudget {
    #[must_use]
    pub const fn active_proxy_v1() -> Self {
        Self {
            item_bytes: 64 * 1024,
            warm_noop_p95_micros: 5_000,
            warm_noop_p99_micros: 20_000,
            cold_start_on_response_path: false,
        }
    }
}

/// Cross-platform identity recorded with every cost report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformIdentity {
    pub os: String,
    pub architecture: String,
    pub family: String,
    pub pointer_width_bits: u32,
    pub executable_suffix: String,
}

impl PlatformIdentity {
    /// Captures compile/runtime facts without shelling out or requiring network
    /// access, keeping the benchmark hermetic and portable.
    #[must_use]
    pub fn current() -> Self {
        Self {
            os: std::env::consts::OS.to_owned(),
            architecture: std::env::consts::ARCH.to_owned(),
            family: std::env::consts::FAMILY.to_owned(),
            pointer_width_bits: usize::BITS,
            executable_suffix: std::env::consts::EXE_SUFFIX.to_owned(),
        }
    }
}

/// Requested dimensions for one benchmark run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkPlan {
    /// Number of observations recorded for every normal dimension.
    pub samples: usize,
    pub item_sizes_bytes: Vec<usize>,
    pub ordered_chain_depths: Vec<usize>,
    pub concurrent_session_counts: Vec<usize>,
    /// Wall-clock deadline for each fixture write/response RPC. This is
    /// deliberately independent of the timeout scenario being measured.
    pub fixture_rpc_timeout_millis: u64,
    /// Wall-clock deadline for graceful exit, crash observation, and forced
    /// termination/reaping of a fixture process.
    pub fixture_process_timeout_millis: u64,
    pub timeout_millis: u64,
}

impl BenchmarkPlan {
    /// A stable, reasonably quick default suitable for developer and CI
    /// baselines. Release qualification may increase `samples` without changing
    /// the report schema.
    #[must_use]
    pub fn baseline() -> Self {
        Self {
            samples: 20,
            item_sizes_bytes: REQUIRED_ITEM_SIZES_BYTES.to_vec(),
            ordered_chain_depths: vec![1, 2, 4, 8],
            concurrent_session_counts: vec![1, 4, 16],
            fixture_rpc_timeout_millis: 10_000,
            fixture_process_timeout_millis: 10_000,
            timeout_millis: 50,
        }
    }

    /// A minimal plan for automated contract tests. It retains every required
    /// payload size and scenario category; it only lowers repetition and fanout.
    #[must_use]
    pub fn smoke() -> Self {
        Self {
            samples: 2,
            item_sizes_bytes: REQUIRED_ITEM_SIZES_BYTES.to_vec(),
            ordered_chain_depths: vec![1, 2],
            concurrent_session_counts: vec![2],
            fixture_rpc_timeout_millis: 5_000,
            fixture_process_timeout_millis: 5_000,
            timeout_millis: 25,
        }
    }

    pub fn validate(&self) -> Result<(), BenchmarkError> {
        if self.samples == 0 || self.samples > MAX_SAMPLES_PER_DIMENSION {
            return Err(BenchmarkError::InvalidPlan(
                "samples must be within 1 and 10000",
            ));
        }
        if self.item_sizes_bytes.is_empty() || self.item_sizes_bytes.len() > MAX_DIMENSION_VALUES {
            return Err(BenchmarkError::InvalidPlan(
                "item-size dimensions must contain between 1 and 64 values",
            ));
        }
        if self
            .item_sizes_bytes
            .iter()
            .any(|size| *size == 0 || *size > MAX_BENCHMARK_PAYLOAD_BYTES)
        {
            return Err(BenchmarkError::InvalidPlan(
                "item sizes must be within 1 byte and 16 MiB",
            ));
        }
        if self.ordered_chain_depths.is_empty()
            || self.ordered_chain_depths.len() > MAX_DIMENSION_VALUES
            || self
                .ordered_chain_depths
                .iter()
                .any(|depth| *depth == 0 || *depth > MAX_CHAIN_DEPTH)
        {
            return Err(BenchmarkError::InvalidPlan(
                "chain depths must be within 1 and 64",
            ));
        }
        if self.concurrent_session_counts.is_empty()
            || self.concurrent_session_counts.len() > MAX_DIMENSION_VALUES
            || self
                .concurrent_session_counts
                .iter()
                .any(|count| *count == 0 || *count > MAX_CONCURRENT_SESSIONS)
        {
            return Err(BenchmarkError::InvalidPlan(
                "concurrent session counts must be within 1 and 64",
            ));
        }
        if self.timeout_millis == 0 || self.timeout_millis > MAX_TIMEOUT_MILLIS {
            return Err(BenchmarkError::InvalidPlan(
                "timeout must be within 1 and 60000 milliseconds",
            ));
        }
        if !(MIN_LIFECYCLE_DEADLINE_MILLIS..=MAX_LIFECYCLE_DEADLINE_MILLIS)
            .contains(&self.fixture_rpc_timeout_millis)
        {
            return Err(BenchmarkError::InvalidPlan(
                "fixture RPC timeout must be within 10 and 120000 milliseconds",
            ));
        }
        if !(MIN_LIFECYCLE_DEADLINE_MILLIS..=MAX_LIFECYCLE_DEADLINE_MILLIS)
            .contains(&self.fixture_process_timeout_millis)
        {
            return Err(BenchmarkError::InvalidPlan(
                "fixture process timeout must be within 10 and 120000 milliseconds",
            ));
        }
        Ok(())
    }
}

impl Default for BenchmarkPlan {
    fn default() -> Self {
        Self::baseline()
    }
}

/// One independently reported cost dimension.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementKind {
    ColdSpawnAndHandshake,
    WarmNoopRpc,
    JsonEncode,
    JsonDecode,
    OrderedPluginChain,
    ConcurrentSessions,
    TimeoutEnforcement,
    Cancellation,
    CrashAndRestart,
}

/// Nearest-rank duration distribution in nanoseconds.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Distribution {
    pub samples: usize,
    pub min_nanos: u64,
    pub p50_nanos: u64,
    pub p95_nanos: u64,
    pub p99_nanos: u64,
    pub max_nanos: u64,
}

impl Distribution {
    /// Builds an order-independent nearest-rank distribution.
    pub fn from_durations(durations: &[Duration]) -> Result<Self, BenchmarkError> {
        if durations.is_empty() {
            return Err(BenchmarkError::EmptyDistribution);
        }
        let mut nanos = durations
            .iter()
            .map(|duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX))
            .collect::<Vec<_>>();
        nanos.sort_unstable();
        Ok(Self {
            samples: nanos.len(),
            min_nanos: nanos[0],
            p50_nanos: nearest_rank(&nanos, 50),
            p95_nanos: nearest_rank(&nanos, 95),
            p99_nanos: nearest_rank(&nanos, 99),
            max_nanos: nanos[nanos.len() - 1],
        })
    }
}

fn nearest_rank(sorted: &[u64], percentile: usize) -> u64 {
    debug_assert!(!sorted.is_empty());
    debug_assert!((1..=100).contains(&percentile));
    let rank = percentile.saturating_mul(sorted.len()).div_ceil(100);
    sorted[rank.saturating_sub(1)]
}

/// Timing observations for one scenario and dimension value.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    pub kind: MeasurementKind,
    /// Payload size for item/serialization measurements.
    pub item_bytes: Option<usize>,
    /// Number of sequential plugin stages for an ordered-chain measurement.
    pub chain_depth: Option<usize>,
    /// Number of isolated child sessions active for a concurrency measurement.
    pub concurrent_sessions: Option<usize>,
    pub distribution: Distribution,
    /// Semantic outcome so timeout/cancel/crash measurements cannot look
    /// successful merely because they returned quickly.
    pub outcome: String,
}

/// Complete, machine-readable output of one benchmark run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkReport {
    pub schema_version: u32,
    pub platform: PlatformIdentity,
    pub plan: BenchmarkPlan,
    pub release_budget: ReleaseBudget,
    /// Explicitly states that this harness makes no network-latency assumption.
    pub includes_network_latency: bool,
    pub measurements: Vec<Measurement>,
}

impl BenchmarkReport {
    /// Returns the warm 64-KiB measurement used by the release budget, if the
    /// supplied plan included that required dimension.
    #[must_use]
    pub fn release_budget_measurement(&self) -> Option<&Measurement> {
        self.measurements.iter().find(|measurement| {
            measurement.kind == MeasurementKind::WarmNoopRpc
                && measurement.item_bytes == Some(self.release_budget.item_bytes)
        })
    }
}

/// Explicit executable/argument vector for the non-production benchmark child.
///
/// No shell is involved, so a path or argument cannot inject an additional
/// command into the harness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixtureCommand {
    program: PathBuf,
    arguments: Vec<OsString>,
}

impl FixtureCommand {
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            arguments: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_argument(mut self, argument: impl Into<OsString>) -> Self {
        self.arguments.push(argument.into());
        self
    }

    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    #[must_use]
    pub fn arguments(&self) -> &[OsString] {
        &self.arguments
    }
}

/// Lifecycle phase named by a typed fixture deadline error.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixtureOperation {
    Initialize,
    Evaluate,
    Cancellation,
    ShutdownRequest,
    ShutdownWait,
    TimeoutProbe,
    CrashRequest,
    CrashWait,
}

impl std::fmt::Display for FixtureOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Initialize => "initialize",
            Self::Evaluate => "evaluate",
            Self::Cancellation => "cancellation",
            Self::ShutdownRequest => "shutdown_request",
            Self::ShutdownWait => "shutdown_wait",
            Self::TimeoutProbe => "timeout_probe",
            Self::CrashRequest => "crash_request",
            Self::CrashWait => "crash_wait",
        })
    }
}

/// Targeted lifecycle paths used by the fixture conformance regressions.
///
/// The probes are intentionally part of this non-production harness API. They
/// let CI exercise one failure boundary without first running unrelated cost
/// dimensions or weakening the benchmark's normal end-to-end acceptance test.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FixtureLifecycleProbe {
    Initialize,
    Evaluate,
    Cancellation,
    Shutdown,
    CrashWait,
    ConcurrentEvaluate,
    ConcurrentShutdown,
    ForceTerminate,
    TimeoutResponse,
}

#[derive(Clone, Copy)]
struct LifecycleDeadlines {
    rpc: Duration,
    process: Duration,
}

/// Runs the M0 cost plan against a purpose-built no-op subprocess fixture.
pub struct CostHarness {
    fixture: FixtureCommand,
    plan: BenchmarkPlan,
}

impl CostHarness {
    pub fn new(fixture: FixtureCommand, plan: BenchmarkPlan) -> Result<Self, BenchmarkError> {
        plan.validate()?;
        Ok(Self { fixture, plan })
    }

    /// Executes all required dimensions and returns one platform-tagged report.
    pub fn run(&self) -> Result<BenchmarkReport, BenchmarkError> {
        self.runtime()?.block_on(self.run_async())
    }

    /// Runs one fixture lifecycle path with the same deadlines and cleanup as
    /// the cost measurements.
    pub fn probe_fixture_lifecycle(
        &self,
        probe: FixtureLifecycleProbe,
    ) -> Result<(), BenchmarkError> {
        self.prepare_probe(probe, self.deadlines())?.run()
    }

    /// Spawns (and, unless initialization itself is probed, initializes) the
    /// children of one lifecycle probe without starting the probed operation.
    ///
    /// Setup RPCs and waits use `setup_deadline`; the probed operation run by
    /// [`PreparedLifecycleProbe::run`] uses the plan's fixture deadlines. A
    /// caller can therefore bound exactly the operation under test instead of
    /// also charging it with process creation, which a loaded host can stretch
    /// by seconds.
    pub fn prepare_fixture_lifecycle_probe(
        &self,
        probe: FixtureLifecycleProbe,
        setup_deadline: Duration,
    ) -> Result<PreparedLifecycleProbe, BenchmarkError> {
        self.prepare_probe(
            probe,
            LifecycleDeadlines {
                rpc: setup_deadline,
                process: setup_deadline,
            },
        )
    }

    fn prepare_probe(
        &self,
        probe: FixtureLifecycleProbe,
        setup: LifecycleDeadlines,
    ) -> Result<PreparedLifecycleProbe, BenchmarkError> {
        // Build the payload before any child starts: a fixture that stalls
        // right after initialization must not also wait for this allocation.
        let payload = "x".repeat(*self.plan.item_sizes_bytes.iter().max().unwrap_or(&1));
        let runtime = self.runtime()?;
        let children = runtime.block_on(self.prepare_probe_children(probe, setup))?;
        Ok(PreparedLifecycleProbe {
            children,
            runtime,
            probe,
            deadlines: self.deadlines(),
            payload,
            timeout: Duration::from_millis(self.plan.timeout_millis),
        })
    }

    fn runtime(&self) -> Result<tokio::runtime::Runtime, BenchmarkError> {
        Builder::new_current_thread().enable_all().build().map_err(BenchmarkError::Io)
    }

    const fn deadlines(&self) -> LifecycleDeadlines {
        LifecycleDeadlines {
            rpc: Duration::from_millis(self.plan.fixture_rpc_timeout_millis),
            process: Duration::from_millis(self.plan.fixture_process_timeout_millis),
        }
    }

    async fn run_async(&self) -> Result<BenchmarkReport, BenchmarkError> {
        let mut measurements = Vec::new();
        measurements.push(self.measure_cold_spawn_and_handshake().await?);
        measurements.extend(self.measure_json_round_trips()?);
        measurements.extend(self.measure_warm_noop_rpc().await?);
        measurements.extend(self.measure_ordered_chains().await?);
        measurements.extend(self.measure_concurrent_sessions().await?);
        measurements.push(self.measure_timeout().await?);
        measurements.push(self.measure_cancellation().await?);
        measurements.push(self.measure_crash_and_restart().await?);

        Ok(BenchmarkReport {
            schema_version: REPORT_SCHEMA_VERSION,
            platform: PlatformIdentity::current(),
            plan: self.plan.clone(),
            release_budget: ReleaseBudget::active_proxy_v1(),
            includes_network_latency: false,
            measurements,
        })
    }

    async fn fixture(&self) -> Result<FixtureClient, BenchmarkError> {
        self.fixture_with(self.deadlines()).await
    }

    async fn fixture_with(
        &self,
        deadlines: LifecycleDeadlines,
    ) -> Result<FixtureClient, BenchmarkError> {
        FixtureClient::spawn(&self.fixture, deadlines).await
    }

    async fn measure_cold_spawn_and_handshake(&self) -> Result<Measurement, BenchmarkError> {
        let mut samples = Vec::with_capacity(self.plan.samples);
        for _ in 0..self.plan.samples {
            let started = Instant::now();
            let mut child = self.fixture().await?;
            child.initialize().await?;
            samples.push(started.elapsed());
            child.shutdown().await?;
        }
        measurement(
            MeasurementKind::ColdSpawnAndHandshake,
            None,
            None,
            None,
            samples,
            "spawned_and_initialized",
        )
    }

    fn measure_json_round_trips(&self) -> Result<Vec<Measurement>, BenchmarkError> {
        let mut measurements = Vec::with_capacity(self.plan.item_sizes_bytes.len() * 2);
        for &item_bytes in &self.plan.item_sizes_bytes {
            let payload = "x".repeat(item_bytes);
            let value = json!({
                "id": 1,
                "method": "item/evaluate",
                "params": { "payload": payload },
            });

            let mut encoded_samples = Vec::with_capacity(self.plan.samples);
            let mut encoded = Vec::new();
            for _ in 0..self.plan.samples {
                let started = Instant::now();
                encoded = serde_json::to_vec(&value)?;
                encoded_samples.push(started.elapsed());
            }
            measurements.push(measurement(
                MeasurementKind::JsonEncode,
                Some(item_bytes),
                None,
                None,
                encoded_samples,
                "encoded",
            )?);

            let mut decoded_samples = Vec::with_capacity(self.plan.samples);
            for _ in 0..self.plan.samples {
                let started = Instant::now();
                let decoded: Value = serde_json::from_slice(&encoded)?;
                decoded_samples.push(started.elapsed());
                if decoded["params"]["payload"].as_str().map(str::len) != Some(item_bytes) {
                    return Err(BenchmarkError::Protocol(
                        "JSON round trip changed the benchmark payload".to_owned(),
                    ));
                }
            }
            measurements.push(measurement(
                MeasurementKind::JsonDecode,
                Some(item_bytes),
                None,
                None,
                decoded_samples,
                "decoded",
            )?);
        }
        Ok(measurements)
    }

    async fn measure_warm_noop_rpc(&self) -> Result<Vec<Measurement>, BenchmarkError> {
        let mut child = self.fixture().await?;
        child.initialize().await?;
        let mut measurements = Vec::with_capacity(self.plan.item_sizes_bytes.len());
        for &item_bytes in &self.plan.item_sizes_bytes {
            let payload = "x".repeat(item_bytes);
            let mut samples = Vec::with_capacity(self.plan.samples);
            for _ in 0..self.plan.samples {
                let started = Instant::now();
                child.evaluate(&payload).await?;
                samples.push(started.elapsed());
            }
            measurements.push(measurement(
                MeasurementKind::WarmNoopRpc,
                Some(item_bytes),
                None,
                None,
                samples,
                "unchanged",
            )?);
        }
        child.shutdown().await?;
        Ok(measurements)
    }

    async fn measure_ordered_chains(&self) -> Result<Vec<Measurement>, BenchmarkError> {
        let payload = "x".repeat(64 * 1024);
        let mut measurements = Vec::with_capacity(self.plan.ordered_chain_depths.len());
        for &chain_depth in &self.plan.ordered_chain_depths {
            let mut children = Vec::with_capacity(chain_depth);
            for _ in 0..chain_depth {
                let mut child = match self.fixture().await {
                    Ok(child) => child,
                    Err(error) => return cleanup_clients_after_error(&mut children, error).await,
                };
                if let Err(error) = child.initialize().await {
                    children.push(child);
                    return cleanup_clients_after_error(&mut children, error).await;
                }
                children.push(child);
            }
            let mut samples = Vec::with_capacity(self.plan.samples);
            for _ in 0..self.plan.samples {
                let started = Instant::now();
                for child in &mut children {
                    if let Err(error) = child.evaluate(&payload).await {
                        return cleanup_clients_after_error(&mut children, error).await;
                    }
                }
                samples.push(started.elapsed());
            }
            shutdown_clients(&mut children).await?;
            measurements.push(measurement(
                MeasurementKind::OrderedPluginChain,
                Some(payload.len()),
                Some(chain_depth),
                None,
                samples,
                "all_stages_unchanged_in_order",
            )?);
        }
        Ok(measurements)
    }

    async fn measure_concurrent_sessions(&self) -> Result<Vec<Measurement>, BenchmarkError> {
        let mut measurements = Vec::with_capacity(self.plan.concurrent_session_counts.len());
        for &session_count in &self.plan.concurrent_session_counts {
            let mut children = self.initialized_clients(session_count, self.deadlines()).await?;
            let mut samples = Vec::with_capacity(session_count * self.plan.samples);
            let payload = "x".repeat(64 * 1024);
            for _ in 0..self.plan.samples {
                let results = join_all(children.iter_mut().map(|child| async {
                    let started = Instant::now();
                    child.evaluate(&payload).await.map(|()| started.elapsed())
                }))
                .await;
                for result in results {
                    match result {
                        Ok(duration) => samples.push(duration),
                        Err(error) => {
                            return cleanup_clients_after_error(&mut children, error).await;
                        }
                    }
                }
            }
            shutdown_clients(&mut children).await?;
            measurements.push(measurement(
                MeasurementKind::ConcurrentSessions,
                Some(payload.len()),
                None,
                Some(session_count),
                samples,
                "isolated_sessions_completed",
            )?);
        }
        Ok(measurements)
    }

    async fn measure_timeout(&self) -> Result<Measurement, BenchmarkError> {
        let mut samples = Vec::with_capacity(self.plan.samples);
        let timeout = Duration::from_millis(self.plan.timeout_millis);
        for _ in 0..self.plan.samples {
            let mut child = self.fixture().await?;
            child.initialize().await?;
            let started = Instant::now();
            let timed_out = child.request_expected_timeout(timeout).await?;
            samples.push(started.elapsed());
            if !timed_out {
                return Err(BenchmarkError::Protocol(
                    "timeout fixture replied before its deadline".to_owned(),
                ));
            }
        }
        measurement(
            MeasurementKind::TimeoutEnforcement,
            None,
            None,
            None,
            samples,
            "deadline_expired_and_child_terminated",
        )
    }

    async fn measure_cancellation(&self) -> Result<Measurement, BenchmarkError> {
        let mut child = self.fixture().await?;
        child.initialize().await?;
        let mut samples = Vec::with_capacity(self.plan.samples);
        for _ in 0..self.plan.samples {
            let started = Instant::now();
            child.defer_then_cancel().await?;
            samples.push(started.elapsed());
        }
        child.shutdown().await?;
        measurement(
            MeasurementKind::Cancellation,
            None,
            None,
            None,
            samples,
            "pending_request_cancelled",
        )
    }

    async fn measure_crash_and_restart(&self) -> Result<Measurement, BenchmarkError> {
        let mut samples = Vec::with_capacity(self.plan.samples);
        for _ in 0..self.plan.samples {
            let mut child = self.fixture().await?;
            child.initialize().await?;
            let started = Instant::now();
            child.crash_and_wait().await?;
            let mut replacement = self.fixture().await?;
            replacement.initialize().await?;
            replacement.evaluate("replacement-generation").await?;
            samples.push(started.elapsed());
            replacement.shutdown().await?;
        }
        measurement(
            MeasurementKind::CrashAndRestart,
            None,
            None,
            None,
            samples,
            "crash_observed_and_replacement_initialized",
        )
    }

    async fn initialized_clients(
        &self,
        count: usize,
        deadlines: LifecycleDeadlines,
    ) -> Result<Vec<FixtureClient>, BenchmarkError> {
        let mut children = Vec::with_capacity(count);
        for _ in 0..count {
            let mut child = match self.fixture_with(deadlines).await {
                Ok(child) => child,
                Err(error) => return cleanup_clients_after_error(&mut children, error).await,
            };
            if let Err(error) = child.initialize().await {
                children.push(child);
                return cleanup_clients_after_error(&mut children, error).await;
            }
            children.push(child);
        }
        Ok(children)
    }

    async fn prepare_probe_children(
        &self,
        probe: FixtureLifecycleProbe,
        setup: LifecycleDeadlines,
    ) -> Result<Vec<FixtureClient>, BenchmarkError> {
        match probe {
            FixtureLifecycleProbe::ConcurrentEvaluate
            | FixtureLifecycleProbe::ConcurrentShutdown => {
                self.initialized_clients(self.plan.concurrent_session_counts[0], setup).await
            }
            // Initialization is itself the probed operation.
            FixtureLifecycleProbe::Initialize => Ok(vec![self.fixture_with(setup).await?]),
            _ => self.initialized_clients(1, setup).await,
        }
    }
}

/// Children of one fixture lifecycle probe, spawned and ready, whose probed
/// operation has not started yet. Created by
/// [`CostHarness::prepare_fixture_lifecycle_probe`].
pub struct PreparedLifecycleProbe {
    // Declared before `runtime`: an unrun probe drops, and so `kill_on_drop`
    // kills, its children while their runtime still exists.
    children: Vec<FixtureClient>,
    runtime: tokio::runtime::Runtime,
    probe: FixtureLifecycleProbe,
    deadlines: LifecycleDeadlines,
    payload: String,
    timeout: Duration,
}

impl PreparedLifecycleProbe {
    /// Runs the probed operation under the plan's fixture deadlines. Returns
    /// only after every child exited or was killed and reaped, so the caller
    /// observes the operation's deadline and cleanup, not process creation.
    pub fn run(self) -> Result<(), BenchmarkError> {
        let Self {
            mut children,
            runtime,
            probe,
            deadlines,
            payload,
            timeout,
        } = self;
        for child in &mut children {
            child.deadlines = deadlines;
        }
        runtime.block_on(run_probe_operation(&mut children, probe, &payload, timeout))
    }
}

async fn run_probe_operation(
    children: &mut [FixtureClient],
    probe: FixtureLifecycleProbe,
    payload: &str,
    timeout: Duration,
) -> Result<(), BenchmarkError> {
    if matches!(
        probe,
        FixtureLifecycleProbe::ConcurrentEvaluate | FixtureLifecycleProbe::ConcurrentShutdown
    ) {
        if probe == FixtureLifecycleProbe::ConcurrentShutdown {
            return shutdown_clients(children).await;
        }
        let results = join_all(children.iter_mut().map(|child| child.evaluate(payload))).await;
        if let Some(error) = results.into_iter().find_map(Result::err) {
            return cleanup_clients_after_error(children, error).await;
        }
        return shutdown_clients(children).await;
    }

    let child = &mut children[0];
    match probe {
        FixtureLifecycleProbe::Initialize => {
            child.initialize().await?;
            child.shutdown().await
        }
        FixtureLifecycleProbe::Evaluate => {
            child.evaluate(payload).await?;
            child.shutdown().await
        }
        FixtureLifecycleProbe::Cancellation => {
            child.defer_then_cancel().await?;
            child.shutdown().await
        }
        FixtureLifecycleProbe::Shutdown => child.shutdown().await,
        FixtureLifecycleProbe::CrashWait => child.crash_and_wait().await,
        FixtureLifecycleProbe::ForceTerminate => {
            let child_pid = child.child.id();
            child.force_terminate().await.map_err(|cleanup| {
                BenchmarkError::FixtureCleanupFailed {
                    operation: FixtureOperation::ShutdownWait,
                    child_pid,
                    primary: "explicit forced-termination probe".to_owned(),
                    cleanup,
                }
            })?;
            if !fixture_is_fully_terminated(
                child.terminated,
                child.stdin.is_some(),
                child.stdout.is_some(),
            ) {
                return Err(BenchmarkError::Protocol(
                    "forced fixture termination did not close pipes and reap the child".to_owned(),
                ));
            }
            Ok(())
        }
        FixtureLifecycleProbe::TimeoutResponse => {
            let timed_out = child.request_expected_timeout(timeout).await?;
            if timed_out {
                return child
                    .cleanup_after_error(
                        BenchmarkError::Protocol(
                            "fixture unexpectedly timed out during the fast-response probe"
                                .to_owned(),
                        ),
                        FixtureOperation::TimeoutProbe,
                    )
                    .await;
            }
            child.shutdown().await
        }
        FixtureLifecycleProbe::ConcurrentEvaluate | FixtureLifecycleProbe::ConcurrentShutdown => {
            unreachable!()
        }
    }
}

fn measurement(
    kind: MeasurementKind,
    item_bytes: Option<usize>,
    chain_depth: Option<usize>,
    concurrent_sessions: Option<usize>,
    samples: Vec<Duration>,
    outcome: impl Into<String>,
) -> Result<Measurement, BenchmarkError> {
    Ok(Measurement {
        kind,
        item_bytes,
        chain_depth,
        concurrent_sessions,
        distribution: Distribution::from_durations(&samples)?,
        outcome: outcome.into(),
    })
}

struct FixtureClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    next_id: u64,
    terminated: bool,
    deadlines: LifecycleDeadlines,
}

impl FixtureClient {
    async fn spawn(
        command: &FixtureCommand,
        deadlines: LifecycleDeadlines,
    ) -> Result<Self, BenchmarkError> {
        let mut child = Command::new(&command.program)
            .args(&command.arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| BenchmarkError::Spawn {
                program: command.program.clone(),
                source,
            })?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let mut client = Self {
            child,
            stdin,
            stdout: stdout.map(BufReader::new),
            next_id: 1,
            terminated: false,
            deadlines,
        };
        if let Some(pipe) = missing_pipe(client.stdin.is_some(), client.stdout.is_some()) {
            return client
                .cleanup_after_error(
                    BenchmarkError::MissingPipe(pipe),
                    FixtureOperation::Initialize,
                )
                .await;
        }
        Ok(client)
    }

    async fn initialize(&mut self) -> Result<(), BenchmarkError> {
        let result = self
            .request(
                FixtureOperation::Initialize,
                "initialize",
                json!({ "protocol": 1 }),
                self.deadlines.rpc,
            )
            .await?;
        if result["protocol"].as_u64() != Some(1) {
            return self
                .cleanup_after_error(
                    BenchmarkError::Protocol(
                        "fixture negotiated an unexpected protocol".to_owned(),
                    ),
                    FixtureOperation::Initialize,
                )
                .await;
        }
        Ok(())
    }

    async fn evaluate(&mut self, payload: &str) -> Result<(), BenchmarkError> {
        let result = self
            .request(
                FixtureOperation::Evaluate,
                "item/evaluate",
                json!({ "payload": payload }),
                self.deadlines.rpc,
            )
            .await?;
        if result["decision"].as_str() != Some("unchanged")
            || result["payloadBytes"].as_u64()
                != Some(u64::try_from(payload.len()).unwrap_or(u64::MAX))
        {
            return self
                .cleanup_after_error(
                    BenchmarkError::Protocol(
                        "fixture returned an invalid no-op evaluation".to_owned(),
                    ),
                    FixtureOperation::Evaluate,
                )
                .await;
        }
        Ok(())
    }

    async fn shutdown(&mut self) -> Result<(), BenchmarkError> {
        if self.terminated {
            return Ok(());
        }
        let result = self
            .request(
                FixtureOperation::ShutdownRequest,
                "shutdown",
                json!({}),
                self.deadlines.rpc,
            )
            .await?;
        if result["accepted"].as_bool() != Some(true) {
            return self
                .cleanup_after_error(
                    BenchmarkError::Protocol("fixture rejected graceful shutdown".to_owned()),
                    FixtureOperation::ShutdownRequest,
                )
                .await;
        }
        self.close_pipes();
        let status = self.wait_for_exit(FixtureOperation::ShutdownWait).await?;
        if !status.success() {
            return Err(BenchmarkError::Protocol(format!(
                "fixture exited unsuccessfully during shutdown: {status}"
            )));
        }
        Ok(())
    }

    async fn crash_and_wait(&mut self) -> Result<(), BenchmarkError> {
        let id = self
            .send_request(
                FixtureOperation::CrashRequest,
                "test/crash",
                json!({}),
                self.deadlines.rpc,
            )
            .await?;
        self.close_pipes();
        let status = self.wait_for_exit(FixtureOperation::CrashWait).await?;
        if status.success() {
            return Err(BenchmarkError::Protocol(format!(
                "crash request {id} exited successfully"
            )));
        }
        Ok(())
    }

    async fn defer_then_cancel(&mut self) -> Result<(), BenchmarkError> {
        let deferred_id = self
            .send_request(
                FixtureOperation::Cancellation,
                "item/evaluate",
                json!({ "defer": true }),
                self.deadlines.rpc,
            )
            .await?;
        let result = self
            .request(
                FixtureOperation::Cancellation,
                "item/cancel",
                json!({ "requestId": deferred_id }),
                self.deadlines.rpc,
            )
            .await?;
        if result["cancelledRequestId"].as_u64() != Some(deferred_id) {
            return self
                .cleanup_after_error(
                    BenchmarkError::Protocol(
                        "fixture cancelled the wrong pending request".to_owned(),
                    ),
                    FixtureOperation::Cancellation,
                )
                .await;
        }
        Ok(())
    }

    async fn request_expected_timeout(
        &mut self,
        deadline: Duration,
    ) -> Result<bool, BenchmarkError> {
        match self
            .request(
                FixtureOperation::TimeoutProbe,
                "test/sleep",
                json!({ "millis": deadline.as_millis().saturating_mul(20) }),
                deadline,
            )
            .await
        {
            Err(BenchmarkError::FixtureDeadlineExceeded {
                operation: FixtureOperation::TimeoutProbe,
                ..
            }) => Ok(true),
            Ok(_) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn request(
        &mut self,
        operation: FixtureOperation,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, BenchmarkError> {
        let (id, request) = encode_request_with_limit(
            &mut self.next_id,
            method,
            params,
            MAX_FIXTURE_REQUEST_LINE_BYTES,
        )?;
        let result = timeout(deadline, async {
            self.write_request(operation, &request).await?;
            self.read_response(operation, id).await
        })
        .await;
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => self.cleanup_after_error(error, operation).await,
            Err(_) => {
                let error = self.deadline_error(operation, deadline);
                self.cleanup_after_error(error, operation).await
            }
        }
    }

    async fn send_request(
        &mut self,
        operation: FixtureOperation,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<u64, BenchmarkError> {
        let (id, request) = encode_request_with_limit(
            &mut self.next_id,
            method,
            params,
            MAX_FIXTURE_REQUEST_LINE_BYTES,
        )?;
        match timeout(deadline, self.write_request(operation, &request)).await {
            Ok(Ok(())) => Ok(id),
            Ok(Err(error)) => self.cleanup_after_error(error, operation).await,
            Err(_) => {
                let error = self.deadline_error(operation, deadline);
                self.cleanup_after_error(error, operation).await
            }
        }
    }

    async fn write_request(
        &mut self,
        operation: FixtureOperation,
        request: &[u8],
    ) -> Result<(), BenchmarkError> {
        let stdin = self.stdin.as_mut().ok_or(BenchmarkError::MissingPipe("stdin"))?;
        stdin
            .write_all(request)
            .await
            .map_err(|source| BenchmarkError::FixtureIo { operation, source })?;
        stdin
            .flush()
            .await
            .map_err(|source| BenchmarkError::FixtureIo { operation, source })
    }

    async fn read_response(
        &mut self,
        operation: FixtureOperation,
        expected_id: u64,
    ) -> Result<Value, BenchmarkError> {
        let stdout = self.stdout.as_mut().ok_or(BenchmarkError::MissingPipe("stdout"))?;
        read_response_line_with_limit(
            stdout,
            expected_id,
            operation,
            MAX_FIXTURE_RESPONSE_LINE_BYTES,
        )
        .await
    }

    async fn wait_for_exit(
        &mut self,
        operation: FixtureOperation,
    ) -> Result<std::process::ExitStatus, BenchmarkError> {
        match timeout(self.deadlines.process, self.child.wait()).await {
            Ok(Ok(status)) => {
                self.terminated = true;
                Ok(status)
            }
            Ok(Err(source)) => {
                let error = BenchmarkError::FixtureIo { operation, source };
                self.cleanup_after_error(error, operation).await
            }
            Err(_) => {
                let error = self.deadline_error(operation, self.deadlines.process);
                self.cleanup_after_error(error, operation).await
            }
        }
    }

    fn deadline_error(&self, operation: FixtureOperation, deadline: Duration) -> BenchmarkError {
        BenchmarkError::FixtureDeadlineExceeded {
            operation,
            timeout_millis: u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            child_pid: self.child.id(),
        }
    }

    async fn cleanup_after_error<T>(
        &mut self,
        primary: BenchmarkError,
        operation: FixtureOperation,
    ) -> Result<T, BenchmarkError> {
        let child_pid = self.child.id();
        match self.force_terminate().await {
            Ok(()) => Err(primary),
            Err(cleanup) => Err(BenchmarkError::FixtureCleanupFailed {
                operation,
                child_pid,
                primary: primary.to_string(),
                cleanup,
            }),
        }
    }

    async fn force_terminate(&mut self) -> Result<(), String> {
        if self.terminated {
            return Ok(());
        }
        self.close_pipes();
        let inspection = self.child.try_wait();
        if observed_exit(&inspection) {
            self.terminated = true;
            return Ok(());
        }
        // A failed status query must not prevent the kill attempt. Retain it
        // for the cleanup diagnostic if killing/reaping also fails.
        let inspection_failure = inspection.err();
        if let Err(error) = self.child.start_kill() {
            if observed_exit(&self.child.try_wait()) {
                self.terminated = true;
                return Ok(());
            }
            let inspection = inspection_failure
                .map(|failure| format!("; prior status query failed: {failure}"))
                .unwrap_or_default();
            return Err(format!("failed to kill fixture: {error}{inspection}"));
        }
        match timeout(self.deadlines.process, self.child.wait()).await {
            Ok(Ok(_)) => {
                self.terminated = true;
                Ok(())
            }
            Ok(Err(error)) => Err(format!("failed to reap killed fixture: {error}")),
            Err(_) => Err(format!(
                "killed fixture was not reaped within {} ms",
                self.deadlines.process.as_millis()
            )),
        }
    }

    fn close_pipes(&mut self) {
        self.stdin.take();
        self.stdout.take();
    }
}

fn encode_request_with_limit(
    next_id: &mut u64,
    method: &str,
    params: Value,
    maximum_bytes: usize,
) -> Result<(u64, Vec<u8>), BenchmarkError> {
    let id = *next_id;
    *next_id = next_id.checked_add(1).ok_or(BenchmarkError::RequestIdExhausted)?;
    let mut request = serde_json::to_vec(
        &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
    )?;
    request.push(b'\n');
    if request.len() > maximum_bytes {
        return Err(BenchmarkError::Protocol(format!(
            "fixture request exceeded the {maximum_bytes}-byte line limit"
        )));
    }
    Ok((id, request))
}

fn missing_pipe(stdin_present: bool, stdout_present: bool) -> Option<&'static str> {
    if !stdin_present {
        Some("stdin")
    } else if !stdout_present {
        Some("stdout")
    } else {
        None
    }
}

fn observed_exit<T, E>(inspection: &Result<Option<T>, E>) -> bool {
    matches!(inspection, Ok(Some(_)))
}

fn fixture_is_fully_terminated(terminated: bool, stdin_open: bool, stdout_open: bool) -> bool {
    terminated && !stdin_open && !stdout_open
}

async fn read_response_line_with_limit<R>(
    stdout: &mut R,
    expected_id: u64,
    operation: FixtureOperation,
    maximum_bytes: usize,
) -> Result<Value, BenchmarkError>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::with_capacity(8 * 1024);
    // The CLI permits an explicit fixture executable for reproducible package
    // layouts. Bound that peer's response before allocating the full line so a
    // malformed fixture cannot turn the measurement harness into a memory sink.
    loop {
        let available = stdout
            .fill_buf()
            .await
            .map_err(|source| BenchmarkError::FixtureIo { operation, source })?;
        if available.is_empty() {
            return Err(BenchmarkError::UnexpectedEof);
        }
        let consumed = available
            .iter()
            .position(|byte| matches!(*byte, b'\n'))
            .map_or(available.len(), |index| index.saturating_add(1));
        if consumed == 0 {
            return Err(BenchmarkError::Protocol(
                "fixture response reader made no progress".to_owned(),
            ));
        }
        if line.len().saturating_add(consumed) > maximum_bytes {
            return Err(BenchmarkError::Protocol(
                "fixture response exceeded the 1-MiB line limit".to_owned(),
            ));
        }
        line.extend_from_slice(&available[..consumed]);
        stdout.consume(consumed);
        if matches!(line.last(), Some(b'\n')) {
            break;
        }
    }
    let response: Value = serde_json::from_slice(&line)?;
    if response["jsonrpc"].as_str() != Some("2.0") {
        return Err(BenchmarkError::Protocol(
            "fixture response is not JSON-RPC 2.0".to_owned(),
        ));
    }
    if response["id"].as_u64() != Some(expected_id) {
        return Err(BenchmarkError::Protocol(format!(
            "expected response id {expected_id}, got {}",
            response["id"]
        )));
    }
    if !response["error"].is_null() {
        return Err(BenchmarkError::Protocol(format!(
            "fixture returned an error: {}",
            response["error"]
        )));
    }
    response
        .get("result")
        .cloned()
        .ok_or_else(|| BenchmarkError::Protocol("fixture omitted response result".to_owned()))
}

async fn cleanup_clients_after_error<T>(
    children: &mut [FixtureClient],
    primary: BenchmarkError,
) -> Result<T, BenchmarkError> {
    let operation = primary.fixture_operation().unwrap_or(FixtureOperation::Evaluate);
    let mut cleanup_failures = Vec::new();
    let mut failed_pid = None;
    for child in children {
        if let Err(cleanup) = child.force_terminate().await {
            failed_pid = child.child.id();
            cleanup_failures.push(cleanup);
        }
    }
    if cleanup_failures.is_empty() {
        Err(primary)
    } else {
        Err(BenchmarkError::FixtureCleanupFailed {
            operation,
            child_pid: failed_pid,
            primary: primary.to_string(),
            cleanup: cleanup_failures.join("; "),
        })
    }
}

async fn shutdown_clients(children: &mut [FixtureClient]) -> Result<(), BenchmarkError> {
    let mut first_error = None;
    for child in children {
        if let Err(error) = child.shutdown().await {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Failures from plan validation, child I/O, protocol verification, or report
/// serialization.
#[derive(Debug, Error)]
pub enum BenchmarkError {
    #[error("invalid benchmark plan: {0}")]
    InvalidPlan(&'static str),
    #[error("cannot spawn benchmark fixture {program}: {source}")]
    Spawn {
        program: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("benchmark child did not expose its {0} pipe")]
    MissingPipe(&'static str),
    #[error("benchmark child closed stdout before replying")]
    UnexpectedEof,
    #[error("benchmark fixture protocol violation: {0}")]
    Protocol(String),
    #[error(
        "benchmark fixture child {child_pid:?} exceeded the {timeout_millis} ms {operation} deadline"
    )]
    FixtureDeadlineExceeded {
        operation: FixtureOperation,
        timeout_millis: u64,
        /// OS process identifier captured before the exact child was killed
        /// and reaped. `None` is possible only on unsupported process backends.
        child_pid: Option<u32>,
    },
    #[error("benchmark fixture I/O failed during {operation}: {source}")]
    FixtureIo {
        operation: FixtureOperation,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "benchmark fixture child {child_pid:?} cleanup failed after {operation}: {cleanup}; original failure: {primary}"
    )]
    FixtureCleanupFailed {
        operation: FixtureOperation,
        child_pid: Option<u32>,
        primary: String,
        cleanup: String,
    },
    #[error("request correlation id exhausted")]
    RequestIdExhausted,
    #[error("cannot build a distribution without observations")]
    EmptyDistribution,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl BenchmarkError {
    fn fixture_operation(&self) -> Option<FixtureOperation> {
        match self {
            Self::FixtureDeadlineExceeded { operation, .. }
            | Self::FixtureIo { operation, .. }
            | Self::FixtureCleanupFailed { operation, .. } => Some(*operation),
            _ => None,
        }
    }
}

/// Returns a sibling executable path for packaged or `cargo build --bins`
/// layouts. Callers may override it with [`FixtureCommand::new`].
pub fn sibling_fixture_path(current_executable: &Path) -> Result<PathBuf, BenchmarkError> {
    let directory = current_executable.parent().ok_or_else(|| {
        BenchmarkError::Protocol("benchmark executable has no parent directory".to_owned())
    })?;
    Ok(directory.join(format!(
        "active-proxy-bench-fixture{}",
        std::env::consts::EXE_SUFFIX
    )))
}

/// Converts an OS string to a display-safe value for diagnostics only.
#[must_use]
pub fn display_os(value: &OsStr) -> String {
    value.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::{OsStr, OsString},
        fs::File,
        io::Write,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use serde_json::{Value, json};
    use tokio::{io::BufReader, runtime::Builder};

    use super::{
        BenchmarkError, BenchmarkPlan, FixtureCommand, FixtureOperation,
        MAX_BENCHMARK_PAYLOAD_BYTES, MAX_FIXTURE_REQUEST_LINE_BYTES,
        MAX_FIXTURE_RESPONSE_LINE_BYTES, REQUIRED_ITEM_SIZES_BYTES, display_os,
        encode_request_with_limit, fixture_is_fully_terminated, missing_pipe, observed_exit,
        read_response_line_with_limit, sibling_fixture_path,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn static_cost_contract_accessors_and_error_classification_are_exact() {
        run_logged("benchmark-static-contract", |log| {
            ensure(
                MAX_FIXTURE_REQUEST_LINE_BYTES == 16 * 1024 * 1024 + 64 * 1024,
                "fixture request cap changed",
            )?;
            ensure(
                MAX_FIXTURE_RESPONSE_LINE_BYTES == 1024 * 1024,
                "fixture response cap changed",
            )?;
            ensure(
                MAX_BENCHMARK_PAYLOAD_BYTES == 16 * 1024 * 1024,
                "benchmark payload cap changed",
            )?;

            let smoke = BenchmarkPlan::smoke();
            ensure(smoke.samples == 2, "smoke sample count changed")?;
            ensure(
                smoke.item_sizes_bytes == REQUIRED_ITEM_SIZES_BYTES,
                "smoke payload dimensions changed",
            )?;
            ensure(
                smoke.ordered_chain_depths == [1, 2],
                "smoke chain dimensions changed",
            )?;
            ensure(
                smoke.concurrent_session_counts == [2],
                "smoke concurrency dimensions changed",
            )?;
            ensure(
                smoke.fixture_rpc_timeout_millis == 5_000
                    && smoke.fixture_process_timeout_millis == 5_000
                    && smoke.timeout_millis == 25,
                "smoke deadlines changed",
            )?;

            let command = FixtureCommand::new("fixture-program")
                .with_argument("first")
                .with_argument("second");
            ensure(
                command.program() == Path::new("fixture-program"),
                "fixture program accessor changed",
            )?;
            ensure(
                command.arguments() == [OsString::from("first"), OsString::from("second")],
                "fixture argument accessor changed",
            )?;

            let operation_names = [
                (FixtureOperation::Initialize, "initialize"),
                (FixtureOperation::Evaluate, "evaluate"),
                (FixtureOperation::Cancellation, "cancellation"),
                (FixtureOperation::ShutdownRequest, "shutdown_request"),
                (FixtureOperation::ShutdownWait, "shutdown_wait"),
                (FixtureOperation::TimeoutProbe, "timeout_probe"),
                (FixtureOperation::CrashRequest, "crash_request"),
                (FixtureOperation::CrashWait, "crash_wait"),
            ];
            for (operation, expected) in operation_names {
                ensure(
                    operation.to_string() == expected,
                    "fixture operation display changed",
                )?;
            }

            ensure(
                missing_pipe(true, true).is_none(),
                "complete pipes were rejected",
            )?;
            ensure(
                missing_pipe(false, true) == Some("stdin"),
                "missing stdin was misnamed",
            )?;
            ensure(
                missing_pipe(true, false) == Some("stdout"),
                "missing stdout was misnamed",
            )?;
            ensure(
                observed_exit::<(), ()>(&Ok(Some(()))),
                "completed child status was not recognized",
            )?;
            ensure(
                !observed_exit::<(), ()>(&Ok(None)) && !observed_exit::<(), ()>(&Err(())),
                "live or failed child inspection was treated as an exit",
            )?;
            ensure(
                fixture_is_fully_terminated(true, false, false),
                "fully terminated fixture was rejected",
            )?;
            for state in [
                (false, false, false),
                (true, true, false),
                (true, false, true),
                (false, true, true),
            ] {
                ensure(
                    !fixture_is_fully_terminated(state.0, state.1, state.2),
                    "incomplete fixture termination state was accepted",
                )?;
            }

            let deadline = BenchmarkError::FixtureDeadlineExceeded {
                operation: FixtureOperation::ShutdownWait,
                timeout_millis: 10,
                child_pid: Some(1),
            };
            let fixture_io = BenchmarkError::FixtureIo {
                operation: FixtureOperation::Evaluate,
                source: std::io::Error::other("fixture I/O probe"),
            };
            let cleanup = BenchmarkError::FixtureCleanupFailed {
                operation: FixtureOperation::Cancellation,
                child_pid: Some(2),
                primary: "primary".to_owned(),
                cleanup: "cleanup".to_owned(),
            };
            ensure(
                deadline.fixture_operation() == Some(FixtureOperation::ShutdownWait)
                    && fixture_io.fixture_operation() == Some(FixtureOperation::Evaluate)
                    && cleanup.fixture_operation() == Some(FixtureOperation::Cancellation)
                    && BenchmarkError::EmptyDistribution.fixture_operation().is_none(),
                "fixture error operation classification changed",
            )?;

            let sibling = sibling_fixture_path(Path::new("bin/active-proxy-cost-bench"))?;
            ensure(
                sibling
                    == PathBuf::from("bin").join(format!(
                        "active-proxy-bench-fixture{}",
                        std::env::consts::EXE_SUFFIX
                    )),
                "sibling fixture path changed",
            )?;
            ensure(
                display_os(OsStr::new("x y")) == "x y",
                "OS display conversion changed",
            )?;
            writeln!(log, "smoke={smoke:?} sibling={}", sibling.display())?;
            Ok(())
        });
    }

    #[test]
    fn request_and_response_line_limits_are_inclusive_and_correlated() {
        run_logged("benchmark-wire-bounds", |log| {
            let mut next_id = 7;
            let empty = encode_request_with_limit(
                &mut next_id,
                "item/evaluate",
                json!({ "payload": "" }),
                usize::MAX,
            )?
            .1;
            let request_limit = empty.len() + 32;
            next_id = 7;
            let (id, exact) = encode_request_with_limit(
                &mut next_id,
                "item/evaluate",
                json!({ "payload": "x".repeat(32) }),
                request_limit,
            )?;
            ensure(id == 7 && next_id == 8, "request correlation id changed")?;
            ensure(
                exact.len() == request_limit,
                "exact request boundary construction changed",
            )?;
            ensure(
                matches!(
                    encode_request_with_limit(
                        &mut next_id,
                        "item/evaluate",
                        json!({ "payload": "x".repeat(33) }),
                        request_limit,
                    ),
                    Err(BenchmarkError::Protocol(_))
                ),
                "oversized request was accepted",
            )?;
            let mut exhausted = u64::MAX;
            ensure(
                matches!(
                    encode_request_with_limit(&mut exhausted, "x", json!({}), usize::MAX),
                    Err(BenchmarkError::RequestIdExhausted)
                ),
                "request correlation exhaustion was ignored",
            )?;

            let runtime = Builder::new_current_thread().enable_all().build()?;
            let empty_response = serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": 9,
                "result": "",
            }))?;
            let response_limit = empty_response.len() + 1 + 32;
            let exact_response = response_line(9, 32)?;
            ensure(
                exact_response.len() == response_limit,
                "exact response boundary construction changed",
            )?;
            let exact_result = runtime.block_on(async {
                let mut reader = BufReader::new(exact_response.as_slice());
                read_response_line_with_limit(
                    &mut reader,
                    9,
                    FixtureOperation::Evaluate,
                    response_limit,
                )
                .await
            })?;
            ensure(
                exact_result == Value::String("x".repeat(32)),
                "exact response changed",
            )?;

            let oversized_response = response_line(9, 33)?;
            let oversized = runtime
                .block_on(async {
                    let mut reader = BufReader::new(oversized_response.as_slice());
                    read_response_line_with_limit(
                        &mut reader,
                        9,
                        FixtureOperation::Evaluate,
                        response_limit,
                    )
                    .await
                })
                .expect_err("oversized response was accepted");
            ensure(
                matches!(
                    oversized,
                    BenchmarkError::Protocol(ref message)
                        if message.contains("1-MiB line limit")
                ),
                "oversized response returned the wrong error",
            )?;
            writeln!(
                log,
                "request_limit={request_limit} response_limit={response_limit} oversized={oversized}"
            )?;
            Ok(())
        });
    }

    fn response_line(id: u64, payload_bytes: usize) -> Result<Vec<u8>, serde_json::Error> {
        let mut line = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": "x".repeat(payload_bytes),
        }))?;
        line.push(b'\n');
        Ok(line)
    }

    fn run_logged(name: &str, test: impl FnOnce(&mut File) -> TestResult) {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-active-proxy-bench");
        std::fs::create_dir_all(&directory).expect("create benchmark unit-test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = directory.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        let mut log = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique benchmark unit-test log");
        if let Err(error) = test(&mut log) {
            let _ = writeln!(log, "FAILURE: {error:#}");
            let _ = log.flush();
            let bytes = std::fs::metadata(&path).map_or(0, |metadata| metadata.len());
            panic!(
                "Active Proxy benchmark unit test failed; full output: {} ({bytes} bytes)",
                path.display()
            );
        }
    }

    fn ensure(condition: bool, message: &'static str) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }
}
