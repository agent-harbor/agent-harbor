// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The core side of the plugin `sessions.read` capability (protocol 1.3,
//! `specs/Plugin-Framework.md` § Host Capabilities, "Sessions read"; the
//! operator's decision of 2026-11-22, PMON-M3): the supervisor answers a
//! host's `sessions/query` lines from the server's session store, for the
//! querying tenant only and only for a plugin that tenant's `hello` granted
//! the capability.
//!
//! - `sessions_queries_are_answered_per_tenant_and_refused_without_the_grant`:
//!   the supervised child is a stand-in host (a shell script that writes the
//!   `hello` and query lines and appends its stdin to a capture file), so the
//!   test reads exactly the `sessions/result` lines the supervisor writes. The
//!   source is the production [`StoreSessionsSource`] over an
//!   [`InMemorySessionStore`] holding sessions of two organizations, of tenant
//!   zero and of none.
//! - `the_real_host_round_trips_sessions_for_its_tenant_only`: the REAL
//!   `serve.ts` host runs the `plugins-sessions` fixture plugins for two
//!   tenants; each probe's frame (read off the frame hub) lists exactly its own
//!   tenant's running sessions, and the plugin without the grant is refused.

#![cfg(unix)]

mod plugin_host_support;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionStatus,
};
use ah_rest_server::models::{InMemorySessionStore, SessionStore};
use ah_rest_server::plugin_frames::plugin_frame_hub;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_rest_server::plugin_sessions::{StoreSessionsSource, register_plugin_sessions_source};
use serde_json::{Value, json};

const ORG_A: &str = "11111111-1111-1111-1111-111111111111";
const ORG_B: &str = "22222222-2222-2222-2222-222222222222";

fn task_request(org: Option<&str>) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: org.map(str::to_string),
        project_id: Some("project-test".into()),
        prompt: "a prompt sessions.read never returns".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Test Agent".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// One session to seed: its organization, status, description, host and
/// whether it awaits input.
struct Seed {
    org: Option<&'static str>,
    status: SessionStatus,
    description: &'static str,
    host: Option<&'static str>,
    awaiting: bool,
}

/// An in-memory store holding the seeds; returns it and each seed's id, in
/// order.
async fn seeded_store(seeds: &[Seed]) -> (Arc<dyn SessionStore>, Vec<String>) {
    let store = InMemorySessionStore::new();
    let mut ids = Vec::new();
    for seed in seeds {
        let id = store
            .create_session(&task_request(seed.org))
            .await
            .expect("create session")
            .remove(0);
        let mut internal = store.get_session(&id).await.expect("read").expect("session");
        internal.session.status = seed.status.clone();
        internal.session.description = Some(seed.description.to_string());
        internal.session.workspace.host = seed.host.map(str::to_string);
        internal.session.activity.awaiting_input = seed.awaiting;
        store.update_session(&id, &internal).await.expect("update session");
        ids.push(id);
    }
    (Arc::new(store), ids)
}

/// This test's own log file (one per test, named in its failure messages).
fn log_path(test: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "ah-plugin-sessions-query-{test}-{}.log",
        std::process::id()
    ))
}

/// Append one line to a test's log file.
fn log(path: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// The stdin lines the stand-in host captured so far.
fn captured(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("an NDJSON line"))
        .collect()
}

