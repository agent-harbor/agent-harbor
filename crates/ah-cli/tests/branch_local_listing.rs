// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cells for the one thing that made a stranded branch unrecoverable by hand:
//! **the commands a user is told to run must see the branches this host owns.**
//!
//! `ah branch create` has routed local-vs-remote since M17 — with no
//! `--remote-server` it provisions through the local providers and records the
//! obligation in the local resource-intent ledger. `list`, `show` and `delete`
//! had no such split: they went unconditionally to a REST surface. On a host
//! holding three live ZFS clones from review sessions that produced
//!
//! - `ah branch list` → nothing on stdout,
//! - `ah branch resources` → all four branch ids, three with live clones,
//! - `ah branch delete <id>` → a failure about a REST target the user never
//!   asked for.
//!
//! So the ledger knew and the user-facing listing did not, and the only ids a
//! user could obtain (from `resources`, or from `zfs list`) were ids `delete`
//! refused. These tests pin the local half of each split.
//!
//! ## What is real here and what is not
//!
//! Real: the `ah` binary, its argument routing, the resource-intent ledger it
//! reads, the ledger-backed rendering, and — for `delete` — the *same* reclaim
//! `ah branch rm` drives (`cleanup_durable_zfs_branch` +
//! `reap_branch_closure`). Not real: the ZFS substrate. No test here names a
//! dataset in a pool that exists, and the reclaim-failure cell fails inside
//! token derivation, before anything could contact the snapshot daemon. A
//! separately filed defect (teardown cannot destroy a clone that holds its own
//! snapshots — `filesystem has children`) means a local `delete` may legitimately
//! fail; what is asserted here is that such a failure is *legible*, not that it
//! is fixed.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use ah_local_db::{
    Database, ResourceIntentPlan, ResourceIntentStore, ResourceProvider as LedgerProvider,
};
use ah_rest_api_contract::{
    AgentHarborFsBranchInfo, ListAgentHarborFsBranchesResponse, SnapshotReference,
};
use axum::{Json, Router, extract::State, routing::get};
use chrono::Utc;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// One ledger for the whole test binary.
///
/// Deliberately shared, for the same reason
/// `preserved_workspace_survives_owner_exit.rs` shares one: every test needs
/// `AH_HOME` to point at the place its children write, and tests in one binary
/// run in parallel, so a per-test `AH_HOME` would have them overwrite each
/// other's process environment. Independence comes from a unique branch id per
/// test instead, and every assertion is a `contains`, never a count.
fn ah_home() -> &'static Path {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| TempDir::new().expect("create test AH_HOME")).path()
}

fn point_at_test_ledger() -> &'static Path {
    let home = ah_home();
    std::env::set_var("AH_HOME", home);
    std::env::set_var("HOME", home);
    home
}

async fn open_ledger() -> Database {
    Database::open_daemon_default()
        .await
        .expect("open the test resource-intent ledger")
}

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// `ah`, pointed at the test ledger and insulated from the developer's own
/// configuration: any ambient remote target would send these invocations down
/// the REST path, which is the path under test in exactly one cell.
fn ah_command() -> Command {
    let mut command = Command::new(ah_bin());
    command
        .env("AH_HOME", ah_home())
        .env("HOME", ah_home())
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_BASE_URL");
    command
}

