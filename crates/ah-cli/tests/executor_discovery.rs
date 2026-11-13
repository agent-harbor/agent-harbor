// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah executor list` / `ah executor show`, and the `--executor` capability
//! gate, driven through the **real `ah` binary**
//! (`milestones/2026-10-01-agentic-ux-improvements.milestones.org` M9).
//!
//! ## The layer, and what only a process can prove
//!
//! The projection and the entitlement verdict are pinned beside their
//! implementations — in `ah_rest_server::handlers::executors` for the shape the
//! server emits, and in `ah_executor_features::manifest` for the requirement
//! matcher. What lives here is what a pure function cannot establish:
//!
//!   * that the **binary** reaches the endpoint at all, reads the entitlement
//!     field, and renders the two empty answers differently. A CLI that
//!     fetched the inventory and dropped the verdict would pass every unit
//!     test and print one sentence for both;
//!   * that `--json` is parseable by a consumer that never sees the table, and
//!     that what it carries is enumerable values rather than prose;
//!   * that the gate fires **before** anything is provisioned. This is an
//!     ordering claim about a sequence of real calls, and the stub below
//!     counts them: a refusal that happened after the branch request would
//!     leave a count of one.
//!
//! ## Determinism, and why the server is a stub
//!
//! Nothing launches an agent, provisions a workspace or contacts a real
//! machine. The server is a small `axum` stub, for one reason the real server
//! cannot give: an **unentitled** response needs a caller whose organization
//! role does not grant `org.view`, and a single-user SQLite deployment assigns
//! every local request the `owner` role, so the real server cannot be made to
//! emit one here. The handler's own cell
//! (`test_an_empty_fleet_and_an_unentitled_caller_are_different_responses`)
//! covers the production path that produces it.
//!
//! The stub answers with [`ExecutorInventory`] — the **contract type the real
//! handler returns** — rather than hand-written JSON, so the shape these cells
//! assert against cannot drift from the shape the server serves. A field
//! renamed in the contract renames it in both at once.

#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_rest_api_contract::{
    AgentHarborFsBranchInfo, CreateTaskResponse, Executor, ExecutorCapabilities,
    ExecutorEntitlementDenial, ExecutorInventory, FleetEntitlement, SessionStatus,
    SnapshotReference, TaskLinks,
};
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::Value;

