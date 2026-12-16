// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance aggregated from the live fleet (milestones FBAL-M2 and
//! FBAL-M3 of `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`;
//! `specs/Fleet-Balance/Balance-Model.md`, Interfaces and Snapshot
//! additions; `specs/Fleet-Capacity.md`, Signal 2 and Surfaces).
//!
//! FBAL-M3's contract tests are here too: every document the server serves
//! (the snapshot with and without `detail`, and the `balance` event's data)
//! is validated against the spec's own JSON Schema
//! (`specs/Schemas/fleet-balance-snapshot.v1.schema.json`, [`snapshot_schema`]),
//! the refusal of a caller who may not see the fleet, and the rate of the
//! `balance` event against the real aggregator. They add no test double.
//!
//! What is real: the server state of [`MockServerDependencies`] (its SQLite
//! database, with the account-limit store, the gateway leases, the issued
//! SVIDs and the advertised features; the presence and host registries; the
//! placement registry; the inbox), the gathering, the balance model, the
//! aggregator task, and the HTTP server on a loopback port with its tenant
//! middleware, its data-endpoint authentication (SDS5) and JWT
//! authentication. In the end-to-end test the limit windows come from limit
//! headers: an Anthropic Messages request per account to
//! `ah-cred-test-server`'s inference fixture, whose response headers the LLM
//! proxy's own limit recorder (`llm_api_proxy::account_limits`) parses and
//! posts, through its ingest buffer and server client (the remote proxy's
//! sink (c)), to the real `POST /api/v1/account-limits/observations:batch`
//! with a stored proxy service token; the server stores them in the real
//! account-limit store, which the gathering reads.
//!
//! Ready work (Signal 3) has **no double**: every test reads it through the
//! production provider (`HostedCheckoutReadyWork`), from a real hosted
//! checkout the test writes (a temporary directory with a real
//! `.ah-workspace` marker, a real workspace catalog row of the organization,
//! and real `milestones/*.milestones.org` and `issues/*.org` files in the
//! formats of `ah-lib/specs/Milestones-Files.md` and
//! `ah-lib/specs/Issue-Files.md`), or, with no checkout configured, gets
//! the production "no source" answer.
//!
//! Test doubles, each justified:
//!
//! - **[`MockServerDependencies`]' session store** (`MockControlSessionStore`)
//!   and task controller. The store is in memory but implements the real
//!   `SessionStore` contract the gathering reads (`list_sessions_for_tenant`,
//!   events for the inbox); no test here launches an agent, so the controller
//!   is never reached. It is the crate's cheapest complete `AppState`, as in
//!   `fleet_balance_skeleton.rs` and `tenant_isolation.rs`.
//! - **[`ScriptedHosts`], [`ScriptedOperator`]**, the providers of the two
//!   inputs no code measures yet: Signal 1 (the production heartbeat carries
//!   no CPU, memory or disk reading and no host-room verdict exists) and the
//!   operator signals. The production providers report each as missing,
//!   which the tests of `unknown` use as they are; the end-to-end test needs
//!   a known compute and operator supply to make each resource scarce in
//!   turn, and these seams are the only place such readings can come from
//!   until the signals exist. [`PanicsOnce`] is the operator seam failing
//!   with a panic, the one failure no provider can report as a reading, and
//!   [`CountingOperator`] counts the gatherings per organization and makes
//!   one organization's sample slow, the only way to observe which
//!   organizations the aggregator samples without reading them (a read
//!   would renew their last read).
//! - **The LLM provider is `ah-cred-test-server`'s inference fixture**
//!   ([`InferenceProvider`]), the source the plan names in place of the LLM
//!   proxy scenario mock (whose playback emits no limit headers): tests must
//!   never call a real provider (no real accounts in CI, real limits are not
//!   deterministic). It answers with the `anthropic-ratelimit-unified-5h-*`
//!   headers it is scripted with per presented credential and counts each
//!   account's calls. Every account name and credential is invented.
//! - **The proxy's request relay is not run**: the test sends each account's
//!   Messages request to the fixture itself and hands the response headers
//!   to the proxy's recorder ([`ProxyLimitReporter`]), as the relay does
//!   after it injects an account's credential. Running the proxy process
//!   would test its relay and session handling, which
//!   `llm-api-proxy/tests/account_limits_recording.rs` covers against the
//!   same fixture; from the recorder on, everything is production code.
//! - **Executors are seeded rows** ([`enroll`]): the issuance, gateway lease
//!   and advertised features the gateway leaves for an enrolled, connected
//!   executor, plus its host-registry and presence entries, as
//!   `managed_executor_placement.rs` seeds them. Enrolling over the
//!   executor gateway's QUIC listener is tested in the gateway's own suites;
//!   the balance reads only the rows it leaves.
//! - **Presence transitions are driven with explicit instants**
//!   (`tick_all` with a time in the future) rather than by waiting 30 s for a
//!   heartbeat to be missed: the registry's FSM is the production one.
//! - **UI credentials are minted from the server's `UiAuth` store**, the
//!   store the daemon's control socket mints into, as `data_endpoint_auth.rs`
//!   does; the balance routes are data endpoints of the `account-limits`
//!   source, which a single-user server serves only to such a credential.
//!
//! Recomputation is tested on the real clock with a short sample interval
//! rather than a paused tokio clock: the aggregator samples through SQLite,
//! whose I/O runs on threads a paused clock does not wait for, so a paused
//! clock would auto-advance during every read and the sample count would not
//! be determined by the interval.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::{
    CredentialFacts, LimitProvider, LimitSource, ObservationId, ResetBasis, SignedInState,
    WindowKind, WindowObservation, WindowStatus, WindowValues,
};
use ah_core::workspace::{WorkspaceConfig, WorkspaceUid, write_workspace_config};
use ah_domain_types::OperatingSystem;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope, RequiredFeature,
};
use ah_fleet_balance::inputs::{
    AccountSignal, AccountStatus, AttentionSignals, HostMeasures, OperatorInput,
};
use ah_fleet_balance::pools::RequirementClass;
use ah_fleet_balance::{BalanceConfig, BalanceModel};
use ah_local_db::{
    AccountLimitStore, DEFAULT_CELL_ID, DEFAULT_TENANT_ID, ExecutorFeaturesStore,
    ExecutorGatewayStore, IssuedSvidRow, IssuedSvidStore, ServerNodeStore, WorkspaceCatalog,
};
use ah_rest_api_contract::fleet_balance::{
    BALANCE_EVENT, FLEET_BALANCE_PATH, FLEET_EVENTS_PATH, FleetBalanceSnapshot, HostRoomStatus,
    OperatorVerdict,
};
use ah_rest_api_contract::{AccountLimits, SessionEvent, SessionStatus};
use ah_rest_server::Server;
use ah_rest_server::config::{AcpConfig, DeploymentMode, ServerConfig};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::executor_presence::EnrollmentProvenance;
use ah_rest_server::fleet_assignment::AvailableHost;
use ah_rest_server::fleet_balance::signal2::{BurnPriors, account_input};
use ah_rest_server::fleet_balance::{
    FleetBalanceSettings, FleetBalanceSource, HostMeasuresProvider, HostReading,
    OperatorSignalsProvider, gather_inputs,
};
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::placement::PlacementRecord;
use ah_rest_server::state::AppState;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// How long any one wait on the server may take before the test fails.
const WAIT: Duration = Duration::from_secs(30);

/// The organization a single-user server keeps its one fleet under.
const ORG: &str = DEFAULT_TENANT_ID;

const HOUR_MS: i64 = 3_600_000;

// ---------------------------------------------------------------------------
// Test log
// ---------------------------------------------------------------------------

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-fleet-balance-live-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The scripted providers (header: why they exist)
// ---------------------------------------------------------------------------

/// Signal 1 readings by executor id; an executor not in the map has none.
#[derive(Default)]
struct ScriptedHosts(Mutex<BTreeMap<String, HostReading>>);

impl ScriptedHosts {
    fn set(&self, executor: &str, reading: HostReading) {
        self.0.lock().expect("hosts").insert(executor.to_string(), reading);
    }
}

impl HostMeasuresProvider for ScriptedHosts {
    fn reading(&self, _org_id: &str, executor_id: &str) -> Option<HostReading> {
        self.0.lock().expect("hosts").get(executor_id).copied()
    }
}

/// An operator present for the whole horizon with no measured attention:
/// the priors give `O = 40 / 3 = 13.33` sessions.
struct ScriptedOperator;

impl OperatorSignalsProvider for ScriptedOperator {
    fn operator(&self, _org_id: &str) -> OperatorInput {
        OperatorInput {
            source_present: true,
            verdict: OperatorVerdict::Room,
            observed_present_hours: 0.0,
            attention: AttentionSignals::None,
            presence_forecast: vec![1.0; 6],
            present_latency_p50_seconds: None,
            oldest_wait_seconds: None,
            away_until: None,
        }
    }
}