fn run_ah(args: &[&str]) -> Output {
    ah_command().args(args).reliable_output().unwrap_or_else(|error| {
        panic!("failed to run `ah {}`: {error}", args.join(" "));
    })
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn describe(args: &[&str], output: &Output) -> String {
    format!(
        "`ah {}` exited {:?}\n--- stdout ---\n{}--- stderr ---\n{}",
        args.join(" "),
        output.status.code(),
        stdout_of(output),
        stderr_of(output),
    )
}

fn unique_branch(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("branch-{prefix}-{}-{nanos}", std::process::id())
}

/// Seed the durable state a local `ah branch create` leaves behind for a
/// session-owned ZFS workspace: the ownership root, the R1 intent naming the
/// planned closure, and the R2 identity write-back that advances it to
/// `running`. Returns the clone identity the listing must show.
///
/// The pool name cannot exist, so nothing here can touch a real dataset even if
/// a privileged daemon were listening.
async fn seed_zfs_branch(store: &ResourceIntentStore, branch: &str) -> String {
    let dataset = format!("ah-no-such-pool/{branch}");
    let clone = ah_fs_snapshots::resource_provider::zfs_identity::plan_clone_name(&dataset, branch);
    store.ensure_branch(branch).await.expect("commit the ownership root");
    let intent = store
        .commit_intent(&ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: "workspace-closure".to_string(),
            planned_name: clone.clone(),
            idempotency_token: format!("zfs-workspace:{branch}"),
        })
        .await
        .expect("commit the write-ahead intent");
    store
        .record_identity(&intent.id, &clone)
        .await
        .expect("record the substrate identity");
    clone
}

/// Seed a branch whose durable ZFS plan **cannot** yield a cleanup token: the
/// planned clone is not bound to the owning branch's identity, so
/// `zfs_workspace_cleanup_token_from_intent` fails closed.
///
/// This is the cheapest honest stand-in for "the reclaim failed": it reaches the
/// real reclaim (`cleanup_durable_zfs_branch`) and fails inside it, without
/// contacting the snapshot daemon or naming a dataset anything could destroy.
async fn seed_unreclaimable_zfs_branch(store: &ResourceIntentStore, branch: &str) {
    store.ensure_branch(branch).await.expect("commit the ownership root");
    let intent = store
        .commit_intent(&ResourceIntentPlan {
            branch_id: branch.to_string(),
            provider: LedgerProvider::Zfs,
            resource_kind: "workspace-closure".to_string(),
            // No `-ah_branch_<branch>` suffix: outside the durable branch identity.
            planned_name: "ah-no-such-pool/unbound-clone".to_string(),
            idempotency_token: format!("zfs-workspace:{branch}"),
        })
        .await
        .expect("commit the write-ahead intent");
    store
        .record_identity(&intent.id, "ah-no-such-pool/unbound-clone")
        .await
        .expect("record the substrate identity");
}

// ---------------------------------------------------------------------------
// The REST stub, for the one cell that must still take the REST path
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct ListCapture {
    hits: Arc<Mutex<usize>>,
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_branch_list_stub(capture: ListCapture) -> RunningServer {
    let app = Router::new()
        .route("/api/v1/branches", get(serve_branch_list))
        .with_state(capture);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the stub listener");
    let base_url = format!("http://{}", listener.local_addr().expect("stub address"));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock branch-list server");
    });
    RunningServer { base_url, handle }
}

/// The branch only the *server* knows about.
const REMOTE_ONLY_BRANCH: &str = "branch-served-by-rest-only";
const REMOTE_ONLY_WORKSPACE: &str = "/srv/workspaces/rest-only";

async fn serve_branch_list(
    State(capture): State<ListCapture>,
) -> Json<ListAgentHarborFsBranchesResponse> {
    *capture.hits.lock().expect("capture mutex") += 1;
    let snapshot = |id: &str| SnapshotReference {
        kind: "snapshot".to_string(),
        id: id.to_string(),
        content_id: format!("ah1s:{id}"),
    };
    Json(ListAgentHarborFsBranchesResponse {
        branches: vec![AgentHarborFsBranchInfo {
            id: REMOTE_ONLY_BRANCH.to_string(),
            name: None,
            workspace_path: REMOTE_ONLY_WORKSPACE.to_string(),
            session_id: None,
            base_snapshot: snapshot("snap-base"),
            head_snapshot: snapshot("snap-head"),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }],
    })
}

// ---------------------------------------------------------------------------
// The properties
// ---------------------------------------------------------------------------