async fn wait_for(what: &str, mut pred: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !pred() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn hello(tenant: &str, plugins: Value) -> Value {
    json!({
        "method": "hello", "scope": "tenant", "tenant": tenant,
        "params": { "protocol": "1.3", "plugins": plugins },
    })
}

fn query(
    request_id: &str,
    scope: &str,
    tenant: Option<&str>,
    plugin: &str,
    status: Option<&str>,
) -> Value {
    let mut params = json!({ "requestId": request_id, "plugin": plugin });
    if let Some(status) = status {
        params["status"] = json!(status);
    }
    json!({ "method": "sessions/query", "scope": scope, "tenant": tenant, "params": params })
}

#[tokio::test]
async fn sessions_queries_are_answered_per_tenant_and_refused_without_the_grant() {
    let (store, ids) = seeded_store(&[
        Seed {
            org: Some(ORG_A),
            status: SessionStatus::Running,
            description: "promote-a@promotions",
            host: Some("h-a"),
            awaiting: true,
        },
        Seed {
            org: Some(ORG_A),
            status: SessionStatus::Running,
            description: "other-a@promotions",
            host: None,
            awaiting: false,
        },
        Seed {
            org: Some(ORG_A),
            status: SessionStatus::Completed,
            description: "done-a@promotions",
            host: None,
            awaiting: false,
        },
        Seed {
            org: Some(ORG_B),
            status: SessionStatus::Running,
            description: "promote-b@promotions",
            host: Some("h-b"),
            awaiting: false,
        },
        Seed {
            org: Some(ah_local_db::DEFAULT_TENANT_ID),
            status: SessionStatus::Running,
            description: "local@promotions",
            host: None,
            awaiting: false,
        },
        Seed {
            org: None,
            status: SessionStatus::Running,
            description: "unscoped@promotions",
            host: None,
            awaiting: false,
        },
    ])
    .await;
    let [a_run_1, a_run_2, a_done, b_run, zero_run, _unscoped] = &ids[..] else {
        panic!("six sessions");
    };
    // A multi-tenant server: unscoped sessions belong to no organization.
    register_plugin_sessions_source(Arc::new(StoreSessionsSource::new(&store, None, false)));

    let dir = tempfile::tempdir().expect("temp dir");
    let capture = dir.path().join("stdin.ndjson");
    let granted = json!([
        { "id": "reader", "version": "1", "capabilities": { "sessions": ["read"] } },
        { "id": "data-only", "version": "1", "capabilities": { "data": ["read"], "scopes": ["global"] } },
    ]);
    let lines = [
        hello(ORG_A, granted.clone()),
        hello(
            ORG_B,
            json!([{ "id": "reader", "version": "1", "capabilities": { "sessions": ["read"] } }]),
        ),
        hello(
            "t1",
            json!([{ "id": "reader", "version": "1", "capabilities": { "sessions": ["read"] } }]),
        ),
        query(
            "a-running",
            "tenant",
            Some(ORG_A),
            "reader",
            Some("running"),
        ),
        query("a-all", "tenant", Some(ORG_A), "reader", None),
        query("b-all", "tenant", Some(ORG_B), "reader", None),
        query(
            "t1-running",
            "tenant",
            Some("t1"),
            "reader",
            Some("running"),
        ),
        query("data-only", "tenant", Some(ORG_A), "data-only", None),
        query("not-enabled", "tenant", Some(ORG_A), "stranger", None),
        query("shared", "shared", None, "reader", None),
        query(
            "bad-status",
            "tenant",
            Some(ORG_A),
            "reader",
            Some("running' OR '1"),
        ),
    ];
    let script_out = dir.path().join("host-out.ndjson");
    std::fs::write(
        &script_out,
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .expect("write host output");
    let script = dir.path().join("stand-in-host.sh");
    std::fs::write(
        &script,
        format!(
            "cat '{}'\nexec cat >> '{}'\n",
            script_out.display(),
            capture.display()
        ),
    )
    .expect("write stand-in host");
    let sup = PluginHostSupervisor::spawn(PluginHostConfig {
        plugins_dir: dir.path().to_path_buf(),
        tsx_bin: PathBuf::from("/bin/sh"),
        serve_entry: script,
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(1),
    });

    let results = || -> BTreeMap<String, Value> {
        captured(&capture)
            .into_iter()
            .filter(|l| l["method"] == "sessions/result")
            .map(|l| (l["params"]["requestId"].as_str().unwrap().to_string(), l))
            .collect()
    };
    wait_for("the eight answers", || results().len() >= 8).await;
    let results = results();
    sup.shutdown().await;
    let log_file = log_path("answered_per_tenant");
    for (id, line) in &results {
        log(&log_file, &format!("{id}: {line}"));
    }
    assert_eq!(
        results.len(),
        8,
        "one answer per answerable query, none for anything else (log: {})",
        log_file.display()
    );

    let ids_of = |request: &str| -> BTreeSet<String> {
        results[request]["params"]["sessions"]
            .as_array()
            .unwrap_or_else(|| panic!("{request} answered with sessions: {}", results[request]))
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    };
    let set = |ids: &[&String]| ids.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    // Org A's running sessions only: not B's, not tenant zero's, not unscoped.
    assert_eq!(ids_of("a-running"), set(&[a_run_1, a_run_2]));
    assert_eq!(ids_of("a-all"), set(&[a_run_1, a_run_2, a_done]));
    assert_eq!(ids_of("b-all"), set(&[b_run]));
    // The single-tenant default tenant reads tenant zero.
    assert_eq!(ids_of("t1-running"), set(&[zero_run]));
    // Each answer is tagged with the tenant that asked and echoes the plugin.
    assert_eq!(results["b-all"]["tenant"], ORG_B);
    assert_eq!(results["a-running"]["params"]["plugin"], "reader");

    // What a session shows: id, description, status, awaiting input, last
    // change, host; nothing of its content.
    let a1 = results["a-running"]["params"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == json!(a_run_1))
        .unwrap()
        .clone();
    let keys: BTreeSet<&str> = a1.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "awaitingInput",
            "description",
            "host",
            "id",
            "status",
            "updatedAt"
        ])
    );
    assert_eq!(a1["description"], "promote-a@promotions");
    assert_eq!(a1["status"], "running");
    assert_eq!(a1["awaitingInput"], true);
    assert_eq!(a1["host"], "h-a");
    assert!(chrono::DateTime::parse_from_rfc3339(a1["updatedAt"].as_str().unwrap()).is_ok());
    assert!(!results["a-all"].to_string().contains("a prompt sessions.read never returns"));

    // Refusals, each with its code and no sessions.
    let code = |request: &str| {
        assert!(
            results[request]["params"]["sessions"].is_null(),
            "{request}"
        );
        results[request]["params"]["error"]["code"].as_str().unwrap().to_string()
    };
    assert_eq!(
        code("data-only"),
        "not-granted",
        "data.read does not imply sessions.read"
    );
    assert_eq!(
        code("not-enabled"),
        "not-granted",
        "a plugin the tenant has not enabled"
    );
    assert_eq!(code("shared"), "shared-tier");
    assert_eq!(code("bad-status"), "invalid");
}