/// A host with room: 16 idle cores, 60 of 64 GiB free, at most `slots`
/// sessions (`None`: no cap, 11 spare sessions by CPU at the 30% headroom).
fn reading(slots: Option<u32>) -> HostReading {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    HostReading {
        verdict: HostRoomStatus::Room,
        measures: HostMeasures {
            cores: 16.0,
            busy_cores: 0.0,
            memory_total_bytes: 64.0 * GIB,
            memory_available_bytes: 60.0 * GIB,
            free_slots: slots,
        },
        footprint: None,
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn server_config(mode: DeploymentMode) -> ServerConfig {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        enable_cors: true,
        deployment_mode: mode,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    config.platform.byo_executor_enabled = true;
    config
}

/// The state of a server in `config`, not started. Boxed for the stack, as
/// `fleet_balance_skeleton.rs` explains.
///
/// Its host registry is replaced by an empty one, as production starts with
/// (`dependencies.rs`): [`MockServerDependencies`] seeds fictional hosts
/// (`MockHostRegistry::standard_multi_os`), which the balance would rightly
/// count as executors of the fleet.
async fn state_for(config: &ServerConfig) -> AppState {
    let mut state = Box::pin(async {
        MockServerDependencies::new(config.clone())
            .await
            .expect("mock deps")
            .into_state()
    })
    .await;
    state.host_registry = Arc::new(ah_rest_server::fleet_assignment::DynamicHostRegistry::new());
    state
}

/// A model configuration that reports a new state at once (no hysteresis),
/// with `interval` as the sample interval.
fn config_with_interval(interval: chrono::Duration) -> BalanceConfig {
    BalanceConfig {
        sample_interval: interval,
        window: chrono::Duration::zero(),
        ..BalanceConfig::default()
    }
}

/// A hosted checkout for `config`: a temporary directory that becomes the
/// server's `workspace_root`. Its marker and catalog row are written by
/// [`host_workspace`] once the state exists.
fn hosted_checkout_dir(config: &mut ServerConfig) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("hosted checkout");
    config.workspace_root = Some(dir.path().to_path_buf());
    dir
}

/// Make `root` the hosted checkout of a new catalog workspace of [`ORG`]:
/// the catalog row, in the organization's signed transaction, and the
/// `.ah-workspace` marker naming it, as `ah workspace enroll` leaves them.
async fn host_workspace(state: &AppState, root: &Path) {
    let uid = WorkspaceUid::generate();
    let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tenant tx");
    WorkspaceCatalog::create(tx.as_mut(), ORG, None, uid.as_str(), "hosted")
        .await
        .expect("create the catalog workspace");
    tx.commit().await.expect("commit");
    let marker = WorkspaceConfig {
        id: Some(uid),
        name: Some("hosted".into()),
        ..WorkspaceConfig::default()
    };
    write_workspace_config(root, &marker).expect("write .ah-workspace");
}

/// Write `text` at `rel` under `root`, atomically: through a hidden sibling
/// that is renamed over the file, so a sample that reads the checkout while
/// a test rewrites a plan sees the old plan or the new one, never a torn
/// one (the rate test samples while it rewrites).
fn write_file(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    let dir = path.parent().expect("parent");
    std::fs::create_dir_all(dir).expect("mkdir");
    let name = path.file_name().expect("file name").to_string_lossy();
    let staged = dir.join(format!(".{name}.staged"));
    std::fs::write(&staged, text).expect("write");
    std::fs::rename(&staged, &path).expect("rename into place");
}

/// The e2e backlog leg's fixture milestones file: `M0`, then ten milestones
/// that depend on it. With `M0` `completed` the ten are ready; with `M0`
/// `planned` only `M0` is (Fleet-Capacity.md § Signal 3: the width of the
/// plan's dependency graph at its current state).
fn fixture_plan(m0_status: &str) -> String {
    let mut plan = format!(
        "#+TITLE: Fixture Milestones\n\n* Milestones\n\n** M0: Foundation\n   :PROPERTIES:\n   \
         :status: {m0_status}\n   :depends_on: none\n   :END:\n"
    );
    for n in 1..=10 {
        plan.push_str(&format!(
            "** M{n}: Leaf {n}\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M0\n   :END:\n"
        ));
    }
    plan
}

const FIXTURE_PLAN: &str = "milestones/2026-11-27-Fixture.milestones.org";

/// An issue file of `status` (`ah-lib/specs/Issue-Files.md`).
fn issue_file(status: &str) -> String {
    format!(
        "#+TITLE: An issue\n\n* Issue\n  :PROPERTIES:\n  :status: {status}\n  \
         :recorded: 2026-11-27\n  :observed_in: agent-harbor @ 0123456789\n  \
         :area: crates/ah-rest-server\n  :END:\n"
    )
}

/// The snapshot of `state` now, gathered and computed once, as the
/// aggregator would.
async fn snapshot_of(
    state: &AppState,
    settings: &FleetBalanceSettings,
) -> (
    ah_fleet_balance::inputs::BalanceInputs,
    FleetBalanceSnapshot,
) {
    let now = Utc::now();
    let inputs = Box::pin(gather_inputs(state, settings, ORG, now))
        .await
        .expect("gather the inputs");
    let snapshot = BalanceModel::new(settings.config.clone())
        .expect("config")
        .snapshot(&inputs, now)
        .expect("snapshot");
    (inputs, snapshot)
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// A limit window of `account` as the proxy reports it.
fn window(
    account: &str,
    kind: WindowKind,
    status: WindowStatus,
    used_percent: Option<f64>,
    reset_at_ms: Option<i64>,
    observed_at_ms: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: None,
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms,
            window_seconds: None,
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "proxy:fbal-m2-test".into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// Record `observation` through the server's own announcing store.
async fn record_window(state: &AppState, observation: WindowObservation) {
    AccountLimitStore::for_database(&state.db)
        .record_observation(ORG, &observation, None, now_ms())
        .await
        .expect("record a window");
}

/// Mark `account` signed in or out on a device.
async fn record_sign_in(state: &AppState, account: &str, signed_in: SignedInState) {
    let now = now_ms();
    AccountLimitStore::for_database(&state.db)
        .upsert_credential_facts(
            ORG,
            &CredentialFacts {
                account_id: account.into(),
                device_id: "proxy:fbal-m2-test".into(),
                signed_in,
                credential_kind: None,
                access_expires_at_ms: None,
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: None,
                last_verified_at_ms: Some(now),
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms: now,
                source: LimitSource::CredentialMetadata,
                observation_id: ObservationId::generate(now),
            },
            now,
        )
        .await
        .expect("record the credential facts");
}

/// An advertised feature, available, system-wide.
fn feature(name: &str) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("feature name"),
        version: "1.0.0".to_string(),
        attributes: BTreeMap::from([("arch".to_string(), json!("x86_64"))]),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// The gateway node the seeded leases name.
const GATEWAY: &str = "gateway-fbal-m2";

/// Seed an enrolled, connected executor of `org` the way the gateway leaves
/// one (as `managed_executor_placement.rs` does): its issuance, a live
/// gateway lease bound to that serial and its advertised features; plus the
/// host-registry and presence entries the access point adds.
async fn enroll(state: &AppState, org: &str, executor_id: &str, features: Vec<FeatureDescriptor>) {
    let now = Utc::now().timestamp();
    let serial = format!("serial-{executor_id}");
    IssuedSvidStore::new(state.db.pool())
        .record_issued(&IssuedSvidRow {
            serial_hex: serial.clone(),
            tenant: org.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://example.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's issuance");
    ExecutorGatewayStore::new(state.db.pool())
        .claim_authorized(DEFAULT_CELL_ID, executor_id, org, GATEWAY, 300, &serial)
        .await
        .expect("claim the executor's gateway lease");
    ExecutorFeaturesStore::new(state.db.pool())
        .replace_features_for_org(executor_id, org, &features)
        .await
        .expect("persist the executor's inventory");
    state
        .host_registry
        .register(AvailableHost::new(executor_id, OperatingSystem::Linux).with_tenant_id(org));
    state
        .executor_presence
        .register_in_org(
            executor_id,
            org,
            executor_id,
            EnrollmentProvenance::Operator,
            std::time::Instant::now(),
        )
        .await;
}

async fn register_gateway_node(state: &AppState) {
    ServerNodeStore::new(state.db.pool())
        .register(GATEWAY, "test", "internal-gateway-fbal-m2")
        .await
        .expect("register the gateway node");
}

/// A server on a loopback port, stopped when dropped.
struct TestServer {
    base_url: String,
    /// The `Authorization` value of a GUI token minted from the server's
    /// `UiAuth` store, for a single-user server: the balance routes are data
    /// endpoints of the `account-limits` source (SDS-AREQ5), which such a
    /// server serves only to a UI or session credential.
    ui: String,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestServer {
    async fn start(config: ServerConfig, state: AppState) -> Self {
        Box::pin(Self::start_unboxed(config, state)).await
    }

    async fn start_unboxed(config: ServerConfig, state: AppState) -> Self {
        let ui = format!(
            "AhUiToken {}",
            state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint a GUI token")
        );
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let server = Self {
            base_url,
            ui,
            handle,
        };
        let client = Client::new();
        let url = server.url("/api/v1/healthz");
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Ok(response) = client.get(&url).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server not healthy at {url}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        server
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

/// `GET` `url` with `authorization` (none when empty): status and JSON body.
async fn get_json(url: &str, authorization: &str, log: &mut TestLog) -> (StatusCode, Value) {
    let mut request = Client::new().get(url);
    if !authorization.is_empty() {
        request = request.header(reqwest::header::AUTHORIZATION, authorization);
    }
    let response = request.send().await.expect("send request");
    let status = response.status();
    let text = response.text().await.expect("read body");
    log.record(format!("GET {url} -> {status}: {text}"));
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Polls `GET url` until `accept` takes the answer, which it returns.
async fn poll_balance(
    url: &str,
    authorization: &str,
    log: &mut TestLog,
    what: &str,
    accept: impl Fn(StatusCode, &Value) -> bool,
) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let (status, body) = get_json(url, authorization, log).await;
        if accept(status, &body) {
            return body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{what}: last answer {status} {body}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The pool `any` of a snapshot body.
fn pool_any(body: &Value) -> &Value {
    body["pools"]
        .as_array()
        .and_then(|pools| pools.iter().find(|p| p["pool"] == "any"))
        .unwrap_or_else(|| panic!("the pool `any` is always present: {body}"))
}

/// Waits until `source` has published at least `count` snapshots.
async fn wait_published(source: &FleetBalanceSource, count: u64) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while source.published() < count {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{count} samples were not published; {} were",
            source.published()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until `source` has published no snapshot for `quiet`, and returns
/// the count.
async fn settled_count(source: &FleetBalanceSource, quiet: Duration) -> u64 {
    let mut count = source.published();
    loop {
        tokio::time::sleep(quiet).await;
        let now = source.published();
        if now == count {
            return count;
        }
        count = now;
    }
}

/// The validator of the snapshot schema, compiled as the contract's fixture
/// test compiles it (`ah-rest-api-contract/tests/fleet_balance_fixtures.rs`):
/// draft 2020-12, with formats asserted (`date-time`), since the schema's
/// Z-suffix pattern alone would accept `garbageZ`.
fn snapshot_schema() -> jsonschema::Validator {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/Schemas/fleet-balance-snapshot.v1.schema.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let schema: Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .expect("compile the snapshot schema")
}

/// Asserts that `instance`, served as `what`, is valid under `schema`.
fn assert_matches_the_schema(schema: &jsonschema::Validator, what: &str, instance: &Value) {
    let errors: Vec<String> = schema
        .iter_errors(instance)
        .map(|error| format!("{error} at {}", error.instance_path))
        .collect();
    assert!(
        errors.is_empty(),
        "{what} breaks the snapshot schema:\n{}\n{instance}",
        errors.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Signal 2 (Fleet-Capacity.md): the verdict table
// ---------------------------------------------------------------------------

/// One served window: `(kind, status, used_percent, reset_in_seconds,
/// freshness)`.
type ServedWindow<'a> = (&'a str, &'a str, Option<f64>, Option<i64>, &'a str);

/// An account as `GET /api/v1/account-limits` serves it, with `windows`
/// ([`ServedWindow`]) and a burn of `rate_pct_per_hour` on both runways
/// (`None`: not measured).
fn served_account(
    signed_in: &str,
    windows: &[ServedWindow<'_>],
    rate_pct_per_hour: Option<f64>,
    now: DateTime<Utc>,
) -> AccountLimits {
    let now_ms = now.timestamp_millis();
    let windows: Vec<Value> = windows
        .iter()
        .map(|(kind, status, used, reset_in_s, freshness)| {
            json!({
                "window_kind": kind, "scope": "", "label": null,
                "used_percent": used, "used": null, "limit_value": null, "unit": null,
                "status": status,
                "reset_at_ms": reset_in_s.map(|s| now_ms + s * 1000),
                "window_seconds": null, "observed_at_ms": now_ms - 60_000,
                "freshness": freshness, "source": "proxy_header",
                "source_detail": null, "device_id": "proxy:test"
            })
        })
        .collect();
    let runway =
        json!({ "state": "exhausts_at", "at_ms": null, "rate_pct_per_hour": rate_pct_per_hour });
    serde_json::from_value(json!({
        "account_id": "claude:table", "agent": "claude", "name": "table",
        "limit_provider": "anthropic", "plan_tier": null, "signed_in": signed_in,
        "availability": { "state": "now", "available_at_ms": null, "reason": null, "stale": false },
        "windows": windows, "credentials": [], "collectors": [], "no_limit_source": false,
        "runway": { "rolling_5h": runway, "weekly": runway, "binding": null }
    }))
    .expect("an AccountLimits")
}

/// Every boundary of Signal 2: the 0.3 surplus threshold (at, just under),
/// the 48 h surplus horizon (at, just past), an unmeasured burn, a burn that
/// projects the window spent, a capped window (with and without a weekly
/// surplus, and two capped windows), a stale or presumed-reset window, no
/// window, and a signed-out or invalid credential; and an account-wide limit
/// window that cannot be read (stale beside a fresh one, or with no
/// utilization), which makes the account `unknown` rather than leave it to
/// the windows that can.
#[test]
fn test_signal2_verdicts_at_every_boundary() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).expect("now");
    let h = 3600;
    let at = |s: i64| Some(DateTime::from_timestamp(1_800_000_000 + s, 0).expect("reset"));
    let cases: Vec<(&str, AccountLimits, AccountStatus, AccountSignal)> = vec![
        (
            "projected unused exactly 0.3 within the horizon",
            served_account(
                "signed_in",
                &[("weekly", "ok", Some(70.0), Some(24 * h), "fresh")],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Surplus,
        ),
        (
            "projected unused just under 0.3",
            served_account(
                "signed_in",
                &[("weekly", "ok", Some(70.01), Some(24 * h), "fresh")],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "reset exactly at the 48 h horizon",
            served_account(
                "signed_in",
                &[("weekly", "ok", Some(10.0), Some(48 * h), "fresh")],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Surplus,
        ),
        (
            "reset a second past the 48 h horizon",
            served_account(
                "signed_in",
                &[("weekly", "ok", Some(10.0), Some(48 * h + 1), "fresh")],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "burn not measured: never surplus",
            served_account(
                "signed_in",
                &[("weekly", "ok", Some(10.0), Some(24 * h), "fresh")],
                None,
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "a burn that spends the window before its reset",
            // 1 - 0.1 - 0.05 * 24 < 0.3
            served_account(
                "signed_in",
                &[("weekly", "ok", Some(10.0), Some(24 * h), "fresh")],
                Some(5.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "a held window counts as fresh",
            served_account(
                "signed_in",
                &[("rolling_5h", "ok", Some(20.0), Some(2 * h), "held")],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Surplus,
        ),
        (
            "a capped 5-hour window over a weekly surplus is exhausted until it resets",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "limited", Some(100.0), Some(2 * h), "fresh"),
                    ("weekly", "ok", Some(10.0), Some(24 * h), "fresh"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Exhausted {
                resets_at: at(2 * h),
            },
        ),
        (
            "two capped windows: exhausted until the later reset",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "limited", Some(100.0), Some(2 * h), "fresh"),
                    ("weekly", "limited", Some(100.0), Some(30 * h), "stale"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Exhausted {
                resets_at: at(30 * h),
            },
        ),
        (
            "a capped window with no reset time",
            served_account(
                "signed_in",
                &[("rolling_5h", "limited", Some(100.0), None, "fresh")],
                None,
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Exhausted { resets_at: None },
        ),
        (
            "a weekly surplus beside an ok 5-hour window: the most constrained, ok",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "ok", Some(90.0), Some(2 * h), "fresh"),
                    ("weekly", "ok", Some(10.0), Some(24 * h), "fresh"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "a fresh 5-hour window beside a stale weekly at 95%: unknown, not judged \
             by the fresh window alone",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "ok", Some(10.0), Some(h), "fresh"),
                    ("weekly", "ok", Some(95.0), Some(24 * h), "stale"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Unknown,
        ),
        (
            "a fresh 5-hour window with no utilization beside a fresh weekly: unknown",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "ok", None, Some(2 * h), "fresh"),
                    ("weekly", "ok", Some(10.0), Some(24 * h), "fresh"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Unknown,
        ),
        (
            "a fresh weekly with no reset: observed, so ok (never surplus without a reset)",
            served_account(
                "signed_in",
                &[("weekly", "ok", Some(10.0), None, "fresh")],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "an overage row with no utilization and no reset is not a limit window",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "ok", Some(10.0), Some(2 * h), "fresh"),
                    ("overage", "ok", None, None, "fresh"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Surplus,
        ),
        (
            "a rejected overage with no reset is never a cap (AL-INVALID-FIX): the plan \
             windows decide",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "ok", Some(10.0), Some(2 * h), "fresh"),
                    ("overage", "limited", None, None, "fresh"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Surplus,
        ),
        (
            "a rejected overage alone is not exhausted: no limit window, unknown",
            served_account(
                "signed_in",
                &[("overage", "limited", None, None, "fresh")],
                None,
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Unknown,
        ),
        (
            "only a stale window: unknown",
            served_account(
                "signed_in",
                &[("rolling_5h", "ok", Some(5.0), Some(2 * h), "stale")],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Unknown,
        ),
        (
            "only a presumed reset: presumed 0, so not unknown; its next reset is not \
             known, so ok and never surplus",
            served_account(
                "signed_in",
                &[(
                    "rolling_5h",
                    "unknown",
                    Some(0.0),
                    Some(-600),
                    "rolled_over",
                )],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "a presumed-reset 5-hour window beside a fresh weekly: not unknown",
            served_account(
                "signed_in",
                &[
                    (
                        "rolling_5h",
                        "unknown",
                        Some(0.0),
                        Some(-600),
                        "rolled_over",
                    ),
                    ("weekly", "ok", Some(10.0), Some(24 * h), "fresh"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Ok,
        ),
        (
            "a fresh overage row at 0% with no reset does not turn surplus into ok",
            served_account(
                "signed_in",
                &[
                    ("rolling_5h", "ok", Some(10.0), Some(2 * h), "fresh"),
                    ("overage", "ok", Some(0.0), None, "fresh"),
                ],
                Some(0.0),
                now,
            ),
            AccountStatus::InRotation,
            AccountSignal::Surplus,
        ),
        (
            "no window at all: unknown",
            served_account("unknown", &[], None, now),
            AccountStatus::InRotation,
            AccountSignal::Unknown,
        ),
        (
            "signed out: out of rotation",
            served_account(
                "signed_out",
                &[("weekly", "ok", Some(10.0), Some(24 * h), "fresh")],
                Some(0.0),
                now,
            ),
            AccountStatus::SignedOut,
            AccountSignal::Unknown,
        ),
        (
            "an invalid credential: out of rotation",
            served_account(
                "invalid",
                &[("weekly", "ok", Some(10.0), Some(24 * h), "fresh")],
                Some(0.0),
                now,
            ),
            AccountStatus::SignedOut,
            AccountSignal::Unknown,
        ),
    ];
    for (case, account, status, verdict) in cases {
        let input = account_input(&account, now, 2, &BurnPriors::default());
        assert_eq!(input.status, status, "{case}: status");
        assert_eq!(input.verdict, verdict, "{case}: verdict");
        assert_eq!(input.max_concurrent, 2, "{case}");
    }

    // The windows the inference supply reads: the account-wide limit
    // windows, a readable one with its prior, its utilization as a fraction
    // (clamped to [0, 1]) and the burn as a fraction per hour; a stale one is
    // passed as unreadable (utilization not a number), so the model counts
    // the account under `unknown` instead of leaving the window out and
    // treating the account as unbounded by it.
    let account = served_account(
        "signed_in",
        &[
            ("rolling_5h", "ok", Some(25.0), Some(3 * h), "fresh"),
            ("weekly", "ok", Some(10.0), Some(24 * h), "stale"),
        ],
        Some(4.0),
        now,
    );
    let input = account_input(&account, now, 2, &BurnPriors::default());
    assert_eq!(
        input.windows.len(),
        2,
        "the stale window is still read: {input:?}"
    );
    let w = &input.windows[0];
    assert_eq!(w.kind, "rolling_5h");
    assert_eq!(w.used, 0.25);
    assert_eq!(w.resets_at, at(3 * h).expect("reset"));
    assert_eq!(w.burn_per_hour, 0.04);
    assert_eq!(w.burn_per_session_per_hour, None);
    assert!(w.prior_burn_per_session_per_hour > 0.0);
    assert_eq!(input.windows[1].kind, "weekly");
    assert!(
        input.windows[1].used.is_nan(),
        "a stale window is unreadable: {input:?}"
    );

    // A utilization past the cap is clamped, as the verdict clamps it.
    let over = served_account(
        "signed_in",
        &[("rolling_5h", "ok", Some(102.0), Some(2 * h), "fresh")],
        Some(0.0),
        now,
    );
    let input = account_input(&over, now, 2, &BurnPriors::default());
    assert_eq!(input.windows[0].used, 1.0, "{input:?}");
}

/// A fresh limit window with a utilization but no reset time (what the
/// Claude usage API answers between two windows) limits the whole horizon,
/// `min(H, resets_in_w) = H` (decided 2026-12-06, agent-upgrades): the
/// verdict stays `ok`, the account is counted, not `unknown`, its sessions
/// are that window's over the 5-hour horizon, `0.9 / (0.02 × 5) = 9`, and
/// with no reset nothing perishes, so there is no perishable entry, though
/// the measured burn is 0.
#[test]
fn test_a_window_without_a_reset_limits_the_whole_horizon() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).expect("now");
    let account = served_account(
        "signed_in",
        &[("weekly", "ok", Some(10.0), None, "fresh")],
        Some(0.0),
        now,
    );
    let input = account_input(&account, now, 100, &BurnPriors::default());
    assert_eq!(input.verdict, AccountSignal::Ok, "{input:?}");
    assert_eq!(input.windows.len(), 1, "{input:?}");
    assert_eq!(input.windows[0].used, 0.1, "{input:?}");
    let snapshot = inference_of(input, now);
    assert_eq!(snapshot.total.unknown.accounts, 0, "{:?}", snapshot.total);
    assert_eq!(snapshot.total.inference, 9.0, "{:?}", snapshot.total);
    assert!(
        snapshot.perishable.is_empty(),
        "no reset, nothing perishes: {:?}",
        snapshot.perishable
    );
}

/// Balance-Model.md, Inference supply `I`, and Fleet-Capacity.md, Signal 2:
/// an account whose limit window cannot be read is counted under `unknown`
/// and contributes no inference; it is never read as unbounded by that
/// window. Each case is an account that a guess would otherwise count:
/// a fresh 5-hour window (10% used, reset in an hour) beside a weekly window
/// that is stale at 95%, or beside a fresh weekly whose utilization is
/// `null`. A fresh 5-hour window alone is the vacuity guard: it is counted.
/// (A fresh window with no reset can be read: see
/// [`test_a_window_without_a_reset_limits_the_whole_horizon`].)
#[test]
fn test_an_unreadable_limit_window_makes_the_account_unknown() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).expect("now");
    let h = 3600;
    let five_hour = ("rolling_5h", "ok", Some(10.0), Some(h), "fresh");
    let cases: [(&str, Vec<ServedWindow<'_>>); 2] = [
        (
            "a stale weekly at 95%",
            vec![
                five_hour,
                ("weekly", "ok", Some(95.0), Some(24 * h), "stale"),
            ],
        ),
        (
            "a fresh weekly with no utilization",
            vec![five_hour, ("weekly", "ok", None, Some(24 * h), "fresh")],
        ),
    ];
    for (case, windows) in cases {
        let account = served_account("signed_in", &windows, Some(0.0), now);
        let snapshot = inference_of(
            account_input(&account, now, 100, &BurnPriors::default()),
            now,
        );
        assert_eq!(
            snapshot.total.unknown.accounts, 1,
            "{case}: {:?}",
            snapshot.total
        );
        assert_eq!(
            snapshot.total.inference, 0.0,
            "{case}: {:?}",
            snapshot.total
        );
        let rows = snapshot.accounts.as_ref().expect("rows");
        assert_eq!(
            serde_json::to_value(rows[0].verdict).expect("verdict"),
            json!("unknown"),
            "{case}"
        );
    }
    let account = served_account("signed_in", &[five_hour], Some(0.0), now);
    let snapshot = inference_of(
        account_input(&account, now, 100, &BurnPriors::default()),
        now,
    );
    assert_eq!(snapshot.total.unknown.accounts, 0, "{:?}", snapshot.total);
    assert!(snapshot.total.inference > 0.0, "{:?}", snapshot.total);
}

/// A presumed reset is presumed 0, not unknown
/// (`specs/Account-Limits-Dashboard.md`, Staleness and presumed resets, the
/// operator's 2026-11-04 decision), and after its reset a window does not
/// limit the account until the next window binds
/// (`specs/Fleet-Balance/Balance-Model.md`, Inference supply `I`): an account
/// whose 5-hour window reset ten minutes ago, unread since, beside a fresh
/// weekly window 10% used that resets in a day, is counted, and its sessions
/// are the weekly window's, `0.9 / (0.02 × 5) = 9` over the 5-hour horizon.
#[test]
fn test_a_presumed_reset_is_presumed_zero_not_unknown() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).expect("now");
    let h = 3600;
    let account = served_account(
        "signed_in",
        &[
            (
                "rolling_5h",
                "unknown",
                Some(0.0),
                Some(-600),
                "rolled_over",
            ),
            ("weekly", "ok", Some(10.0), Some(24 * h), "fresh"),
        ],
        Some(0.0),
        now,
    );
    let input = account_input(&account, now, 100, &BurnPriors::default());
    assert_eq!(input.verdict, AccountSignal::Ok, "{input:?}");
    assert_eq!(input.windows.len(), 2, "{input:?}");
    assert_eq!(input.windows[0].used, 0.0, "presumed 0: {input:?}");
    let snapshot = inference_of(input, now);
    assert_eq!(snapshot.total.unknown.accounts, 0, "{:?}", snapshot.total);
    assert_eq!(snapshot.total.inference, 9.0, "{:?}", snapshot.total);
}

/// The inference supply of one account at `now`: the model's `I` over an
/// input with no executors, no work and an unmeasured operator.
fn inference_of(
    input: ah_fleet_balance::inputs::AccountInput,
    now: DateTime<Utc>,
) -> FleetBalanceSnapshot {
    let inputs = ah_fleet_balance::inputs::BalanceInputs {
        executors: Vec::new(),
        fleet_footprint: None,
        accounts: vec![input],
        work: Vec::new(),
        // Known (and empty): only the inference supply is under test.
        ready_work_known: true,
        operator: ah_rest_server::fleet_balance::providers::unknown_operator(),
    };
    BalanceModel::new(BalanceConfig::default())
        .expect("config")
        .snapshot(&inputs, now)
        .expect("snapshot")
}

/// The burn prior is configuration (Balance-Model.md, Inference supply `I`,
/// "Decided 2026-11-27"): the same 5-hour window, 50% used and resetting in
/// 3 hours, gives `0.5 / (0.10 × 3) = 1.67` sessions with the default prior
/// and `0.5 / (0.25 × 3) = 0.67` with a configured prior of 0.25.
#[test]
fn test_a_configured_burn_prior_changes_the_inference_sessions() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).expect("now");
    let account = served_account(
        "signed_in",
        &[("rolling_5h", "ok", Some(50.0), Some(3 * 3600), "fresh")],
        Some(0.0),
        now,
    );
    let defaults = BurnPriors::default();
    assert_eq!(
        defaults,
        BurnPriors {
            five_hour: Some(0.10),
            weekly: Some(0.02)
        },
        "the decided defaults"
    );
    let configured = BurnPriors {
        five_hour: Some(0.25),
        ..defaults
    };
    // A cap that never binds, so the window decides.
    let with_default = inference_of(account_input(&account, now, 100, &defaults), now);
    let with_configured = inference_of(account_input(&account, now, 100, &configured), now);
    assert_eq!(
        with_default.total.inference, 1.67,
        "{:?}",
        with_default.total
    );
    assert_eq!(
        with_configured.total.inference, 0.67,
        "{:?}",
        with_configured.total
    );
    assert_eq!(with_configured.total.unknown.accounts, 0);
}

/// A window kind with no configured prior has none, and its account counts
/// as `unknown` with no inference, never as unbounded by that window: a
/// 5-hour window whose prior is unset, and a `daily` window, which has no
/// prior key at all.
#[test]
fn test_a_window_kind_without_a_prior_makes_the_account_unknown() {
    let now = DateTime::from_timestamp(1_800_000_000, 0).expect("now");
    let five_hour = served_account(
        "signed_in",
        &[("rolling_5h", "ok", Some(50.0), Some(3 * 3600), "fresh")],
        Some(0.0),
        now,
    );
    let daily = served_account(
        "signed_in",
        &[("daily", "ok", Some(50.0), Some(3 * 3600), "fresh")],
        Some(0.0),
        now,
    );
    let unset = BurnPriors {
        five_hour: None,
        ..BurnPriors::default()
    };
    for (case, account, priors) in [
        ("an unset 5-hour prior", &five_hour, unset),
        ("a daily window", &daily, BurnPriors::default()),
    ] {
        let input = account_input(account, now, 100, &priors);
        assert_eq!(
            input.windows.len(),
            1,
            "{case}: the window is still read: {input:?}"
        );
        assert_eq!(
            input.windows[0].prior_burn_per_session_per_hour, 0.0,
            "{case}"
        );
        let snapshot = inference_of(input, now);
        assert_eq!(
            snapshot.total.unknown.accounts, 1,
            "{case}: {:?}",
            snapshot.total
        );
        assert_eq!(
            snapshot.total.inference, 0.0,
            "{case}: {:?}",
            snapshot.total
        );
        let rows = snapshot.accounts.as_ref().expect("rows");
        assert_eq!(
            serde_json::to_value(rows[0].verdict).expect("verdict"),
            json!("unknown"),
            "{case}"
        );
    }
}

/// Balance-Model.md § Backlog supply `B` (decided 2026-11-27): a server that
/// hosts no checkout has no source of ready work, and the snapshot says the
/// backlog is unknown, never zero: `unknown.backlog` is 1, the pool's and the
/// total's `backlog` and `fleet.work.ready` are `null`, and the state is
/// `unknown` although every other input is known.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_no_hosted_checkout_reports_the_backlog_as_unknown() {
    let config = server_config(DeploymentMode::SingleUser);
    assert!(config.workspace_root.is_none());
    let state = state_for(&config).await;
    register_gateway_node(&state).await;
    enroll(&state, ORG, "exec-measured", vec![feature("os.linux")]).await;
    let now = now_ms();
    record_window(
        &state,
        window(
            "claude:fresh",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(10.0),
            Some(now + 3 * HOUR_MS),
            now,
        ),
    )
    .await;
    let hosts = Arc::new(ScriptedHosts::default());
    hosts.set("exec-measured", reading(None));
    // Only the ready work keeps its production provider.
    let settings = FleetBalanceSettings {
        host_measures: hosts,
        operator: Arc::new(ScriptedOperator),
        ..FleetBalanceSettings::default()
    };
    let (inputs, snapshot) = snapshot_of(&state, &settings).await;

    assert!(!inputs.ready_work_known, "{inputs:?}");
    let any = snapshot.pools.iter().find(|p| p.pool == "any").expect("pool any");
    assert_eq!(
        (any.unknown.executors, any.unknown.accounts),
        (0, 0),
        "every other input is known: {any:?}"
    );
    assert_eq!(any.unknown.backlog, Some(1), "{any:?}");
    assert_eq!(any.backlog, None, "{any:?}");
    assert_eq!(snapshot.total.backlog, None, "{:?}", snapshot.total);
    assert_eq!(snapshot.fleet.work.ready, None, "{:?}", snapshot.fleet.work);
    assert_eq!(
        serde_json::to_value(any.state).expect("state"),
        json!("unknown")
    );
    let body = serde_json::to_value(&snapshot).expect("snapshot");
    assert!(body["fleet"]["work"]["ready"].is_null(), "{body}");
}

/// Fleet-Capacity.md § Signal 3 through the production provider: the hosted
/// checkout's ready milestones, by their `:requires:`, and its `open` issues
/// are ready work; its `filed` and `provisional` issues wait on the operator
/// in the pool `any`; a completed, a blocked and a superseded milestone, a
/// claimed (`in_progress`) issue and a legacy `.md` issue count as neither.
/// A change to the files is seen on the next gathering.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_ready_work_is_read_from_the_hosted_checkout() {
    let mut config = server_config(DeploymentMode::SingleUser);
    let checkout = hosted_checkout_dir(&mut config);
    let state = state_for(&config).await;
    host_workspace(&state, checkout.path()).await;
    let root = checkout.path();
    write_file(
        root,
        FIXTURE_PLAN,
        "* Milestones\n\
         ** M1: Done\n   :PROPERTIES:\n   :status: completed\n   :END:\n\
         ** M2: Ready\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M1\n   :END:\n\
         ** M3: Blocked\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M2\n   :END:\n\
         ** M4: On a Mac\n   :PROPERTIES:\n   :status: in_progress\n   :depends_on: M1.\n   \
         :requires: os.macos\n   :END:\n\
         ** M5: Gone\n   :PROPERTIES:\n   :status: superseded\n   :END:\n",
    );
    for (name, status) in [
        ("2026-11-27-open", "open"),
        ("2026-11-27-claimed", "in_progress"),
        ("2026-11-27-filed", "filed"),
        ("2026-11-27-provisional", "provisional"),
    ] {
        write_file(root, &format!("issues/{name}.org"), &issue_file(status));
    }
    write_file(root, "issues/2026-10-01-legacy.md", "# Legacy\n");

    let settings = FleetBalanceSettings::default();
    let (inputs, snapshot) = snapshot_of(&state, &settings).await;
    assert!(inputs.ready_work_known, "{inputs:?}");
    let macos = RequirementClass::new([serde_json::from_value::<RequiredFeature>(
        json!({"feature": "os.macos"}),
    )
    .expect("os.macos")]);
    let by_class: BTreeMap<RequirementClass, (u32, u32)> = inputs
        .work
        .iter()
        .map(|w| (w.class.clone(), (w.ready, w.waiting.issues)))
        .collect();
    assert_eq!(
        by_class,
        BTreeMap::from([(RequirementClass::any(), (2, 2)), (macos, (1, 0))]),
        "M2 and the open issue in `any`, M4 in `os.macos`; filed and provisional wait"
    );
    assert_eq!(
        snapshot.fleet.work.ready,
        Some(3),
        "{:?}",
        snapshot.fleet.work
    );
    let any = snapshot.pools.iter().find(|p| p.pool == "any").expect("pool any");
    assert_eq!(any.unknown.backlog.unwrap_or(0), 0, "{any:?}");
    assert_eq!(any.waiting_on_operator.issues, 2, "{any:?}");

    // Completing M2 unblocks M3 and takes M2 out: still one ready milestone,
    // now in `any`; the claimed issue returned to `open` adds one more.
    write_file(
        root,
        FIXTURE_PLAN,
        "* Milestones\n\
         ** M1: Done\n   :PROPERTIES:\n   :status: completed\n   :END:\n\
         ** M2: Ready\n   :PROPERTIES:\n   :status: completed\n   :depends_on: M1\n   :END:\n\
         ** M3: Blocked\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M2\n   :END:\n",
    );
    write_file(root, "issues/2026-11-27-claimed.org", &issue_file("open"));
    let (inputs, _) = snapshot_of(&state, &settings).await;
    let any_ready: u32 = inputs.work.iter().filter(|w| w.class.is_any()).map(|w| w.ready).sum();
    let all_ready: u32 = inputs.work.iter().map(|w| w.ready).sum();
    assert_eq!((any_ready, all_ready), (3, 3), "{:?}", inputs.work);
}

// ---------------------------------------------------------------------------
// The inputs and the `fleet` block, gathered from a live server state
// ---------------------------------------------------------------------------

/// FBAL-M2: an executor with unknown capacity (no Signal 1 reading) and an
/// account with an unknown limit (no fresh window) appear under `unknown`
/// and are not counted as zero: the executor is `unknown` in
/// `fleet.machines`, not `room` with no spare, and the account is in
/// rotation with an `unknown` verdict, not an `ok` one with no sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_unknown_inputs_are_reported_not_guessed() {
    let config = server_config(DeploymentMode::SingleUser);
    let state = state_for(&config).await;
    register_gateway_node(&state).await;
    enroll(&state, ORG, "exec-unmeasured", vec![feature("os.linux")]).await;
    // Seen two hours ago with no reset time: stale.
    record_window(
        &state,
        window(
            "claude:stale",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(5.0),
            None,
            now_ms() - 2 * HOUR_MS,
        ),
    )
    .await;

    // The production providers: no reading of any kind.
    let settings = FleetBalanceSettings::default();
    let (inputs, snapshot) = snapshot_of(&state, &settings).await;

    let executor = inputs
        .executors
        .iter()
        .find(|e| e.name == "exec-unmeasured")
        .expect("the enrolled executor is an input");
    assert_eq!(executor.verdict, HostRoomStatus::Unknown);
    let account = inputs
        .accounts
        .iter()
        .find(|a| a.account == "claude:stale")
        .expect("the stored account is an input");
    assert_eq!(account.status, AccountStatus::InRotation);
    assert_eq!(account.verdict, AccountSignal::Unknown);

    let machines = &snapshot.fleet.machines;
    assert_eq!(
        (machines.room, machines.ok, machines.full),
        (0, 0, 0),
        "{machines:?}"
    );
    assert_eq!(machines.unknown, 1, "the unmeasured executor: {machines:?}");
    assert_eq!(machines.offline, 0);
    let any = snapshot.pools.iter().find(|p| p.pool == "any").expect("pool any");
    assert_eq!(
        any.unknown.executors, 1,
        "counted under unknown, not as no capacity"
    );
    assert_eq!(any.unknown.accounts, 1);
    assert_eq!(snapshot.total.unknown.accounts, 1);
    assert_eq!(snapshot.total.unknown.executors, 1);
    // The operator signals are not measured either.
    assert_eq!(snapshot.total.unknown.operator, Some(1));
    assert_eq!(snapshot.fleet.accounts.in_rotation, 1);
    assert_eq!(snapshot.fleet.accounts.exhausted, 0);
    let rows = snapshot.accounts.as_ref().expect("account rows");
    assert_eq!(
        serde_json::to_value(rows[0].verdict).expect("verdict"),
        json!("unknown"),
        "the account's verdict is reported as unknown: {rows:?}"
    );
    let executor_rows = snapshot.executors.as_ref().expect("executor rows");
    assert_eq!(executor_rows[0].verdict, HostRoomStatus::Unknown);
    // With unknown inputs above the limit, the state is not a guess either.
    assert_eq!(
        serde_json::to_value(any.state).expect("state"),
        json!("unknown")
    );
}

/// `fleet.machines.offline` counts an executor whose presence is `Lost` or
/// `Reaped`, and one with no sign of life (a host-registry entry marked
/// unavailable, with no lease and no presence row); a live executor without
/// a reading is `unknown`, not offline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_fleet_counts_offline_executors() {
    let config = server_config(DeploymentMode::SingleUser);
    let state = state_for(&config).await;
    let presence = &state.executor_presence;
    let scope = ah_rest_server::executor_presence::PresenceScope::org(ORG);
    let presence_of = |id: &'static str| {
        let scope = scope.clone();
        async move {
            presence
                .snapshot_in(id, &scope)
                .await
                .expect("a presence row")
                .state
                .presence
                .as_str()
        }
    };
    // Walk the production FSM with explicit instants (header): a row that
    // misses its heartbeats goes Available -> Degraded -> Lost on two ticks,
    // and Lost -> Reaped once the reattach window (120 s) has passed.
    let t0 = std::time::Instant::now();
    for id in ["exec-reaped", "exec-live"] {
        presence.register_in_org(id, ORG, id, EnrollmentProvenance::Operator, t0).await;
    }
    let t1 = t0 + Duration::from_secs(60);
    let t2 = t1 + Duration::from_secs(200);
    let t3 = t2 + Duration::from_secs(60);
    for (at, then) in [(t1, None), (t2, Some("exec-lost")), (t3, None)] {
        presence.record_heartbeat_in("exec-live", &scope, at).await;
        presence.tick_all(at).await;
        presence.tick_all(at).await;
        if let Some(id) = then {
            presence.register_in_org(id, ORG, id, EnrollmentProvenance::Operator, at).await;
        }
    }
    assert_eq!(presence_of("exec-reaped").await, "reaped", "premise");
    assert_eq!(presence_of("exec-lost").await, "lost", "premise");
    assert_eq!(presence_of("exec-live").await, "available", "premise");
    // A registry entry with no lease and no presence, marked unavailable.
    let mut unseen = AvailableHost::new("exec-unseen", OperatingSystem::Linux);
    unseen.available = false;
    state.host_registry.register(unseen);

    let (_, snapshot) = snapshot_of(&state, &FleetBalanceSettings::default()).await;
    let machines = &snapshot.fleet.machines;
    assert_eq!(machines.offline, 3, "lost, reaped and unseen: {machines:?}");
    assert_eq!(
        machines.unknown, 1,
        "the live executor without a reading: {machines:?}"
    );
    let listed: BTreeMap<String, HostRoomStatus> = machines
        .executors
        .as_ref()
        .expect("four executors are listed")
        .iter()
        .map(|entry| (entry.name.clone(), entry.status))
        .collect();
    assert_eq!(
        listed,
        BTreeMap::from([
            ("exec-live".to_string(), HostRoomStatus::Unknown),
            ("exec-lost".to_string(), HostRoomStatus::Offline),
            ("exec-reaped".to_string(), HostRoomStatus::Offline),
            ("exec-unseen".to_string(), HostRoomStatus::Offline),
        ])
    );
}

/// `fleet.accounts.needs_login` counts a signed-out account, which is not in
/// rotation; an exhausted one is in rotation and gives the soonest reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_fleet_counts_an_account_needing_a_login() {
    let config = server_config(DeploymentMode::SingleUser);
    let state = state_for(&config).await;
    let now = now_ms();
    let reset = now + 2 * HOUR_MS;
    record_window(
        &state,
        window(
            "claude:signed-out",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(10.0),
            Some(reset),
            now,
        ),
    )
    .await;
    record_sign_in(&state, "claude:signed-out", SignedInState::SignedOut).await;
    record_window(
        &state,
        window(
            "claude:capped",
            WindowKind::Rolling5h,
            WindowStatus::Limited,
            Some(100.0),
            Some(reset),
            now,
        ),
    )
    .await;

    let (_, snapshot) = snapshot_of(&state, &FleetBalanceSettings::default()).await;
    let accounts = &snapshot.fleet.accounts;
    assert_eq!(accounts.needs_login, 1, "{accounts:?}");
    assert_eq!(
        accounts.in_rotation, 1,
        "the signed-out account is not in rotation: {accounts:?}"
    );
    assert_eq!(accounts.exhausted, 1, "{accounts:?}");
    assert_eq!(
        accounts.soonest_reset_at.map(|at| at.timestamp_millis()),
        Some(reset),
        "{accounts:?}"
    );
}

/// An empty fleet is a valid snapshot: the pool `any` only, every supply and
/// count 0, an empty executor list (not `null`), and it serializes to the
/// contract's shape.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_empty_fleet_is_a_valid_snapshot() {
    let config = server_config(DeploymentMode::SingleUser);
    let state = state_for(&config).await;
    let (inputs, snapshot) = snapshot_of(&state, &FleetBalanceSettings::default()).await;
    assert!(
        inputs.executors.is_empty() && inputs.accounts.is_empty(),
        "{inputs:?}"
    );
    assert_eq!(snapshot.pools.len(), 1, "{:?}", snapshot.pools);
    let any = &snapshot.pools[0];
    assert_eq!(any.pool, "any");
    assert_eq!((any.compute, any.inference), (0.0, 0.0));
    // No hosted checkout: the backlog is unknown, not zero (Balance-Model.md
    // § Backlog supply `B`).
    assert_eq!(any.backlog, None);
    let machines = &snapshot.fleet.machines;
    assert_eq!(
        (
            machines.room,
            machines.ok,
            machines.full,
            machines.unknown,
            machines.offline
        ),
        (0, 0, 0, 0, 0)
    );
    assert_eq!(machines.executors.as_deref(), Some(&[][..]));
    let accounts = &snapshot.fleet.accounts;
    assert_eq!(
        (
            accounts.in_rotation,
            accounts.exhausted,
            accounts.needs_login
        ),
        (0, 0, 0)
    );
    assert_eq!(accounts.soonest_reset_at, None);
    let work = &snapshot.fleet.work;
    assert_eq!(
        (work.running, work.ready, work.waiting_on_operator),
        (0, None, 0),
        "no hosted checkout: the ready work is unknown"
    );
    let wire = serde_json::to_value(&snapshot).expect("serialize");
    let back: FleetBalanceSnapshot =
        serde_json::from_value(wire).expect("the contract reads it back");
    assert_eq!(back, snapshot);
}

/// `sample_interval_seconds` is the configured `fleet.balance.sample-interval`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_sample_interval_seconds_comes_from_the_config() {
    let config = server_config(DeploymentMode::SingleUser);
    let state = state_for(&config).await;
    let settings = FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::minutes(7)),
        ..FleetBalanceSettings::default()
    };
    let (_, snapshot) = snapshot_of(&state, &settings).await;
    assert_eq!(snapshot.sample_interval_seconds, 420);
}

/// `fleet.work`: the live sessions are running work, by the requirement class
/// and executor of their placement (an unplaced one in the pool `any`); a
/// session waiting in the inbox counts as waiting and not as running; and
/// with no source of ready work the ready count is unknown (`None`), never 0
/// (Balance-Model.md § Backlog supply `B`, decided 2026-11-27).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_fleet_work_counts_running_and_waiting_from_placements_and_the_inbox() {
    let mut log = TestLog::new("work");
    let config = server_config(DeploymentMode::SingleUser);
    let state = state_for(&config).await;
    register_gateway_node(&state).await;
    enroll(&state, ORG, "exec-mac", vec![feature("os.macos")]).await;
    let store = &state.session_store;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let id = store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create session")
            .pop()
            .expect("a session");
        let mut session = store.get_session(&id).await.expect("read").expect("exists");
        session.session.status = SessionStatus::Running;
        store.update_session(&id, &session).await.expect("write");
        ids.push(id);
    }
    let (unplaced, placed, parked) = (&ids[0], &ids[1], &ids[2]);
    let mac: RequiredFeature =
        serde_json::from_value(json!({ "feature": "os.macos" })).expect("requirement");
    state.placements.record(PlacementRecord {
        session_id: placed.clone(),
        task_id: "task-placed".into(),
        node_id: None,
        role: "implementer".into(),
        tier: None,
        agent: "claude".into(),
        model: "sonnet".into(),
        executor_id: Some("exec-mac".into()),
        required_features: vec![mac.clone()],
    });
    store
        .add_session_event(
            parked,
            SessionEvent::session_awaiting_input(
                "claude-stop-hook",
                Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .expect("park the session");
    log.record(format!(
        "unplaced {unplaced} placed {placed} parked {parked}"
    ));

    let (inputs, snapshot) = snapshot_of(&state, &FleetBalanceSettings::default()).await;
    log.record(format!("inputs {inputs:?}"));
    let work = &snapshot.fleet.work;
    assert_eq!(
        work.running, 2,
        "the unplaced and the placed session: {work:?}"
    );
    assert_eq!(work.waiting_on_operator, 1, "the parked session: {work:?}");
    assert_eq!(work.ready, None, "no ready count is known: {work:?}");
    let mac_class = RequirementClass::new([mac]);
    let by_class: BTreeMap<RequirementClass, (u32, u32)> = inputs
        .work
        .iter()
        .map(|w| (w.class.clone(), (w.running, w.waiting.inbox)))
        .collect();
    assert_eq!(by_class.get(&mac_class), Some(&(1, 0)), "{by_class:?}");
    assert_eq!(
        by_class.get(&RequirementClass::any()),
        Some(&(1, 1)),
        "{by_class:?}"
    );
    let executor = inputs.executors.iter().find(|e| e.name == "exec-mac").expect("exec-mac");
    assert_eq!(executor.running.get(&mac_class), Some(&1), "{executor:?}");
    let any = snapshot.pools.iter().find(|p| p.pool == "any").expect("pool any");
    assert_eq!(any.waiting_on_operator.inbox, 1);
}

// ---------------------------------------------------------------------------
// Recomputation and the cache
// ---------------------------------------------------------------------------

/// The aggregator samples on its interval: with a 300 ms interval, several
/// snapshots are published within two seconds of the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_balance_is_recomputed_on_the_sample_interval() {
    let config = server_config(DeploymentMode::SingleUser);
    let mut state = state_for(&config).await;
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::milliseconds(300)),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let _server = TestServer::start(config, state).await;
    wait_published(&source, 1).await;
    let first = source.published();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let later = source.published();
    assert!(
        later >= first + 3,
        "samples after 2 s at 300 ms: {first} then {later}"
    );
}

/// `GET` reads the cached snapshot and never computes: with an hour's
/// interval, many reads publish nothing. A relevant change does: a session
/// waiting in the inbox (its change signal) and an account-limit write each
/// cause one more sample, debounced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_get_serves_the_cache_and_a_change_recomputes() {
    let mut log = TestLog::new("cache");
    let config = server_config(DeploymentMode::SingleUser);
    let mut state = state_for(&config).await;
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::hours(1)),
        change_debounce: Duration::from_millis(50),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let inbox_signal = state.inbox.change_signal();
    let probe_state = state.clone();
    let server = TestServer::start(config, state).await;
    let url = server.url(FLEET_BALANCE_PATH);
    poll_balance(
        &url,
        &server.ui,
        &mut log,
        "the first sample",
        |status, _| status == StatusCode::OK,
    )
    .await;
    let settled = settled_count(&source, Duration::from_millis(500)).await;
    for _ in 0..20 {
        let (status, _) = get_json(&url, &server.ui, &mut log).await;
        assert_eq!(status, StatusCode::OK);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(source.published(), settled, "twenty reads computed nothing");

    inbox_signal.notify_waiters();
    wait_published(&source, settled + 1).await;
    let after_inbox = settled_count(&source, Duration::from_millis(500)).await;
    log.record(format!(
        "settled {settled} after the inbox change {after_inbox}"
    ));

    record_window(
        &probe_state,
        window(
            "claude:changed",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(10.0),
            Some(now_ms() + HOUR_MS),
            now_ms(),
        ),
    )
    .await;
    wait_published(&source, after_inbox + 1).await;
    let body = poll_balance(
        &url,
        &server.ui,
        &mut log,
        "the written account",
        |_, body| body["fleet"]["accounts"]["in_rotation"] == 1,
    )
    .await;
    assert_eq!(body["fleet"]["accounts"]["in_rotation"], 1);
}

/// The aggregator samples once at start-up and then on its interval: with an
/// hour's interval and no change, one snapshot is published, not two back to
/// back (`tokio::time::interval`'s first tick is immediate).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_start_up_samples_once() {
    let config = server_config(DeploymentMode::SingleUser);
    let mut state = state_for(&config).await;
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::hours(1)),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let _server = TestServer::start(config, state).await;
    wait_published(&source, 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(source.published(), 1, "one sample at start-up");
}

/// FBAL-M4 (Balance-Model.md, Balance history; the verifier's F2): the
/// aggregator records the history of what it publishes. After the start-up
/// sample, one sample per pool is stored for the organization, read back
/// from the history store the route reads. The history is written after the
/// publish, so the read waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_aggregator_records_the_history_of_its_samples() {
    let config = server_config(DeploymentMode::SingleUser);
    let mut state = state_for(&config).await;
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::hours(1)),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let db = state.db.clone();
    let _server = TestServer::start(config, state).await;
    wait_published(&source, 1).await;
    let snapshot = source.current(ORG).expect("the start-up snapshot");
    wait_history_stored(&db, &snapshot).await;
}

/// FBAL-M4 (Balance-Model.md, Interfaces, Metrics; the verifier's N7): the
/// aggregator of a single-user server writes what it publishes into the
/// balance gauges of the hub registry, the body `--metrics-listen` serves.
/// The gauges are written before the history sample, so once the sample is
/// stored the gauges hold the start-up snapshot. The registry is
/// process-global; nextest runs this test in its own process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_aggregator_exports_the_balance_gauges() {
    let config = server_config(DeploymentMode::SingleUser);
    let mut state = state_for(&config).await;
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::hours(1)),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let db = state.db.clone();
    let _server = TestServer::start(config, state).await;
    wait_published(&source, 1).await;
    let snapshot = source.current(ORG).expect("the start-up snapshot");
    wait_history_stored(&db, &snapshot).await;
    let rendered = ah_hub_metrics::hub().render();
    for pool in &snapshot.pools {
        let compute = format!(
            r#"ah_fleet_balance_sessions{{pool="{}",resource="compute"}} "#,
            pool.pool
        );
        let waiting = format!(
            r#"ah_fleet_balance_waiting_on_operator{{pool="{}"}} "#,
            pool.pool
        );
        for prefix in [compute, waiting] {
            assert!(
                rendered.lines().any(|line| line.starts_with(&prefix)),
                "{prefix}in {rendered}"
            );
        }
    }
}

/// Waits until the history holds one sample per pool of `snapshot`, which
/// the aggregator writes after publishing it.
async fn wait_history_stored(db: &ah_local_db::Database, snapshot: &FleetBalanceSnapshot) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tenant tx");
        let mut stored = 0;
        for pool in &snapshot.pools {
            stored +=
                ah_local_db::FleetBalanceHistory::samples(tx.as_mut(), ORG, &pool.pool, "", "~")
                    .await
                    .expect("read samples")
                    .len();
        }
        drop(tx);
        if stored == snapshot.pools.len() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the aggregator stored {stored} samples for {} pools",
            snapshot.pools.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The operator signals of [`ScriptedOperator`], except that the first call
/// panics: a provider with a bug. A test double of the operator seam (the
/// header), here to make a provider fail in the one way no reading reports.
#[derive(Default)]
struct PanicsOnce(std::sync::atomic::AtomicBool);

impl OperatorSignalsProvider for PanicsOnce {
    fn operator(&self, org_id: &str) -> OperatorInput {
        let panicked_before = self.0.swap(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            panicked_before,
            "an invented provider failure (fleet_balance_live)"
        );
        ScriptedOperator.operator(org_id)
    }
}

/// A panic while sampling (here in a provider) does not stop the balance
/// for good: the sample is skipped, and the next tick samples and publishes,
/// so `GET` recovers from `501` to the current snapshot. This holds where
/// panics unwind, the profile tests are built with; a release build is
/// `panic = "abort"`, where such a panic aborts the process (the
/// aggregator's module docs), which no test here can show.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_panicking_provider_does_not_stop_the_balance() {
    let mut log = TestLog::new("panic");
    let config = server_config(DeploymentMode::SingleUser);
    let mut state = state_for(&config).await;
    let operator = Arc::new(PanicsOnce::default());
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::milliseconds(200)),
        operator: operator.clone(),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let server = TestServer::start(config, state).await;
    wait_published(&source, 2).await;
    assert!(
        operator.0.load(std::sync::atomic::Ordering::SeqCst),
        "premise: the provider panicked once"
    );
    let url = server.url(FLEET_BALANCE_PATH);
    let (status, body) = get_json(&url, &server.ui, &mut log).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The aggregator's registry of organizations is bounded: an organization
/// asked about once, with no subscriber and no executor, is sampled for ten
/// intervals and then dropped (no more snapshots are published for it). An
/// organization with an executor and one with an open stream keep being
/// sampled though nobody `GET`s them, and asking about the dropped one again
/// samples it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_organization_nobody_reads_is_dropped_from_sampling() {
    const ORG_C: &str = "c1eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let mut config = server_config(DeploymentMode::MultiTenant);
    config.jwt_secret = Some(TEST_JWT_SECRET.to_string());
    let mut state = state_for(&config).await;
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::milliseconds(100)),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let registries = state.clone();
    let _server = TestServer::start(config, state).await;

    // Asked once, then left alone: 10 intervals are 1 s.
    assert!(source.current(ORG_A).is_none(), "not sampled yet");
    wait_published(&source, 1).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = source.published();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        source.published(),
        before,
        "an organization nobody reads, with no executor, is no longer sampled"
    );

    // An organization with an executor, never read, and one with an open
    // stream and no executor, are sampled on every interval.
    registries
        .host_registry
        .register(AvailableHost::new("host-of-b", OperatingSystem::Linux).with_tenant_id(ORG_B));
    let mut stream = source.subscribe(ORG_C);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = source.published();
    let stream_at = stream.borrow_and_update().as_ref().map(|snapshot| snapshot.at);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        source.published() >= before + 4,
        "both kept organizations are sampled: {before} then {}",
        source.published()
    );
    let stream_later = stream.borrow().as_ref().map(|snapshot| snapshot.at);
    assert!(
        stream_at.is_some() && stream_later > stream_at,
        "the streamed organization is resampled: {stream_at:?} then {stream_later:?}"
    );

    // Asking about the dropped organization again samples it again.
    let deadline = tokio::time::Instant::now() + WAIT;
    while source.current(ORG_A).is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the dropped organization is sampled again when asked"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The operator signals of [`ScriptedOperator`], counting the calls per