/// **The regression, inverted.** With no `--remote-server`, `ah branch list`
/// reports a branch that exists only in the local resource-intent ledger, and
/// names the resource it still owns — which is what makes the printed id
/// actionable rather than a bare string.
///
/// Before the fix this printed nothing at all on stdout and failed asking for a
/// REST target.
#[tokio::test]
#[serial_test::serial(env)]
async fn local_list_reports_a_branch_only_the_ledger_knows() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("listed");
    let clone = seed_zfs_branch(&store, &branch).await;

    let args = ["branch", "list"];
    let output = run_ah(&args);
    assert!(output.status.success(), "{}", describe(&args, &output));
    let stdout = stdout_of(&output);
    assert!(
        stdout.contains(&branch),
        "`ah branch list` must report the branch the local ledger owns; {}",
        describe(&args, &output)
    );
    assert!(
        stdout.contains(&clone),
        "the listing must name the resource the branch still owns, or its id is not actionable; {}",
        describe(&args, &output)
    );
    assert!(
        stdout.contains("age 0d, idle 0d"),
        "the listing must carry the age/idle vocabulary `ah branch resources` uses; {}",
        describe(&args, &output)
    );

    // And it agrees with `resources`, which is the whole point: these two
    // surfaces read the same rows and must not disagree about which branches
    // this host owns.
    let resources_args = ["branch", "resources"];
    let resources = run_ah(&resources_args);
    assert!(
        resources.status.success(),
        "{}",
        describe(&resources_args, &resources)
    );
    assert!(
        stdout_of(&resources).contains(&branch),
        "`ah branch resources` must report the same branch; {}",
        describe(&resources_args, &resources)
    );
}

/// `--json` is well-formed and carries the same facts as the human form: the
/// branch id, its age/idle seconds, its abandonment verdict, and the resources
/// it owns.
#[tokio::test]
#[serial_test::serial(env)]
async fn local_list_json_carries_the_same_facts_as_the_human_form() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("json");
    let clone = seed_zfs_branch(&store, &branch).await;

    let args = ["branch", "list", "--json"];
    let output = run_ah(&args);
    assert!(output.status.success(), "{}", describe(&args, &output));
    let stdout = stdout_of(&output);
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|error| panic!("`--json` must be well-formed: {error}\n{stdout}"));

    let branches = parsed
        .get("branches")
        .and_then(|value| value.as_array())
        .unwrap_or_else(|| panic!("`--json` must carry a `branches` array; got {parsed}"));
    assert_eq!(
        parsed.get("count").and_then(serde_json::Value::as_u64),
        Some(branches.len() as u64),
        "`count` must match the rows it counts; got {parsed}"
    );
    let row = branches
        .iter()
        .find(|row| row.get("branch_id").and_then(serde_json::Value::as_str) == Some(&branch))
        .unwrap_or_else(|| panic!("`--json` must include the seeded branch; got {parsed}"));

    assert!(
        row.get("age_secs").and_then(serde_json::Value::as_u64).is_some(),
        "the JSON row must carry the age the human form prints; got {row}"
    );
    assert!(
        row.get("idle_secs").and_then(serde_json::Value::as_u64).is_some(),
        "the JSON row must carry the idle time the human form prints; got {row}"
    );
    assert_eq!(
        row.get("abandoned").and_then(serde_json::Value::as_bool),
        Some(false),
        "a freshly seeded branch is not abandoned; got {row}"
    );
    let resources = row
        .get("resources")
        .and_then(|value| value.as_array())
        .unwrap_or_else(|| panic!("the JSON row must carry the owned resources; got {row}"));
    let resource = resources
        .iter()
        .find(|entry| {
            entry.get("resource_identity").and_then(serde_json::Value::as_str) == Some(&clone)
        })
        .unwrap_or_else(|| panic!("the JSON row must name the owned clone; got {row}"));
    assert_eq!(
        resource.get("provider").and_then(serde_json::Value::as_str),
        Some("zfs"),
        "the resource must name the provider that holds it; got {resource}"
    );
    assert_eq!(
        resource.get("state").and_then(serde_json::Value::as_str),
        Some("running"),
        "the resource must name its obligation's lifecycle state; got {resource}"
    );

    // The same facts, from the same invocation minus `--json`.
    let human_args = ["branch", "list"];
    let human = run_ah(&human_args);
    let human_stdout = stdout_of(&human);
    assert!(
        human_stdout.contains(&branch) && human_stdout.contains(&clone),
        "the human form must carry the facts the JSON form carries; {}",
        describe(&human_args, &human)
    );
}