#[tokio::test]
async fn the_real_host_round_trips_sessions_for_its_tenant_only() {
    let (store, ids) = seeded_store(&[
        Seed {
            org: Some(ORG_A),
            status: SessionStatus::Running,
            description: "promote-a@promotions",
            host: Some("h-a"),
            awaiting: true,
        },
        Seed {
            org: Some(ORG_A),
            status: SessionStatus::Completed,
            description: "done-a@promotions",
            host: None,
            awaiting: false,
        },
        Seed {
            org: Some(ORG_B),
            status: SessionStatus::Running,
            description: "promote-b@promotions",
            host: None,
            awaiting: false,
        },
    ])
    .await;
    register_plugin_sessions_source(Arc::new(StoreSessionsSource::new(&store, None, false)));

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf();
    let dir = tempfile::tempdir().expect("temp dir");
    let enablement = dir.path().join("enablement.json");
    std::fs::write(
        &enablement,
        json!({ "tenants": { ORG_A: ["sessions-probe", "sessions-nogrant"], ORG_B: ["sessions-probe"] } })
            .to_string(),
    )
    .expect("write enablement");
    // nextest runs each test in its own process, so this env var is the test's own.
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &enablement);

    let mut feed_a = plugin_frame_hub().subscribe(ORG_A);
    let mut feed_b = plugin_frame_hub().subscribe(ORG_B);
    let sup = PluginHostSupervisor::spawn(PluginHostConfig {
        plugins_dir: root.join("js-libs/plugin-host/tests/fixtures/plugins-sessions"),
        tsx_bin: plugin_host_support::repo_tsx_bin(),
        serve_entry: root.join("js-libs/plugin-host/src/serve.ts"),
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(2),
    });

    // The first frame of each (tenant, plugin), by contribution id.
    async fn frames(
        feed: &mut tokio::sync::broadcast::Receiver<ah_plugin_protocol::relay::SseEvent>,
        want: &[&str],
    ) -> HashMap<String, String> {
        let mut got = HashMap::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        while want.iter().any(|w| !got.contains_key(*w)) {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let ev = tokio::time::timeout(left, feed.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {want:?}; got {got:?}"))
                .expect("the frame feed");
            let payload: Value = serde_json::from_str(&ev.data).unwrap_or(Value::Null);
            if let (Some(id), Some(html)) =
                (payload["contributionId"].as_str(), payload["html"].as_str())
            {
                got.entry(id.to_string()).or_insert_with(|| html.to_string());
            }
        }
        got
    }
    let a = frames(
        &mut feed_a,
        &["sessions-probe:panel", "sessions-nogrant:panel"],
    )
    .await;
    let b = frames(&mut feed_b, &["sessions-probe:panel"]).await;
    sup.shutdown().await;
    let log_file = log_path("real_host_round_trip");
    log(&log_file, &format!("org A: {a:?}\norg B: {b:?}"));

    let listed = |html: &str| -> Vec<String> {
        let attr = html
            .split("data-sessions=\"")
            .nth(1)
            .unwrap_or_else(|| panic!("a sessions list in {html} (log: {})", log_file.display()))
            .split('"')
            .next()
            .unwrap()
            .to_string();
        attr.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect()
    };
    // Each tenant's probe lists exactly its own running sessions (the probe
    // asks for `running`), with what the capability returns.
    assert_eq!(
        listed(&a["sessions-probe:panel"]),
        [format!(
            "{}|running|awaiting|promote-a@promotions|h-a",
            ids[0]
        )]
    );
    assert_eq!(
        listed(&b["sessions-probe:panel"]),
        [format!("{}|running|idle|promote-b@promotions|", ids[2])]
    );
    assert!(
        !a["sessions-probe:panel"].contains(&ids[2]),
        "org B's session never reaches org A"
    );
    // The plugin without the grant is refused (by the host before the core).
    assert!(
        a["sessions-nogrant:panel"].contains("data-error=\"not-granted\""),
        "{}",
        a["sessions-nogrant:panel"]
    );
}