/// organization (each call is one gathering of that organization), and
/// taking `delay` (on the aggregator's thread) for `slow_org`: a sample
/// slower than the aggregator's idle bound. A test double of the operator
/// seam (the header), here to make one organization's sample slow.
struct CountingOperator {
    slow_org: &'static str,
    delay: Duration,
    calls: Mutex<BTreeMap<String, u32>>,
}

impl CountingOperator {
    fn calls(&self, org_id: &str) -> u32 {
        self.calls.lock().expect("calls").get(org_id).copied().unwrap_or(0)
    }
}

impl OperatorSignalsProvider for CountingOperator {
    fn operator(&self, org_id: &str) -> OperatorInput {
        *self.calls.lock().expect("calls").entry(org_id.to_string()).or_default() += 1;
        if org_id == self.slow_org {
            std::thread::sleep(self.delay);
        }
        ScriptedOperator.operator(org_id)
    }
}

/// An organization asked about is sampled at least once, however long the
/// aggregator takes to reach it: here another organization's sample takes
/// 3 s, three times the idle bound (10 intervals of 100 ms), and the
/// organization asked during it is still gathered, rather than dropped as
/// idle before its first sample.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_organization_asked_during_a_slow_sample_is_still_sampled() {
    const SLOW_ORG: &str = "00000000-0000-4000-8000-000000000001";
    let mut config = server_config(DeploymentMode::MultiTenant);
    config.jwt_secret = Some(TEST_JWT_SECRET.to_string());
    let mut state = state_for(&config).await;
    let operator = Arc::new(CountingOperator {
        slow_org: SLOW_ORG,
        delay: Duration::from_secs(3),
        calls: Mutex::new(BTreeMap::new()),
    });
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::milliseconds(100)),
        operator: operator.clone(),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    // An executor keeps the slow organization sampled.
    state.host_registry.register(
        AvailableHost::new("host-of-slow", OperatingSystem::Linux).with_tenant_id(SLOW_ORG),
    );
    let _server = TestServer::start(config, state).await;

    // Ask while the slow organization's first sample runs, then read nothing
    // more: a read would renew the organization's last read.
    let deadline = tokio::time::Instant::now() + WAIT;
    while operator.calls(SLOW_ORG) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the slow organization is sampled"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(source.current(ORG_A).is_none(), "not sampled yet");
    let deadline = tokio::time::Instant::now() + WAIT;
    while operator.calls(ORG_A) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the organization asked during a slow sample was never gathered"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Executor features are read with the organization's predicate: on SQLite