/// **The other half of the split.** With `--remote-server`, `list` still takes
/// the REST path: the server is actually contacted, its branch is printed in the
/// REST shape (`id<TAB>workspacePath`), and the local ledger's branches are not
/// mixed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn remote_list_still_takes_the_rest_path() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("not-remote");
    seed_zfs_branch(&store, &branch).await;

    let capture = ListCapture::default();
    let server = start_branch_list_stub(capture.clone()).await;

    let args = [
        "branch",
        "list",
        "--remote-server",
        server.base_url.as_str(),
    ];
    let output = run_ah(&args);
    assert!(output.status.success(), "{}", describe(&args, &output));
    let stdout = stdout_of(&output);

    assert_eq!(
        *capture.hits.lock().expect("capture mutex"),
        1,
        "`--remote-server` must reach the server's branch index; {}",
        describe(&args, &output)
    );
    assert_eq!(
        stdout.trim(),
        format!("{REMOTE_ONLY_BRANCH}\t{REMOTE_ONLY_WORKSPACE}"),
        "the REST shape must be unchanged; {}",
        describe(&args, &output)
    );
    assert!(
        !stdout.contains(&branch),
        "a REST listing must not be mixed with the local ledger; {}",
        describe(&args, &output)
    );

    server.stop().await;
}

/// The server-only filters are refused locally rather than silently ignored.
///
/// `--workspace-path` and `--session` narrow a *server's* branch index; the local
/// ledger records branches by id and has no column either one could match. A
/// filter that is accepted and then ignored is the same class of defect as this
/// whole issue — a command that looks like it answered.
#[tokio::test]
#[serial_test::serial(env)]
async fn local_list_refuses_the_filters_only_a_server_can_apply() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let _db = open_ledger().await;

    for (flag, value) in [
        ("--workspace-path", "/some/workspace"),
        ("--session", "session-1"),
    ] {
        let args = ["branch", "list", flag, value];
        let output = run_ah(&args);
        assert!(
            !output.status.success(),
            "{flag} cannot be applied to the local ledger and must not be silently ignored; {}",
            describe(&args, &output)
        );
        let stderr = stderr_of(&output);
        assert!(
            stderr.contains(flag) && stderr.contains("--remote-server"),
            "the refusal must name the flag and the target that supports it; {}",
            describe(&args, &output)
        );
    }
}

/// `show` resolves an id the local ledger holds, and reports the same facts
/// `list` prints for that branch.
#[tokio::test]
#[serial_test::serial(env)]
async fn local_show_resolves_a_ledger_id() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("shown");
    let clone = seed_zfs_branch(&store, &branch).await;

    let args = ["branch", "show", &branch];
    let output = run_ah(&args);
    assert!(output.status.success(), "{}", describe(&args, &output));
    let stdout = stdout_of(&output);
    assert!(
        stdout.contains(&branch) && stdout.contains(&clone),
        "`ah branch show` must resolve a local id and report its resources; {}",
        describe(&args, &output)
    );

    let json_args = ["branch", "show", &branch, "--json"];
    let json_output = run_ah(&json_args);
    assert!(
        json_output.status.success(),
        "{}",
        describe(&json_args, &json_output)
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout_of(&json_output).trim())
        .unwrap_or_else(|error| {
            panic!(
                "`show --json` must be well-formed: {error}\n{}",
                describe(&json_args, &json_output)
            )
        });
    assert_eq!(
        parsed.get("branch_id").and_then(serde_json::Value::as_str),
        Some(branch.as_str()),
        "`show --json` must carry the branch id; got {parsed}"
    );
}