fn ah_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// What the stub serves, and what it has been asked.
#[derive(Clone)]
struct StubState {
    inventory: Arc<ExecutorInventory>,
    /// How many times `POST /api/v1/branches` has been called.
    ///
    /// This counter is the *proof* behind "fails before provisioning": the
    /// branch route is the first thing on the wire that would create anything,
    /// so a gate that refused too late shows up here as a one.
    branch_creates: Arc<AtomicUsize>,
    /// How many times `POST /api/v1/tasks` has been called, for the same
    /// reason on the session-launch path.
    task_creates: Arc<AtomicUsize>,
    /// The `?executorId=` query parameter of every branch create, in order.
    ///
    /// A counter proves the gate's *ordering*; this proves the target was
    /// actually **carried**. The mutation pass measured the difference: with
    /// the client passing `None` for the executor, every counter assertion
    /// still held, because a `--json` field read back from the caller's own
    /// flag says nothing about what went on the wire.
    branch_targets: Arc<Mutex<Vec<Option<String>>>>,
    /// The `labels` map of every task create, in order — the placement key a
    /// `--executor` launch rides to the server.
    task_labels: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

fn executor(id: &str, capabilities: ExecutorCapabilities) -> Executor {
    Executor {
        id: id.to_string(),
        // The display strings a hosted gateway row actually carries, including
        // the `"unknown"` sentinel. Written out here so these cells assert the
        // projection's absence against a response that genuinely has the
        // sentinel somewhere, rather than against a response with no sentinel
        // at all — which would make "the projection omits it" vacuous.
        os: capabilities.os.clone().unwrap_or_else(|| "unknown".to_string()),
        arch: capabilities.arch.clone().unwrap_or_else(|| "unknown".to_string()),
        snapshot_capabilities: vec![],
        health: "healthy".to_string(),
        overlay: None,
        org_id: None,
        source: None,
        capabilities,
        session_root: Default::default(),
    }
}

fn linux_with_providers(providers: &[&str]) -> ExecutorCapabilities {
    ExecutorCapabilities {
        os: Some("linux".to_string()),
        arch: Some("aarch64".to_string()),
        snapshot_providers: providers.iter().map(|p| (*p).to_string()).collect(),
        sandbox_profiles: vec!["disabled".to_string(), "local".to_string()],
        entitled: true,
        entitlement_reason: None,
    }
}

fn inventory(items: Vec<Executor>, entitlement: FleetEntitlement) -> ExecutorInventory {
    let total = items.len();
    ExecutorInventory {
        items,
        total,
        page: 1,
        per_page: 200,
        entitlement,
    }
}

struct Stub {
    base_url: String,
    handle: tokio::task::JoinHandle<()>,
    branch_creates: Arc<AtomicUsize>,
    task_creates: Arc<AtomicUsize>,
    branch_targets: Arc<Mutex<Vec<Option<String>>>>,
    task_labels: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

impl Stub {
    async fn start(inventory: ExecutorInventory) -> Self {
        let state = StubState {
            inventory: Arc::new(inventory),
            branch_creates: Arc::new(AtomicUsize::new(0)),
            task_creates: Arc::new(AtomicUsize::new(0)),
            branch_targets: Arc::new(Mutex::new(Vec::new())),
            task_labels: Arc::new(Mutex::new(Vec::new())),
        };
        let branch_creates = state.branch_creates.clone();
        let task_creates = state.task_creates.clone();
        let branch_targets = state.branch_targets.clone();
        let task_labels = state.task_labels.clone();

        async fn list(State(state): State<StubState>) -> Json<ExecutorInventory> {
            Json((*state.inventory).clone())
        }
        async fn create_branch(
            State(state): State<StubState>,
            Query(target): Query<HashMap<String, String>>,
            _body: String,
        ) -> Json<AgentHarborFsBranchInfo> {
            state.branch_creates.fetch_add(1, Ordering::SeqCst);
            state
                .branch_targets
                .lock()
                .expect("branch targets")
                .push(target.get("executorId").cloned());
            // The contract type, again, rather than hand-written JSON: the
            // client deserializes it, so a stub that answered a near-enough
            // shape would test the near-enough shape.
            let snapshot = SnapshotReference {
                kind: "snapshot".to_string(),
                id: "snap-1".to_string(),
                content_id: "ah1s:stub".to_string(),
            };
            Json(AgentHarborFsBranchInfo {
                id: "branch-stub".to_string(),
                name: Some("m9".to_string()),
                workspace_path: "/stub/workspace".to_string(),
                session_id: None,
                base_snapshot: snapshot.clone(),
                head_snapshot: snapshot,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            })
        }
        async fn create_task(
            State(state): State<StubState>,
            body: String,
        ) -> Json<CreateTaskResponse> {
            state.task_creates.fetch_add(1, Ordering::SeqCst);
            // The labels are the whole point of recording the body: they carry
            // the executor target to hosted placement, and the mutation pass
            // measured that nothing noticed when the launch stopped setting
            // them. A counter cannot see that.
            let labels = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|value| value.get("labels").cloned())
                .and_then(|labels| serde_json::from_value::<HashMap<String, String>>(labels).ok())
                .unwrap_or_default();
            state.task_labels.lock().expect("task labels").push(labels);
            Json(CreateTaskResponse {
                task_id: "task-stub".to_string(),
                session_ids: vec!["session-stub".to_string()],
                status: SessionStatus::Running,
                links: TaskLinks {
                    self_link: "/api/v1/tasks/task-stub".to_string(),
                    events: "/api/v1/tasks/task-stub/events".to_string(),
                    logs: "/api/v1/tasks/task-stub/logs".to_string(),
                },
                fleet: None,
                phase: None,
                executive_summary: None,
                elapsed_ms: None,
                origins: Vec::new(),
            })
        }
        async fn healthz() -> &'static str {
            "ok"
        }