/// (no row security), organization B's inventory of an executor id that
/// organization A also enrolled never shapes A's executor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_features_of_another_organizations_executor_of_the_same_id_are_not_read() {
    let config = server_config(DeploymentMode::MultiTenant);
    let state = state_for(&config).await;
    register_gateway_node(&state).await;
    enroll(&state, ORG_A, "exec-shared-id", vec![feature("os.linux")]).await;
    ExecutorFeaturesStore::new(state.db.pool())
        .replace_features_for_org("exec-shared-id", ORG_B, &[feature("os.macos")])
        .await
        .expect("organization B's inventory of the same id");
    let inputs = Box::pin(gather_inputs(
        &state,
        &FleetBalanceSettings::default(),
        ORG_A,
        Utc::now(),
    ))
    .await
    .expect("gather A's inputs");
    let executor = inputs
        .executors
        .iter()
        .find(|e| e.name == "exec-shared-id")
        .expect("A's executor");
    let names: Vec<&str> = executor.features.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["os.linux"], "{executor:?}");
}

// ---------------------------------------------------------------------------
// Visibility (Fleet-Capacity.md, Surfaces)
// ---------------------------------------------------------------------------

const TEST_JWT_SECRET: &str = "fbal-m2-test-secret-for-jwt-signing-not-for-production";
const ORG_A: &str = "123e4567-e89b-12d3-a456-426614174000";
const ORG_B: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";