/// An id no ledger row holds is an error naming the surface that *does*
/// enumerate ids. The reported failure mode was the opposite: a command that
/// refused ids only `resources` and `zfs list` could produce, and said nothing.
#[tokio::test]
#[serial_test::serial(env)]
async fn local_show_and_delete_name_the_listing_for_an_unknown_id() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let _db = open_ledger().await;

    for verb in ["show", "delete"] {
        let args = ["branch", verb, "branch-no-such-id"];
        let output = run_ah(&args);
        assert!(
            !output.status.success(),
            "`ah branch {verb}` must fail on an id the ledger does not hold; {}",
            describe(&args, &output)
        );
        let stderr = stderr_of(&output);
        assert!(
            stderr.contains("branch-no-such-id") && stderr.contains("ah branch list"),
            "the diagnostic must name the id and the listing that enumerates ids; {}",
            describe(&args, &output)
        );
    }
}

/// **`delete` reaches the local reclaim.** A branch whose ownership root the
/// ledger holds is handed to the same reclaim `ah branch rm` drives, and reports
/// in that reclaim's own words — not the REST path's "requires
/// --remote-server", which is what a user asking about a local branch used to
/// get.
#[tokio::test]
#[serial_test::serial(env)]
async fn local_delete_reaches_the_local_reclaim() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("reclaimed");
    store.ensure_branch(&branch).await.expect("commit the ownership root");

    let args = ["branch", "delete", &branch];
    let output = run_ah(&args);
    assert!(output.status.success(), "{}", describe(&args, &output));
    let stdout = stdout_of(&output);
    assert!(
        stdout.contains(&branch),
        "`ah branch delete` must report on the branch it was given; {}",
        describe(&args, &output)
    );
    assert!(
        stdout.contains("No resources found for branch"),
        "`ah branch delete` must delegate to the local reclaim, whose report this is; {}",
        describe(&args, &output)
    );
    assert!(
        !stderr_of(&output).contains("remote-server"),
        "a local branch id must never be answered with a REST-target complaint; {}",
        describe(&args, &output)
    );
}

/// **A reclaim failure is legible.** A separately filed defect means a local
/// `delete` can legitimately fail (ZFS refuses to destroy a clone that holds its
/// own snapshots). That failure must name the branch and say the resources were
/// not reclaimed — the symptom it replaces was exit 1 with nothing on either
/// stream, which reads as a no-op.
#[tokio::test]
#[serial_test::serial(env)]
async fn local_delete_reports_a_reclaim_failure_instead_of_exiting_silently() {
    let _env = env_snapshot::EnvSnapshot::take();
    point_at_test_ledger();
    let db = open_ledger().await;
    let store = ResourceIntentStore::new(db.pool());
    let branch = unique_branch("unreclaimable");
    seed_unreclaimable_zfs_branch(&store, &branch).await;

    let args = ["branch", "delete", &branch];
    let output = run_ah(&args);
    assert!(
        !output.status.success(),
        "a reclaim that could not run must not report success; {}",
        describe(&args, &output)
    );
    let stderr = stderr_of(&output);
    assert!(
        !stderr.trim().is_empty(),
        "a failed reclaim must say something; {}",
        describe(&args, &output)
    );
    assert!(
        stderr.contains(&branch),
        "the diagnostic must name the branch that was not reclaimed; {}",
        describe(&args, &output)
    );
    assert!(
        stderr.contains("not reclaimed"),
        "the diagnostic must say the resources were not reclaimed; {}",
        describe(&args, &output)
    );
    assert!(
        stderr.contains("ah-no-such-pool/unbound-clone"),
        "the diagnostic must name the resource that blocked the reclaim; {}",
        describe(&args, &output)
    );

    // And the branch is still there to retry, which is what the message claims.
    let list_args = ["branch", "list"];
    let listing = run_ah(&list_args);
    assert!(
        stdout_of(&listing).contains(&branch),
        "a branch whose reclaim failed must still be listed; {}",
        describe(&list_args, &listing)
    );
}