        let app = Router::new()
            .route("/api/v1/healthz", get(healthz))
            .route("/api/v1/executors", get(list))
            .route("/api/v1/branches", post(create_branch))
            .route("/api/v1/tasks", post(create_task))
            .with_state(state);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
        let addr = listener.local_addr().expect("stub addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base_url = format!("http://{addr}");

        // Wait for the stub rather than sleeping a fixed interval.
        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(response) = client.get(format!("{base_url}/api/v1/healthz")).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the executor-discovery stub never became reachable at {base_url}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        Self {
            base_url,
            handle,
            branch_creates,
            task_creates,
            branch_targets,
            task_labels,
        }
    }

    /// Run `ah <args>` against this stub, with a scratch home so nothing
    /// touches the developer's configuration.
    fn run(&self, scratch: &std::path::Path, args: &[&str]) -> std::process::Output {
        let mut command = Command::new(ah_binary());
        command
            .args(args)
            .env("AH_API_BASE_URL", &self.base_url)
            .env("HOME", scratch)
            .env("AH_HOME", scratch)
            .env("XDG_CONFIG_HOME", scratch.join("config"))
            .env("XDG_DATA_HOME", scratch.join("data"))
            .env("XDG_STATE_HOME", scratch.join("state"))
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .current_dir(scratch);
        command.reliable_output().expect("run ah")
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

/// The `ah executor list` / `show` JSON reports OS, architecture, snapshot
/// providers, sandbox profiles and entitlement as enumerable fields, and the
/// filters match against them. Fails if capabilities come back as prose an
/// agent must parse, which makes automated target selection guesswork.
///
/// @tag ah-cli
/// @tag fleet-connect
/// @tag integration
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_executor_list_and_show_report_matchable_capabilities() {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let stub = Stub::start(inventory(
        vec![
            executor("exec-linux", linux_with_providers(&["git", "zfs"])),
            // A hosted gateway row: visible, platform unknown, and somebody
            // else's personal machine.
            executor(
                "exec-gateway",
                ExecutorCapabilities {
                    os: None,
                    arch: None,
                    snapshot_providers: Vec::new(),
                    sandbox_profiles: vec!["disabled".to_string()],
                    entitled: false,
                    entitlement_reason: Some(ExecutorEntitlementDenial::OwnedByAnotherPrincipal),
                },
            ),
        ],
        FleetEntitlement::Entitled,
    ))
    .await;

    let output = stub.run(scratch.path(), &["executor", "list", "--json"]);
    assert!(
        output.status.success(),
        "`ah executor list --json` failed: {}",
        stderr_of(&output)
    );
    let listed: Value = serde_json::from_str(&stdout_of(&output))
        .unwrap_or_else(|err| panic!("`--json` must be parseable ({err}): {}", stdout_of(&output)));
    assert_eq!(listed["count"], serde_json::json!(2));
    assert_eq!(
        listed["entitlement"]["status"],
        serde_json::json!("entitled")
    );

    let rows = listed["executors"].as_array().expect("executors is an array");
    let by_id: HashMap<&str, &Value> = rows
        .iter()
        .map(|row| (row["id"].as_str().expect("id is a string"), row))
        .collect();

    // Every capability is a value or a list of values. Asserted field by
    // field, because "matchable" means a consumer can compare it — not that
    // the output mentions the words.
    let linux = by_id["exec-linux"]["capabilities"].clone();
    assert_eq!(linux["os"], serde_json::json!("linux"));
    assert_eq!(linux["arch"], serde_json::json!("aarch64"));
    assert_eq!(
        linux["snapshotProviders"],
        serde_json::json!(["git", "zfs"])
    );
    assert_eq!(
        linux["sandboxProfiles"],
        serde_json::json!(["disabled", "local"])
    );
    assert_eq!(linux["entitled"], serde_json::json!(true));
    assert!(
        linux.get("entitlementReason").is_none(),
        "an entitled executor carries no denial: {linux}"
    );

    // The gateway row: unknown is ABSENT in the projection, while the legacy
    // display strings beside it still carry the sentinel. Both halves are
    // asserted, because asserting only the absence would pass against a
    // response that never had an `"unknown"` to drop.
    let gateway_row = by_id["exec-gateway"];
    assert_eq!(gateway_row["os"], serde_json::json!("unknown"));
    let gateway = gateway_row["capabilities"].clone();
    assert!(
        gateway.get("os").is_none() && gateway.get("arch").is_none(),
        "the projection must omit an unknown platform rather than render it: {gateway}"
    );
    assert_eq!(gateway["entitled"], serde_json::json!(false));
    assert_eq!(
        gateway["entitlementReason"],
        serde_json::json!("owned-by-another-principal"),
        "the denial must be a stable token a caller can branch on"
    );

    // The filters read those same fields, which is what makes them matchable
    // in practice and not only in principle.
    let filtered = |args: &[&str]| -> Value {
        let mut argv = vec!["executor", "list", "--json"];
        argv.extend_from_slice(args);
        let output = stub.run(scratch.path(), &argv);
        assert!(
            output.status.success(),
            "`ah executor list {args:?}` failed: {}",
            stderr_of(&output)
        );
        serde_json::from_str(&stdout_of(&output)).expect("filtered --json parses")
    };
    let only_linux = filtered(&["--os", "linux"]);
    assert_eq!(only_linux["count"], serde_json::json!(1));
    assert_eq!(
        only_linux["executors"][0]["id"],
        serde_json::json!("exec-linux"),
        "an OS filter must drop the executor whose platform is unknown"
    );
    assert_eq!(
        only_linux["total"],
        serde_json::json!(2),
        "`total` is the fleet before this command's filters, so a caller can \
         tell `nothing matched` from `nothing is there`"
    );
    assert_eq!(
        filtered(&["--snapshot-provider", "zfs"])["count"],
        serde_json::json!(1)
    );
    assert_eq!(
        filtered(&["--snapshot-provider", "btrfs"])["count"],
        serde_json::json!(0)
    );
    assert_eq!(
        filtered(&["--entitled"])["count"],
        serde_json::json!(1),
        "--entitled must drop an executor this caller may not use"
    );

    // `show` reports the same projection, from the same source, so a caller
    // that picked a target from `list` and then inspected it cannot be told
    // two different things.
    let output = stub.run(
        scratch.path(),
        &["executor", "show", "exec-linux", "--json"],
    );
    assert!(
        output.status.success(),
        "`ah executor show --json` failed: {}",
        stderr_of(&output)
    );
    let shown: Value = serde_json::from_str(&stdout_of(&output)).expect("show --json parses");
    assert_eq!(shown["id"], serde_json::json!("exec-linux"));
    assert_eq!(
        shown["capabilities"], linux,
        "`show` and `list` must report one projection"
    );

    // An id that is not there names itself and the ids that are, rather than
    // answering with nothing.
    let output = stub.run(scratch.path(), &["executor", "show", "exec-nope", "--json"]);
    assert!(!output.status.success(), "an unknown id must not succeed");
    let combined = format!("{}{}", stdout_of(&output), stderr_of(&output));
    assert!(
        combined.contains("exec-nope") && combined.contains("exec-linux"),
        "the refusal must name the id asked for and the ids available: {combined}"
    );

    stub.stop().await;
}

/// Requesting `cow-overlay` against an executor with no copy-on-write provider
/// fails naming the unmet requirement, **before** any resource is created.
/// Fails if the mismatch surfaces as a late runtime error, the shape that
/// produced this campaign's cow-overlay issue.
///
/// @tag ah-cli
/// @tag fleet-connect
/// @tag integration
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_unsatisfiable_capability_fails_before_provisioning() {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let stub = Stub::start(inventory(
        vec![
            // Git only: a worktree host. It can serve `isolated` and cannot
            // serve `cow-overlay`.
            executor("exec-git-only", linux_with_providers(&["git"])),
            executor("exec-zfs", linux_with_providers(&["git", "zfs"])),
        ],
        FleetEntitlement::Entitled,
    ))
    .await;

    let output = stub.run(
        scratch.path(),
        &[
            "branch",
            "create",
            "--name",
            "m9-cow",
            "--executor",
            "exec-git-only",
            "--working-copy",
            "cow-overlay",
            "--from-snapshot",
            "snap-1",
            "--json",
        ],
    );
    let refusal = format!("{}{}", stdout_of(&output), stderr_of(&output));
    assert!(
        !output.status.success(),
        "a cow-overlay request against a git-only executor must fail: {refusal}"
    );
    // The requirement is named, in the caller's own vocabulary and in the
    // executor's, so the reader knows both what it asked for and what would
    // have satisfied it.
    assert!(
        refusal.contains("cow-overlay"),
        "the refusal must name the requirement the caller asked for: {refusal}"
    );
    assert!(
        refusal.contains("snapshot.zfs"),
        "the refusal must name a provider that would have satisfied it: {refusal}"
    );
    assert!(
        refusal.contains("snapshot.git"),
        "the refusal must say what the executor does advertise: {refusal}"
    );
    assert!(
        refusal.contains("nothing was provisioned"),
        "the refusal must say that nothing was created: {refusal}"
    );
    // And the proof, rather than the claim: the branch route was never called.
    assert_eq!(
        stub.branch_creates.load(Ordering::SeqCst),
        0,
        "the gate must refuse BEFORE the branch is created"
    );

    // The control that makes the assertion above mean something: the same
    // command against an executor that DOES advertise ZFS reaches the branch
    // route. Without this, a gate that refused everything would pass.
    let output = stub.run(
        scratch.path(),
        &[
            "branch",
            "create",
            "--name",
            "m9-cow-ok",
            "--executor",
            "exec-zfs",
            "--working-copy",
            "cow-overlay",
            "--from-snapshot",
            "snap-1",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "a cow-overlay request against a ZFS executor must be admitted: {}",
        stderr_of(&output)
    );
    assert_eq!(
        stub.branch_creates.load(Ordering::SeqCst),
        1,
        "an admitted request must reach the branch route"
    );
    let created: Value = serde_json::from_str(&stdout_of(&output)).expect("create --json parses");
    assert_eq!(
        created["executor_id"],
        serde_json::json!("exec-zfs"),
        "`--json` must report the executor the branch was created for"
    );
    // ...and the target really reached the ROUTE. The `--json` field above is
    // read back from the caller's own flag, so it says nothing about the wire;
    // mutating the client to send no `executorId` left it green. This reads
    // what the server was actually asked.
    assert_eq!(
        stub.branch_targets.lock().expect("branch targets").as_slice(),
        [Some("exec-zfs".to_string())],
        "the branch route must be asked for the named executor"
    );

    // The same gate on the session-launch path, and the same proof: a launch
    // whose working copy the executor cannot serve never creates a task.
    let output = stub.run(
        scratch.path(),
        &[
            "session",
            "new",
            "do something",
            "--agent",
            "claude",
            "--executor",
            "exec-git-only",
            "--working-copy",
            "cow-overlay",
            "--no-sandbox",
            "--non-interactive",
            "--json",
        ],
    );
    let refusal = format!("{}{}", stdout_of(&output), stderr_of(&output));
    assert!(
        !output.status.success(),
        "a session launch asking for cow-overlay on a git-only executor must fail: {refusal}"
    );
    assert!(
        refusal.contains("cow-overlay") && refusal.contains("snapshot.zfs"),
        "the launch refusal must name the unmet requirement too: {refusal}"
    );
    assert_eq!(
        stub.task_creates.load(Ordering::SeqCst),
        0,
        "the gate must refuse BEFORE a task is created"
    );

    // An admitted launch carries the target to the server's own placement key.
    // The gate's refusals above say nothing about this: a launch that passed
    // the gate and then dropped the label would reach a server that placed it
    // anywhere, which is the deliverable's second half.
    let output = stub.run(
        scratch.path(),
        &[
            "session",
            "new",
            "do something",
            "--agent",
            "claude",
            "--executor",
            "exec-zfs",
            "--working-copy",
            "cow-overlay",
            "--no-sandbox",
            "--no-record",
            "--non-interactive",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "a launch onto an executor that satisfies the request must be admitted: {}{}",
        stdout_of(&output),
        stderr_of(&output)
    );
    assert_eq!(
        stub.task_creates.load(Ordering::SeqCst),
        1,
        "an admitted launch must reach the task route"
    );
    let labels = stub.task_labels.lock().expect("task labels").clone();
    assert_eq!(labels.len(), 1);
    assert_eq!(
        labels[0].get("agentHarbor.executorId").map(String::as_str),
        Some("exec-zfs"),
        "the launch must carry the executor on the placement key hosted \
         placement reads: {labels:?}"
    );
    // The session id comes back as a FIELD, which is what an agent reads.
    let launched: Value = serde_json::from_str(stdout_of(&output).trim())
        .unwrap_or_else(|err| panic!("`--json` must be parseable ({err}): {}", stdout_of(&output)));
    assert_eq!(
        launched["session_ids"],
        serde_json::json!(["session-stub"]),
        "an agent caller must read the session id as a field, not out of prose"
    );

    // An unknown executor is refused the same way and just as early.
    let output = stub.run(
        scratch.path(),
        &[
            "branch",
            "create",
            "--name",
            "m9-unknown",
            "--executor",
            "exec-absent",
            "--from-snapshot",
            "snap-1",
        ],
    );
    let refusal = format!("{}{}", stdout_of(&output), stderr_of(&output));
    assert!(
        !output.status.success(),
        "an unknown executor must fail: {refusal}"
    );
    assert!(
        refusal.contains("unknown executor 'exec-absent'"),
        "the refusal must name the executor: {refusal}"
    );
    assert_eq!(
        stub.branch_creates.load(Ordering::SeqCst),
        1,
        "an unknown executor must not reach the branch route either"
    );

    stub.stop().await;
}

/// An executor that is **visible and not usable** is refused by name, before
/// anything is provisioned. Fails if the per-executor entitlement is read for
/// display and not enforced, which would let an agent target another
/// principal's machine and discover it from a placement failure.
///
/// @tag ah-cli
/// @tag fleet-connect
/// @tag integration
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_executor_this_caller_may_not_use_is_refused_by_name() {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let stub = Stub::start(inventory(
        vec![
            // Capable of everything asked below, and somebody else's laptop.
            executor(
                "exec-someone-elses",
                ExecutorCapabilities {
                    entitled: false,
                    entitlement_reason: Some(ExecutorEntitlementDenial::OwnedByAnotherPrincipal),
                    ..linux_with_providers(&["zfs"])
                },
            ),
            executor("exec-mine", linux_with_providers(&["zfs"])),
        ],
        FleetEntitlement::Entitled,
    ))
    .await;

    for argv in [
        vec![
            "branch",
            "create",
            "--name",
            "m9-denied",
            "--executor",
            "exec-someone-elses",
            "--from-snapshot",
            "snap-1",
            "--json",
        ],
        vec![
            "session",
            "new",
            "do something",
            "--agent",
            "claude",
            "--executor",
            "exec-someone-elses",
            "--no-sandbox",
            "--no-record",
            "--non-interactive",
            "--json",
        ],
    ] {
        let output = stub.run(scratch.path(), &argv);
        let refusal = format!("{}{}", stdout_of(&output), stderr_of(&output));
        assert!(
            !output.status.success(),
            "{argv:?} must be refused for an executor this caller may not use: {refusal}"
        );
        assert!(
            refusal.contains("exec-someone-elses")
                && refusal.contains("another principal's self-enrolled machine"),
            "{argv:?} must name the executor and why it is not usable: {refusal}"
        );
    }
    // Nothing was created on either route.
    assert_eq!(stub.branch_creates.load(Ordering::SeqCst), 0);
    assert_eq!(stub.task_creates.load(Ordering::SeqCst), 0);

    // The premise: the same two commands against an executor this caller MAY
    // use are admitted, so the refusals above are about entitlement and not
    // about the commands being broken.
    let output = stub.run(
        scratch.path(),
        &[
            "branch",
            "create",
            "--name",
            "m9-allowed",
            "--executor",
            "exec-mine",
            "--from-snapshot",
            "snap-1",
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "an entitled executor must be admitted: {}",
        stderr_of(&output)
    );
    assert_eq!(stub.branch_creates.load(Ordering::SeqCst), 1);

    stub.stop().await;
}

/// An empty fleet and an unentitled caller produce different, actionable
/// messages from the real binary. Fails if both render as an empty list, which
/// sends the reader to the wrong remedy.
///
/// @tag ah-cli
/// @tag fleet-connect
/// @tag integration
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_no_executors_is_distinguishable_from_no_entitlement() {
    let scratch = tempfile::tempdir().expect("scratch dir");

    let empty = Stub::start(inventory(Vec::new(), FleetEntitlement::Entitled)).await;
    let empty_text = {
        let output = empty.run(scratch.path(), &["executor", "list"]);
        assert!(
            output.status.success(),
            "an empty fleet is not an error: {}",
            stderr_of(&output)
        );
        stdout_of(&output)
    };
    let empty_json: Value = serde_json::from_str(&stdout_of(
        &empty.run(scratch.path(), &["executor", "list", "--json"]),
    ))
    .expect("empty --json parses");
    empty.stop().await;

    let forbidden = Stub::start(inventory(
        Vec::new(),
        FleetEntitlement::NotEntitled {
            missing_entitlement: "org.view".to_string(),
            role: Some("billing_admin".to_string()),
        },
    ))
    .await;
    let forbidden_text = {
        let output = forbidden.run(scratch.path(), &["executor", "list"]);
        assert!(
            output.status.success(),
            "a refusal to enumerate is reported, not an invocation error: {}",
            stderr_of(&output)
        );
        stdout_of(&output)
    };
    let forbidden_json: Value = serde_json::from_str(&stdout_of(
        &forbidden.run(scratch.path(), &["executor", "list", "--json"]),
    ))
    .expect("forbidden --json parses");
    forbidden.stop().await;

    // The premise: both really did list zero executors. Without this the
    // assertions below could pass because one of them listed something.
    assert_eq!(empty_json["count"], serde_json::json!(0));
    assert_eq!(forbidden_json["count"], serde_json::json!(0));

    // The conclusion: the two are different, and each sends the reader to its
    // own remedy.
    assert_ne!(
        empty_text, forbidden_text,
        "an empty fleet and a forbidden one must not print the same sentence"
    );
    assert!(
        empty_text.contains("no executors")
            && empty_text.contains("ah login --bootstrap-token-file"),
        "an empty fleet must send the reader to enrollment: {empty_text}"
    );
    assert!(
        !empty_text.contains("not entitled"),
        "an empty fleet must not read as a refusal: {empty_text}"
    );
    assert!(
        forbidden_text.contains("not entitled")
            && forbidden_text.contains("billing_admin")
            && forbidden_text.contains("NOTHING about how many executors exist"),
        "a refusal must name the role and disclaim the count: {forbidden_text}"
    );
    assert!(
        !forbidden_text.contains("ah login --bootstrap-token-file"),
        "a refusal must not send the reader to enrollment: {forbidden_text}"
    );

    // And in `--json`, the distinction is a field rather than a sentence, so a
    // machine caller branches on it.
    assert_eq!(
        empty_json["entitlement"]["status"],
        serde_json::json!("entitled")
    );
    assert_eq!(
        forbidden_json["entitlement"]["status"],
        serde_json::json!("not-entitled")
    );
    assert_eq!(
        forbidden_json["entitlement"]["missingEntitlement"],
        serde_json::json!("org.view")
    );
    assert_eq!(
        forbidden_json["entitlement"]["role"],
        serde_json::json!("billing_admin")
    );
}