#[derive(serde::Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn bearer(org: &str, roles: &[&str]) -> String {
    let claims = Claims {
        sub: "fbal-m2-user".to_string(),
        exp: (Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org.to_string()),
        project_id: None,
        roles: roles.iter().map(|r| r.to_string()).collect(),
    };
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT");
    format!("Bearer {token}")
}

/// A multi-tenant server with JWT authentication whose organization
/// [`ORG_A`] has an executor in the presence registry and a host in the host
/// registry; [`ORG_B`] has neither.
async fn server_with_a_fleet_in_org_a() -> TestServer {
    let mut config = server_config(DeploymentMode::MultiTenant);
    config.jwt_secret = Some(TEST_JWT_SECRET.to_string());
    let mut state = state_for(&config).await;
    state.fleet_balance = Some(FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::milliseconds(300)),
        ..FleetBalanceSettings::default()
    }));
    state
        .executor_presence
        .register_in_org(
            "exec-of-a",
            ORG_A,
            "exec-of-a",
            EnrollmentProvenance::Operator,
            std::time::Instant::now(),
        )
        .await;
    state
        .host_registry
        .register(AvailableHost::new("host-of-a", OperatingSystem::Linux).with_tenant_id(ORG_A));
    TestServer::start(config, state).await
}

/// Waits until organization A's snapshot lists both of its machines, read by
/// an entitled caller, and returns it.
async fn snapshot_of_org_a(server: &TestServer, log: &mut TestLog) -> Value {
    poll_balance(
        &server.url(FLEET_BALANCE_PATH),
        &bearer(ORG_A, &["admin"]),
        log,
        "A's snapshot",
        |status, body| {
            status == StatusCode::OK
                && body["fleet"]["machines"]["executors"].as_array().is_some_and(|e| e.len() == 2)
        },
    )
    .await
}