/// A source that ignores the organization and the status it is asked for:
/// what `answer` must survive on its own (the defense in depth the spec
/// names), whatever the store layer does.
struct EverySessionSource {
    sessions: Vec<ah_rest_api_contract::Session>,
    fail: bool,
}

#[async_trait::async_trait]
impl ah_rest_server::plugin_sessions::PluginSessionsSource for EverySessionSource {
    async fn list(
        &self,
        _org_id: &str,
        _status: Option<&str>,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::Session>> {
        if self.fail {
            anyhow::bail!("db at /secret/internal/path is locked");
        }
        Ok(self.sessions.clone())
    }

    fn allow_unscoped(&self) -> bool {
        false
    }
}

/// Added by the independent review (2026-11-23): `answer` itself, over a
/// source that returns every organization's sessions in every status (so the
/// store's tenant rule cannot mask it), keeps only the asking organization's
/// sessions in the asked status, newest `updatedAt` first with ties by id,
/// at most `SESSIONS_QUERY_MAX` with `truncated` set, `updatedAt` being the
/// session record's own; a failing source answers `failed` without its
/// reason, and no source answers `unavailable`.
#[tokio::test]
async fn answer_filters_orders_and_caps_whatever_the_source_returns() {
    use ah_plugin_protocol::messages::{SESSIONS_QUERY_MAX, SessionsQueryParams};
    use ah_rest_server::plugin_sessions::answer;

    let (store, _ids) = seeded_store(&[
        Seed {
            org: Some(ORG_A),
            status: SessionStatus::Running,
            description: "promote-a@promotions",
            host: Some("h-a"),
            awaiting: false,
        },
        Seed {
            org: Some(ORG_A),
            status: SessionStatus::Completed,
            description: "done-a@promotions",
            host: None,
            awaiting: false,
        },
        Seed {
            org: Some(ORG_B),
            status: SessionStatus::Running,
            description: "promote-b@promotions",
            host: None,
            awaiting: false,
        },
    ])
    .await;
    let listed = store
        .list_sessions(&ah_rest_api_contract::FilterQuery::default())
        .await
        .expect("list");
    let of = |org: &str, status: SessionStatus| {
        listed
            .iter()
            .find(|s| s.org_id.as_deref() == Some(org) && s.status == status)
            .expect("a seeded session")
            .clone()
    };
    let (a_running, a_done, b_running) = (
        of(ORG_A, SessionStatus::Running),
        of(ORG_A, SessionStatus::Completed),
        of(ORG_B, SessionStatus::Running),
    );
    let base = chrono::DateTime::parse_from_rfc3339("2026-11-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    // Org A: SESSIONS_QUERY_MAX + 1 running sessions, one second apart, the
    // newest two sharing a time (ties by id); B's and A's completed ones newer
    // than all of them.
    let mut sessions = Vec::new();
    for i in 0..=SESSIONS_QUERY_MAX {
        let mut s = a_running.clone();
        s.id = format!("a-{i:05}");
        let secs = i64::try_from(i.min(SESSIONS_QUERY_MAX - 1)).unwrap();
        s.updated_at = base + chrono::Duration::seconds(secs);
        sessions.push(s);
    }
    let mut newer_b = b_running;
    newer_b.updated_at = base + chrono::Duration::days(30);
    let mut newer_done = a_done;
    newer_done.updated_at = base + chrono::Duration::days(30);
    sessions.push(newer_b);
    sessions.push(newer_done);

    let query = SessionsQueryParams {
        request_id: "r".into(),
        plugin: "reader".into(),
        status: Some("running".into()),
        extra: serde_json::Map::new(),
    };
    let source: Arc<dyn ah_rest_server::plugin_sessions::PluginSessionsSource> =
        Arc::new(EverySessionSource {
            sessions,
            fail: false,
        });
    let result = answer(Some(source), ORG_A, &query).await;
    let got = result.sessions.expect("answered");
    assert!(result.truncated, "one more matched than the cap");
    assert_eq!(got.len(), SESSIONS_QUERY_MAX);
    assert!(
        got.iter().all(|s| s.id.starts_with("a-") && s.status == "running"),
        "only org A's running sessions"
    );
    // Newest first; the two newest share a time and are ordered by id.
    let expected_newest = (base
        + chrono::Duration::seconds(i64::try_from(SESSIONS_QUERY_MAX - 1).unwrap()))
    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert_eq!(got[0].id, format!("a-{:05}", SESSIONS_QUERY_MAX - 1));
    assert_eq!(got[1].id, format!("a-{:05}", SESSIONS_QUERY_MAX));
    assert_eq!(got[0].updated_at, expected_newest);
    assert_eq!(got[1].updated_at, expected_newest);
    assert!(got.windows(2).all(|w| w[0].updated_at >= w[1].updated_at));
    // The oldest (a-00000) is the one cut.
    assert!(!got.iter().any(|s| s.id == "a-00000"));

    // A failing source: `failed`, and its reason stays in the server log.
    let failing: Arc<dyn ah_rest_server::plugin_sessions::PluginSessionsSource> =
        Arc::new(EverySessionSource {
            sessions: Vec::new(),
            fail: true,
        });
    let failed = answer(Some(failing), ORG_A, &query).await;
    let error = failed.error.expect("refused");
    assert_eq!(error.code, "failed");
    assert!(
        !error.message.contains("/secret/internal/path"),
        "{}",
        error.message
    );
    assert!(failed.sessions.is_none());

    // No source registered: `unavailable`.
    let none = answer(None, ORG_A, &query).await;
    assert_eq!(none.error.expect("refused").code, "unavailable");
}