/// Asserts the documented refusal of a caller who may not see the fleet: a
/// `403` RFC 9457 problem document (`application/problem+json`) of type
/// `.../errors/fleet-balance/forbidden` that names none of A's machines.
fn assert_fleet_refusal(what: &str, status: StatusCode, content_type: &str, text: &str) {
    assert_eq!(status, StatusCode::FORBIDDEN, "{what}: {text}");
    assert_eq!(content_type, "application/problem+json", "{what}: {text}");
    let body: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    assert_eq!(
        body["type"], "https://docs.agent-harbor.com/errors/fleet-balance/forbidden",
        "{what}: the documented problem type: {text}"
    );
    assert_eq!(body["status"], 403, "{what}: {text}");
    assert!(
        !text.contains("exec-of-a") && !text.contains("host-of-a"),
        "{what}: the refusal names no machine: {text}"
    );
}

/// FBAL-M3 (Balance-Model.md, Interfaces: visibility follows
/// Fleet-Capacity.md → Surfaces): a caller who may not enumerate the
/// organization's executors (here a credential of organization A with no
/// organization role) gets the documented refusal from
/// `GET /api/v1/fleet/balance`, with and without `detail`, and from the
/// fleet event stream, though A's snapshot exists and lists its machines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_balance_endpoint_refuses_a_caller_without_visibility() {
    let mut log = TestLog::new("refusal");
    let server = server_with_a_fleet_in_org_a().await;
    // The snapshot a refusal could leak exists before the refused reads.
    snapshot_of_org_a(&server, &mut log).await;
    let unentitled = bearer(ORG_A, &[]);

    for path in [
        FLEET_BALANCE_PATH.to_string(),
        format!("{FLEET_BALANCE_PATH}?detail=accounts,executors"),
        FLEET_EVENTS_PATH.to_string(),
    ] {
        let url = server.url(&path);
        let response = Client::new()
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, &unentitled)
            .send()
            .await
            .expect("send the request");
        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        // An accepted stream request would open an endless SSE stream, so
        // the body is read with a bound: a refusal is a finite problem
        // document, and a regression that streams fails here with what was
        // served instead of hanging until the runner's timeout.
        let text = tokio::time::timeout(Duration::from_secs(5), response.text())
            .await
            .unwrap_or_else(|_| panic!("{path}: the body did not end ({status} {content_type})"))
            .expect("read the body");
        log.record(format!("GET {url} -> {status} {content_type}: {text}"));
        assert_fleet_refusal(&path, status, &content_type, &text);
    }
}

/// An entitled caller sees its own organization's fleet only: organization
/// A's caller sees A's machines, and B's caller never sees them. (The
/// refusal of a caller who may not see the fleet is
/// [`test_balance_endpoint_refuses_a_caller_without_visibility`].)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_balance_visibility_follows_the_executor_list() {
    let mut log = TestLog::new("visibility");
    let server = server_with_a_fleet_in_org_a().await;
    let url = server.url(FLEET_BALANCE_PATH);

    let for_a = snapshot_of_org_a(&server, &mut log).await;
    let names: Vec<&str> = for_a["fleet"]["machines"]["executors"]
        .as_array()
        .expect("listed")
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert_eq!(names, vec!["exec-of-a", "host-of-a"]);

    let for_b = poll_balance(
        &url,
        &bearer(ORG_B, &["admin"]),
        &mut log,
        "B's snapshot",
        |status, _| status == StatusCode::OK,
    )
    .await;
    let text = for_b.to_string();
    assert!(
        !text.contains("exec-of-a") && !text.contains("host-of-a"),
        "B sees A's fleet: {text}"
    );
    assert_eq!(
        for_b["fleet"]["machines"]["executors"],
        json!([]),
        "{for_b}"
    );
}

// ---------------------------------------------------------------------------
// End to end: each scarce resource is named binding
// ---------------------------------------------------------------------------

/// One SSE frame: its event name and its JSON data.
#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

/// Opens the fleet event stream with `authorization` and forwards each frame
/// with JSON data.
async fn subscribe(url: &str, authorization: &str) -> mpsc::UnboundedReceiver<Frame> {
    let response = Client::new()
        .get(url)
        .header(reqwest::header::AUTHORIZATION, authorization)
        .send()
        .await
        .expect("open the stream");
    assert_eq!(response.status(), StatusCode::OK, "the event stream opens");
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..end + 2).collect();
                let mut event = "message".to_string();
                let mut data = String::new();
                for line in String::from_utf8_lossy(&frame).lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        event = name.trim().to_string();
                    } else if let Some(payload) = line.strip_prefix("data:") {
                        data.push_str(payload.trim_start());
                    }
                }
                if let Ok(data) = serde_json::from_str::<Value>(&data) {
                    if tx.send(Frame { event, data }).is_err() {
                        return;
                    }
                }
            }
        }
    });
    rx
}

/// Reads `stream` until a `balance` event whose pool `any` is in `state`.
async fn next_balance_in_state(
    stream: &mut mpsc::UnboundedReceiver<Frame>,
    state: &str,
    log: &mut TestLog,
) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = tokio::time::timeout(left, stream.recv())
            .await
            .unwrap_or_else(|_| panic!("no `balance` event in state {state} within the wait"))
            .expect("the stream is open");
        log.record(format!("SSE {}: {}", frame.event, frame.data));
        if frame.event == BALANCE_EVENT && pool_any(&frame.data)["state"] == state {
            return frame.data;
        }
    }
}

/// A stored proxy service token with `account-limits:write`, as
/// `POST /api/v1/llm-proxy/service-tokens` stores one.
async fn service_token(state: &AppState) -> String {
    use sha2::Digest as _;
    let value = format!(
        "ahps_fbal-m2-invented-service-token-{}",
        uuid::Uuid::new_v4().simple()
    );
    let digest = hex::encode(sha2::Sha256::digest(value.as_bytes()));
    let token_id = uuid::Uuid::now_v7().to_string();
    ah_local_db::LlmProxyStore::new(state.db.pool())
        .insert_service_token(&ah_local_db::NewProxyToken {
            token_id: &token_id,
            org_id: ORG,
            kind: ah_local_db::ProxyTokenKind::Service,
            token_sha256: &digest,
            device_id: None,
            label: Some("fbal-m2-proxy"),
            user_id: None,
            created_at: now_ms(),
            expires_at: None,
            scopes: "account-limits:write",
        })
        .await
        .expect("store a service token");
    value
}

/// The invented credentials of the e2e's two accounts, as the provider
/// fixture is scripted for them and as the proxy presents them.
const FLEET_ACCOUNTS: [(&str, &str); 2] = [
    ("fleet-a", "sk-ant-fbal-m2-invented-credential-fleet-a"),
    ("fleet-b", "sk-ant-fbal-m2-invented-credential-fleet-b"),
];

/// The e2e's LLM provider: `ah-cred-test-server`'s inference fixture on
/// loopback, answering `POST /v1/messages` with the
/// `anthropic-ratelimit-unified-*` limit headers it is scripted with per
/// presented credential (the header's double list says why).
struct InferenceProvider {
    url: String,
    state: ah_cred_test_server::AppState,
    task: JoinHandle<()>,
}

impl Drop for InferenceProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl InferenceProvider {
    async fn start() -> Self {
        let state =
            ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
        let (addr, task) = ah_cred_test_server::serve(
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            state.clone(),
        )
        .await
        .expect("serve the inference fixture");
        Self {
            url: format!("http://{addr}"),
            state,
            task,
        }
    }

    /// Every account's answer reports its 5-hour window `used` (a 0-1
    /// fraction), resetting at `reset_at_ms`.
    fn script(&self, used: f64, reset_at_ms: i64) {
        use ah_cred_test_server::inference::{
            InferenceReply, InferenceScript, UnifiedWindow, unified_headers,
        };
        let mut script = InferenceScript::default();
        for (account, credential) in FLEET_ACCOUNTS {
            let headers = unified_headers(&[UnifiedWindow {
                label: "5h",
                utilization: used,
                reset_unix_secs: reset_at_ms / 1000,
                status: "allowed",
            }]);
            script.by_credential.insert(
                credential.to_string(),
                InferenceReply::ok(headers).for_account(account),
            );
        }
        self.state.set_inference_script(script);
    }
}

/// The limit reporting of a remote LLM proxy (`serve-remote`, sink (c) of
/// `llm_api_proxy::account_limits`): its production recorder, buffer and
/// server client, posting to the server's
/// `POST /api/v1/account-limits/observations:batch` with a stored service
/// token, as the proxy does.
struct ProxyLimitReporter {
    recorder: llm_api_proxy::account_limits::AccountLimitRecorder,
    sink: Arc<llm_api_proxy::account_limits::IngestBufferSink>,
}

impl ProxyLimitReporter {
    fn new(server: &TestServer, service_token: &str) -> Self {
        let client = llm_api_proxy::remote::ServerClient::new(
            &server.base_url,
            llm_api_proxy::remote::ServiceToken::new(service_token).expect("an ahps_ token"),
            None,
            WAIT,
        )
        .expect("a client of the loopback server");
        let sink = Arc::new(
            llm_api_proxy::account_limits::IngestBufferSink::with_poster(Arc::new(client), 1024),
        );
        let recorder = llm_api_proxy::account_limits::AccountLimitRecorder::new(
            sink.clone(),
            ah_domain_types::AgentSoftware::Claude,
            "proxy:fbal-m2-test".to_string(),
        );
        Self { recorder, sink }
    }

    /// One Messages request per account to `provider`, with the account's
    /// credential, as the proxy relays an agent's turn; each response's
    /// headers are recorded for that account and reach the server.
    async fn relay_one_turn_per_account(&self, provider: &InferenceProvider, log: &mut TestLog) {
        for (account, credential) in FLEET_ACCOUNTS {
            let response = Client::new()
                .post(format!("{}/v1/messages", provider.url))
                .header("x-api-key", credential)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": "claude-fixture",
                    "max_tokens": 1,
                    "messages": [{ "role": "user", "content": "hello" }]
                }))
                .send()
                .await
                .expect("a Messages request to the fixture");
            assert_eq!(response.status(), StatusCode::OK, "{account}");
            let headers: Vec<(String, String)> = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    value.to_str().ok().map(|value| (name.as_str().to_string(), value.to_string()))
                })
                .collect();
            log.record(format!("{account}: limit headers {headers:?}"));
            assert!(
                headers
                    .iter()
                    .any(|(name, _)| name.starts_with("anthropic-ratelimit-unified-5h")),
                "the fixture reports the limit headers: {headers:?}"
            );
            self.recorder.record_response(account, None, headers);
        }
        assert!(
            self.recorder.drain(WAIT).await,
            "the recorder's writes finished"
        );
        assert_eq!(
            (
                self.sink.pending(),
                self.sink.rejected(),
                self.sink.dropped()
            ),
            (0, 0, 0),
            "every observation reached the server and was accepted"
        );
        // The script was set for this turn, which reset the counts.
        assert_eq!(
            provider.state.inference_calls(),
            BTreeMap::from([("fleet-a".to_string(), 1), ("fleet-b".to_string(), 1)]),
            "each account's turn went to the fixture with its own credential"
        );
    }
}

/// FBAL-AREQ1's observation (Balance-Model.md, Testing Strategy, End to
/// end): with two enrolled executors, two accounts whose windows arrive as
/// the inference fixture's limit headers (recorded by the proxy's recorder
/// and posted to the ingest route), and the operator with slack, making
/// compute, backlog and inference scarce in turn names each the binding
/// resource, in `GET /api/v1/fleet/balance` and in the `balance` event.
///
/// The backlog is read by the production provider from a fixture
/// milestones file in a checkout the server hosts ([`fixture_plan`]): ten
/// leaves of a completed `M0` are ready, and reopening `M0` leaves one.
///
/// The supplies (pool `any`, horizon 5 h, operator `O = 13.33`):
///
/// | phase     | compute        | inference          | backlog | binding   |
/// | --------- | -------------- | ------------------ | ------- | --------- |
/// | compute   | 2 (1 slot each) | 4 (2 × 2, at 10%) | 10      | compute   |
/// | backlog   | 22 (11 each)   | 4                  | 1       | backlog   |
/// | inference | 22             | 0.33 (2 × 0.17, at 95%) | 10 | inference |
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_each_scarce_resource_is_named_binding() {
    let mut log = TestLog::new("e2e-binding");
    let mut config = server_config(DeploymentMode::SingleUser);
    let checkout = hosted_checkout_dir(&mut config);
    let mut state = state_for(&config).await;
    host_workspace(&state, checkout.path()).await;
    register_gateway_node(&state).await;
    for id in ["exec-linux-1", "exec-linux-2"] {
        enroll(&state, ORG, id, vec![feature("os.linux")]).await;
    }
    let hosts = Arc::new(ScriptedHosts::default());
    // The ready work keeps its production provider (header).
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::milliseconds(250)),
        host_measures: hosts.clone(),
        operator: Arc::new(ScriptedOperator),
        change_debounce: Duration::from_millis(50),
        burn_priors: BurnPriors::default(),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let token = service_token(&state).await;
    let server = TestServer::start(config, state).await;
    let provider = InferenceProvider::start().await;
    let proxy = ProxyLimitReporter::new(&server, &token);
    let url = server.url(FLEET_BALANCE_PATH);
    let mut events = subscribe(&server.url(FLEET_EVENTS_PATH), &server.ui).await;
    let reset = now_ms() + 3 * HOUR_MS;

    // Compute scarce.
    for id in ["exec-linux-1", "exec-linux-2"] {
        hosts.set(id, reading(Some(1)));
    }
    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("completed"));
    provider.script(0.10, reset);
    proxy.relay_one_turn_per_account(&provider, &mut log).await;
    let body = poll_balance(
        &url,
        &server.ui,
        &mut log,
        "compute binding",
        |status, body| status == StatusCode::OK && pool_any(body)["state"] == "compute",
    )
    .await;
    let any = pool_any(&body);
    assert_eq!(
        (
            any["compute"].as_f64(),
            any["inference"].as_f64(),
            any["backlog"].as_f64()
        ),
        (Some(2.0), Some(4.0), Some(10.0)),
        "{body}"
    );
    assert_eq!(body["fleet"]["machines"]["room"], 2, "{body}");
    next_balance_in_state(&mut events, "compute", &mut log).await;

    // Backlog scarce.
    for id in ["exec-linux-1", "exec-linux-2"] {
        hosts.set(id, reading(None));
    }
    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("planned"));
    let body = poll_balance(
        &url,
        &server.ui,
        &mut log,
        "backlog binding",
        |status, body| status == StatusCode::OK && pool_any(body)["state"] == "backlog",
    )
    .await;
    let any = pool_any(&body);
    assert_eq!(
        (any["compute"].as_f64(), any["backlog"].as_f64()),
        (Some(22.0), Some(1.0)),
        "{body}"
    );
    next_balance_in_state(&mut events, "backlog", &mut log).await;

    // Inference scarce: both accounts near their 5-hour cap.
    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("completed"));
    provider.script(0.95, reset);
    proxy.relay_one_turn_per_account(&provider, &mut log).await;
    let body = poll_balance(
        &url,
        &server.ui,
        &mut log,
        "inference binding",
        |status, body| status == StatusCode::OK && pool_any(body)["state"] == "inference",
    )
    .await;
    let any = pool_any(&body);
    let inference = any["inference"].as_f64().expect("inference");
    assert!(inference > 0.0 && inference < 1.0, "{body}");
    assert_eq!(any["compute"].as_f64(), Some(22.0), "{body}");
    next_balance_in_state(&mut events, "inference", &mut log).await;
    assert_eq!(body["fleet"]["accounts"]["in_rotation"], 2, "{body}");
}

// ---------------------------------------------------------------------------
// FBAL-M3: the served documents match the schema
// ---------------------------------------------------------------------------

/// The next frame of `stream` within `within`, logged; `None` if none comes.
async fn frame_within(
    stream: &mut mpsc::UnboundedReceiver<Frame>,
    within: Duration,
    log: &mut TestLog,
) -> Option<Frame> {
    let frame = tokio::time::timeout(within, stream.recv()).await.ok()?;
    let frame = frame.expect("the stream is open");
    log.record(format!("SSE {}: {}", frame.event, frame.data));
    Some(frame)
}

/// FBAL-M3's contract (Balance-Model.md, Snapshot shape): a running server
/// with two enrolled executors (Signal 1 scripted), an account with a limit
/// window, the operator and a hosted checkout with ready work answers
/// `GET /api/v1/fleet/balance` without `detail`, with
/// `detail=accounts,executors`, and the stream's `balance` event, each with
/// a document valid under the spec's JSON Schema. The breakdown arrays are
/// asserted present and filled, so their part of the schema is exercised.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_balance_endpoint_matches_the_schema() {
    let mut log = TestLog::new("schema");
    let schema = snapshot_schema();
    let mut config = server_config(DeploymentMode::SingleUser);
    let checkout = hosted_checkout_dir(&mut config);
    let mut state = state_for(&config).await;
    host_workspace(&state, checkout.path()).await;
    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("completed"));
    register_gateway_node(&state).await;
    let hosts = Arc::new(ScriptedHosts::default());
    for id in ["exec-linux-1", "exec-linux-2"] {
        enroll(&state, ORG, id, vec![feature("os.linux")]).await;
        hosts.set(id, reading(Some(2)));
    }
    record_window(
        &state,
        window(
            "claude:schema",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(10.0),
            Some(now_ms() + 3 * HOUR_MS),
            now_ms(),
        ),
    )
    .await;
    state.fleet_balance = Some(FleetBalanceSource::computed(FleetBalanceSettings {
        // A whole second: the snapshot serves the interval in whole seconds,
        // and the schema's minimum is 1 (a sub-second interval serves 0).
        config: config_with_interval(chrono::Duration::seconds(1)),
        host_measures: hosts,
        operator: Arc::new(ScriptedOperator),
        ..FleetBalanceSettings::default()
    }));
    let server = TestServer::start(config, state).await;
    let url = server.url(FLEET_BALANCE_PATH);

    let plain = poll_balance(
        &url,
        &server.ui,
        &mut log,
        "a snapshot of the enrolled fleet",
        |status, body| {
            status == StatusCode::OK
                && body["fleet"]["machines"]["executors"].as_array().is_some_and(|e| e.len() == 2)
                && body["fleet"]["accounts"]["in_rotation"] == 1
        },
    )
    .await;
    assert!(
        plain.get("accounts").is_none() && plain.get("executors").is_none(),
        "no breakdown without detail: {plain}"
    );
    assert_matches_the_schema(&schema, "GET without detail", &plain);

    let (status, detailed) = get_json(
        &format!("{url}?detail=accounts,executors"),
        &server.ui,
        &mut log,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detailed}");
    assert!(
        detailed["accounts"].as_array().is_some_and(|rows| !rows.is_empty()),
        "the account rows: {detailed}"
    );
    assert!(
        detailed["executors"].as_array().is_some_and(|rows| rows.len() == 2),
        "the executor rows: {detailed}"
    );
    assert_matches_the_schema(&schema, "GET with detail=accounts,executors", &detailed);

    let mut events = subscribe(&server.url(FLEET_EVENTS_PATH), &server.ui).await;
    let frame = frame_within(&mut events, WAIT, &mut log).await.expect("the event on connect");
    assert_eq!(frame.event, BALANCE_EVENT);
    assert_matches_the_schema(&schema, "the balance event's data", &frame.data);
}

// ---------------------------------------------------------------------------
// FBAL-M3: the rate of the balance event
// ---------------------------------------------------------------------------

/// The sample interval of the rate test, and so the throttle's interval.
///
/// Why six seconds: the test asserts that a state change arrives within
/// half an interval (3 s) of the last event, while the throttle would hold
/// it for the whole interval; a change-driven sample takes the 50 ms
/// debounce plus one gathering (tens of milliseconds on SQLite), so 3 s is
/// a wide margin on a loaded host. The quiet window it asserts for an
/// unchanged state is the same half interval, measured from the client's
/// receipt of the last event, which is never earlier than the server's
/// send. And six seconds keeps the whole test (one interval plus the two
/// changes) well under the 30 s after which unheartbeated executors would
/// start to go stale.
const RATE_INTERVAL: Duration = Duration::from_secs(6);

/// Makes the aggregator sample now (after its debounce) and again every
/// 100 ms until the next frame of `stream` comes or `deadline` passes, and
/// returns that frame. The inbox's change signal is a production trigger of
/// a sample (`fleet_balance::aggregator`).
async fn nudged_frame_before(
    stream: &mut mpsc::UnboundedReceiver<Frame>,
    inbox_signal: &tokio::sync::Notify,
    deadline: tokio::time::Instant,
    log: &mut TestLog,
) -> Option<Frame> {
    while tokio::time::Instant::now() < deadline {
        inbox_signal.notify_waiters();
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Some(frame) = frame_within(stream, left.min(Duration::from_millis(100)), log).await {
            return Some(frame);
        }
    }
    None
}

/// The rule of Balance-Model.md, Interfaces, against the real aggregator: a
/// `balance` event on every state change, and at most once per sample
/// interval otherwise.
///
/// The fleet is the e2e's (two executors with one slot each, two accounts at
/// 10% of their 5-hour window): compute binds. Re-sampling it many times
/// within one interval sends nothing until the interval ends, and then one
/// event with a newer snapshot. Then reopening the fixture plan's `M0`
/// (backlog binds) and completing it again (compute binds) are two state
/// changes, each sent at once although the last event is less than an
/// interval old.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_balance_event_fires_on_state_change_and_not_more_than_once_per_interval() {
    let mut log = TestLog::new("rate");
    let half = RATE_INTERVAL / 2;
    let mut config = server_config(DeploymentMode::SingleUser);
    let checkout = hosted_checkout_dir(&mut config);
    let mut state = state_for(&config).await;
    host_workspace(&state, checkout.path()).await;
    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("completed"));
    register_gateway_node(&state).await;
    let hosts = Arc::new(ScriptedHosts::default());
    for id in ["exec-linux-1", "exec-linux-2"] {
        enroll(&state, ORG, id, vec![feature("os.linux")]).await;
        hosts.set(id, reading(Some(1)));
    }
    let interval = chrono::Duration::from_std(RATE_INTERVAL).expect("interval");
    let source = FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(interval),
        host_measures: hosts,
        operator: Arc::new(ScriptedOperator),
        change_debounce: Duration::from_millis(50),
        ..FleetBalanceSettings::default()
    });
    state.fleet_balance = Some(source.clone());
    let inbox_signal = state.inbox.change_signal();
    let token = service_token(&state).await;
    let server = TestServer::start(config, state).await;
    let provider = InferenceProvider::start().await;
    let proxy = ProxyLimitReporter::new(&server, &token);
    provider.script(0.10, now_ms() + 3 * HOUR_MS);
    proxy.relay_one_turn_per_account(&provider, &mut log).await;
    let body = poll_balance(
        &server.url(FLEET_BALANCE_PATH),
        &server.ui,
        &mut log,
        "compute binding",
        |status, body| status == StatusCode::OK && pool_any(body)["state"] == "compute",
    )
    .await;
    assert_eq!(
        body["sample_interval_seconds"],
        RATE_INTERVAL.as_secs(),
        "{body}"
    );

    // On connect: the current snapshot.
    let mut events = subscribe(&server.url(FLEET_EVENTS_PATH), &server.ui).await;
    let first = frame_within(&mut events, WAIT, &mut log).await.expect("the event on connect");
    let connected = tokio::time::Instant::now();
    assert_eq!(first.event, BALANCE_EVENT);
    assert_eq!(pool_any(&first.data)["state"], "compute", "{}", first.data);

    // The same state, re-sampled many times within the first half interval:
    // no event in that half.
    let before = source.published();
    for _ in 0..15 {
        inbox_signal.notify_waiters();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let resampled = source.published() - before;
    log.record(format!("re-sampled {resampled} times"));
    assert!(
        resampled >= 5,
        "the aggregator re-sampled the unchanged fleet: {resampled}"
    );
    let early = tokio::time::timeout_at(connected + half, events.recv()).await;
    assert!(
        early.is_err(),
        "an unchanged state was sent within the interval: {early:?}"
    );

    // When the interval ends: one event, with a newer snapshot.
    let trailing = frame_within(&mut events, WAIT, &mut log)
        .await
        .expect("the held snapshot is sent when the interval ends");
    let trailing_at = tokio::time::Instant::now();
    assert_eq!(trailing.event, BALANCE_EVENT);
    assert_eq!(
        pool_any(&trailing.data)["state"],
        "compute",
        "{}",
        trailing.data
    );
    assert_ne!(
        trailing.data["at"], first.data["at"],
        "the event carries a newer sample"
    );

    // Two state changes, each within half an interval of the last event.
    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("planned"));
    let backlog = nudged_frame_before(&mut events, &inbox_signal, trailing_at + half, &mut log)
        .await
        .expect("the change to backlog is sent at once");
    let backlog_at = tokio::time::Instant::now();
    assert_eq!(backlog.event, BALANCE_EVENT);
    assert_eq!(
        pool_any(&backlog.data)["state"],
        "backlog",
        "the only event is the change: {}",
        backlog.data
    );

    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("completed"));
    let compute = nudged_frame_before(&mut events, &inbox_signal, backlog_at + half, &mut log)
        .await
        .expect("the change back to compute is sent at once");
    assert_eq!(compute.event, BALANCE_EVENT);
    assert_eq!(
        pool_any(&compute.data)["state"],
        "compute",
        "the only event is the change: {}",
        compute.data
    );
}

// ---------------------------------------------------------------------------
// FBAL-M3: an unknown operator verdict without a source
// ---------------------------------------------------------------------------

/// FBAL-M3 (Balance-Model.md, Binding resource and state, design choice of
/// agent-upgrades 2026-12-07): a running server with the production
/// providers (no operator-signal source: `UnmeasuredOperator`) and a sane
/// fleet reports its pool in a known state, with the operator counted under
/// `unknown.operator` and no operator supply.
///
/// The fleet has no enrolled executor: the production Signal 1
/// (`UnmeasuredHosts`) reports every enrolled executor `unknown`, which is a
/// reason for `unknown` of its own (more than 30% of the executors) that
/// this decision does not touch. What it has is an account with a fresh
/// 5-hour window and a hosted checkout with ready work, which the production
/// providers read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_the_default_providers_report_a_known_state_with_the_operator_unknown() {
    let mut log = TestLog::new("operator-unknown");
    let mut config = server_config(DeploymentMode::SingleUser);
    let checkout = hosted_checkout_dir(&mut config);
    let mut state = state_for(&config).await;
    host_workspace(&state, checkout.path()).await;
    write_file(checkout.path(), FIXTURE_PLAN, &fixture_plan("planned"));
    register_gateway_node(&state).await;
    record_window(
        &state,
        window(
            "claude:default-providers",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(10.0),
            Some(now_ms() + 3 * HOUR_MS),
            now_ms(),
        ),
    )
    .await;
    state.fleet_balance = Some(FleetBalanceSource::computed(FleetBalanceSettings {
        config: config_with_interval(chrono::Duration::seconds(1)),
        ..FleetBalanceSettings::default()
    }));
    let server = TestServer::start(config, state).await;

    let body = poll_balance(
        &server.url(FLEET_BALANCE_PATH),
        &server.ui,
        &mut log,
        "a snapshot with the account and the ready work",
        |status, body| {
            status == StatusCode::OK
                && body["fleet"]["accounts"]["in_rotation"] == 1
                && body["fleet"]["work"]["ready"].as_u64().is_some_and(|ready| ready > 0)
        },
    )
    .await;
    let any = pool_any(&body);
    assert_eq!(any["unknown"]["operator"], 1, "{body}");
    assert_eq!(body["total"]["unknown"]["operator"], 1, "{body}");
    assert_eq!(body["operator"]["verdict"], "unknown", "{body}");
    assert!(any["operator"].is_null(), "no operator supply: {body}");
    assert_eq!(any["unknown"]["executors"], 0, "{body}");
    assert_eq!(any["unknown"]["backlog"], 0, "{body}");
    assert_ne!(
        any["state"], "unknown",
        "the unknown operator alone does not make the pool unknown: {body}"
    );
}
