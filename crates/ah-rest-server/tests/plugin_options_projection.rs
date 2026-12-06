// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PMON-M2, "server projects plugin options and sends updates" (PF-AREQ2,
//! `specs/Plugin-Framework.md` § Plugin Options): setting
//! `extensions.<plugin>.options.<key>` in a tenant's `extensions` fragment
//! writes the values into the host enablement file's `options` for that tenant
//! only, and a configuration reload that changes them sends ONE `plugin/options`
//! line to the running host's stdin without restarting it (same child PID); a
//! reload that changes nothing sends none.
//!
//! The supervised child is a stand-in host, a shell script that appends every
//! stdin line to a capture file, so the test reads exactly what the supervisor
//! writes. (The real host's handling of the line is
//! `js-libs/plugin-host/tests/plugin-options.test.ts`.)

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment};
use ah_rest_server::plugin_host_supervisor::register_host_supervisor;
use ah_rest_server::plugin_host_supervisor::{PluginHostConfig, PluginHostSupervisor};
use ah_rest_server::plugin_tenancy::{
    projected_options, regenerate_host_file_from_config, reload_plugin_options,
    set_plugin_enabled_in_config,
};
use serde_json::{Value, json};

const ORG_A: &str = "11111111-1111-1111-1111-111111111111";
const ORG_B: &str = "22222222-2222-2222-2222-222222222222";
const PLUGIN: &str = "promotion-monitor";

/// Set `extensions.<plugin>.options` in an org's `extensions` fragment (a
/// read-modify-write that keeps enablement), as the options write paths do.
async fn set_options(db: &Database, org: &str, plugin: &str, options: Value) {
    let store = ConfigFragmentsStore::for_database(db);
    let existing = store
        .get_fragment(org, FragmentScope::Org, "", "extensions")
        .await
        .expect("read fragment");
    let (mut document, enforced) = existing
        .map(|f| (f.document, f.enforced))
        .unwrap_or_else(|| (json!({ "extensions": {} }), Vec::new()));
    document["extensions"][plugin]["options"] = options;
    store
        .upsert_fragment(
            org,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "extensions".to_string(),
                document,
                enforced,
                updated_by: None,
            },
        )
        .await
        .expect("write fragment");
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("read file")).expect("parse file")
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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !pred() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A supervisor whose child is `sh <script>`, the script appending its stdin
/// to `capture`.
fn stand_in_host(dir: &Path, capture: &Path) -> PluginHostSupervisor {
    let script = dir.join("capture-host.sh");
    std::fs::write(&script, format!("exec cat >> '{}'\n", capture.display()))
        .expect("write stand-in host");
    PluginHostSupervisor::spawn(PluginHostConfig {
        plugins_dir: dir.to_path_buf(),
        tsx_bin: PathBuf::from("/bin/sh"),
        serve_entry: script,
        commercial: false,
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_secs(1),
    })
}

#[tokio::test]
async fn plugin_options_are_projected_per_tenant_and_a_reload_sends_one_update() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("enablement.json");
    let capture = dir.path().join("stdin.ndjson");
    // nextest runs each test in its own process, so this process-global env var
    // is isolated to this test.
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &file);

    let db = Arc::new(Database::open_in_memory().await.expect("db"));
    let orgs = [ORG_A.to_string(), ORG_B.to_string()];
    for org in &orgs {
        set_plugin_enabled_in_config(&db, org, PLUGIN, true).await.expect("enable");
    }
    // Only org A configures the monitor; org A also configures a plugin it has
    // not enabled, whose values must not be projected.
    set_options(
        &db,
        ORG_A,
        PLUGIN,
        json!({ "refresh-interval": "10m", "repos": ["metacraft-labs/GuiAssert"] }),
    )
    .await;
    set_options(&db, ORG_A, "not-enabled", json!({ "k": "v" })).await;

    // The projection the host reads at spawn: org A's values, under org A only.
    regenerate_host_file_from_config(&db, &orgs).await.expect("project");
    let written = read_json(&file);
    assert_eq!(
        written["tenants"],
        json!({ ORG_A: [PLUGIN], ORG_B: [PLUGIN] }),
        "enablement is projected as before"
    );
    assert_eq!(
        written["options"],
        json!({ ORG_A: { PLUGIN: { "refresh-interval": "10m", "repos": ["metacraft-labs/GuiAssert"] } } }),
        "the values reach the projection for org A only"
    );
    let projected = projected_options(&db, &orgs).await.expect("project options");
    assert_eq!(projected.keys().collect::<Vec<_>>(), [ORG_A]);
    assert!(!projected[ORG_A].contains_key("not-enabled"));

    // A host is running.
    let sup = Arc::new(stand_in_host(dir.path(), &capture));
    register_host_supervisor(&sup);
    wait_for("the host child", || sup.child_pid().is_some()).await;
    let pid = sup.child_pid();

    // A reload that changes nothing sends nothing.
    let sent = reload_plugin_options(&db, &orgs).await.expect("reload");
    assert!(sent.is_empty(), "nothing changed: {sent:?}");

    // Org A changes its interval: one `plugin/options` line, for org A.
    set_options(
        &db,
        ORG_A,
        PLUGIN,
        json!({ "refresh-interval": "1m", "repos": ["metacraft-labs/GuiAssert"] }),
    )
    .await;
    let sent = reload_plugin_options(&db, &orgs).await.expect("reload");
    assert_eq!(sent.len(), 1, "one changed (tenant, plugin): {sent:?}");
    wait_for("the plugin/options line", || !captured(&capture).is_empty()).await;
    let line = &captured(&capture)[0];
    assert_eq!(line["method"], "plugin/options");
    assert_eq!(line["tenant"], ORG_A);
    assert_eq!(
        line["params"],
        json!({
            "plugin": PLUGIN,
            "tenant": ORG_A,
            "options": { "refresh-interval": "1m", "repos": ["metacraft-labs/GuiAssert"] }
        })
    );
    // The line is a valid protocol 1.2 message.
    let validator = ah_plugin_protocol::schema::validator();
    assert!(
        validator.is_valid(&json!({ "method": line["method"], "params": line["params"] })),
        "plugin/options validates against the shared schema"
    );
    // The host was not restarted, and the file holds the new values for its
    // next spawn.
    assert_eq!(sup.child_pid(), pid, "same child");
    assert_eq!(sup.restart_count(), 0);
    assert_eq!(
        read_json(&file)["options"][ORG_A][PLUGIN]["refresh-interval"],
        "1m"
    );

    // A second reload with no further change sends nothing more.
    let sent = reload_plugin_options(&db, &orgs).await.expect("reload");
    assert!(sent.is_empty(), "nothing changed since: {sent:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(captured(&capture).len(), 1, "no second line");

    // Clearing the values tells the plugin too (an empty object: defaults).
    set_options(&db, ORG_A, PLUGIN, json!({})).await;
    let sent = reload_plugin_options(&db, &orgs).await.expect("reload");
    assert_eq!(sent.len(), 1);
    wait_for("the clearing line", || captured(&capture).len() == 2).await;
    assert_eq!(captured(&capture)[1]["params"]["options"], json!({}));
    assert!(read_json(&file).get("options").is_none(), "no options left");
    assert_eq!(sup.child_pid(), pid, "still the same child");

    sup.shutdown().await;
    // Every line was for org A; org B heard nothing.
    let tenants: BTreeMap<String, usize> =
        captured(&capture).iter().fold(BTreeMap::new(), |mut acc, l| {
            *acc.entry(l["tenant"].as_str().unwrap_or("").to_string()).or_default() += 1;
            acc
        });
    assert_eq!(tenants, BTreeMap::from([(ORG_A.to_string(), 2)]));
}

/// Spawn the mock REST server (single-user, no auth: the caller is the local
/// owner, an administrator) and return its base URL and state.
async fn spawn_mock_server() -> (
    String,
    tokio::task::JoinHandle<()>,
    ah_rest_server::state::AppState,
) {
    use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(resp) = client.get(format!("{base}/api/v1/healthz")).send().await {
            if resp.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mock server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (base, handle, state_for_test)
}

/// `POST /api/v1/config/reload` with no subsystem selected: only the steps
/// every reload runs (the practice resources and, here, the plugin options).
async fn post_config_reload(base: &str) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/config/reload"))
        .json(&json!({ "subsystems": [] }))
        .send()
        .await
        .expect("reload request");
    assert!(
        resp.status().is_success(),
        "reload status: {}",
        resp.status()
    );
}

/// The general configuration reload over HTTP runs `reload_plugin_options`:
/// with `experimental.plugins` off it sends nothing (the step is inert), and
/// with it on a changed `extensions.<plugin>.options` reaches the running
/// host's stdin as one `plugin/options` line for the caller's org.
#[tokio::test]
async fn config_reload_over_http_sends_plugin_options_only_when_plugins_are_on() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("enablement.json");
    let capture = dir.path().join("stdin.ndjson");
    // nextest runs each test in its own process, so these process-global env
    // vars are isolated to this test.
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &file);
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "0");

    let (base, server, state) = spawn_mock_server().await;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let orgs = [org.clone()];
    set_plugin_enabled_in_config(&state.db, &org, PLUGIN, true)
        .await
        .expect("enable");
    set_options(
        &state.db,
        &org,
        PLUGIN,
        json!({ "refresh-interval": "10m" }),
    )
    .await;
    regenerate_host_file_from_config(&state.db, &orgs).await.expect("project");
    assert_eq!(
        read_json(&file)["options"][&org][PLUGIN]["refresh-interval"],
        "10m"
    );

    let sup = Arc::new(stand_in_host(dir.path(), &capture));
    register_host_supervisor(&sup);
    wait_for("the host child", || sup.child_pid().is_some()).await;
    let pid = sup.child_pid();

    // Plugins off: the reload succeeds and leaves the plugin options alone.
    set_options(&state.db, &org, PLUGIN, json!({ "refresh-interval": "2m" })).await;
    post_config_reload(&base).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(captured(&capture).is_empty(), "inert while plugins are off");
    assert_eq!(
        read_json(&file)["options"][&org][PLUGIN]["refresh-interval"],
        "10m",
        "the file is untouched while plugins are off"
    );

    // Plugins on: the same reload sends the change, without a host restart.
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
    post_config_reload(&base).await;
    wait_for("the plugin/options line", || !captured(&capture).is_empty()).await;
    let lines = captured(&capture);
    assert_eq!(lines.len(), 1, "one line: {lines:?}");
    assert_eq!(lines[0]["method"], "plugin/options");
    assert_eq!(lines[0]["tenant"], org.as_str());
    assert_eq!(
        lines[0]["params"],
        json!({ "plugin": PLUGIN, "tenant": org.as_str(), "options": { "refresh-interval": "2m" } })
    );
    assert_eq!(
        read_json(&file)["options"][&org][PLUGIN]["refresh-interval"],
        "2m"
    );
    assert_eq!(sup.child_pid(), pid, "same child");

    // A second reload with nothing changed sends nothing more.
    post_config_reload(&base).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(captured(&capture).len(), 1, "no second line");

    sup.shutdown().await;
    server.abort();
}

/// The operator's path for the promotion monitor's campaign map on a running
/// server, over HTTP only (PMON-M4's field check): enable the plugin for the
/// caller's org (`POST /api/v1/plugin/enable`), write the `json` option
/// `campaigns` as JSON text at org scope (`PUT /api/v1/extensions/defaults`,
/// whose option values are strings; the host parses a `json` option stored as
/// JSON text), then `POST /api/v1/config/reload`: the running host receives one
/// `plugin/options` line carrying that text, and the host file holds it for the
/// next spawn.
#[tokio::test]
async fn campaigns_option_written_over_http_reaches_the_running_host() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("enablement.json");
    let capture = dir.path().join("stdin.ndjson");
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &file);
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");

    let (base, server, _state) = spawn_mock_server().await;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let sup = Arc::new(stand_in_host(dir.path(), &capture));
    register_host_supervisor(&sup);
    wait_for("the host child", || sup.child_pid().is_some()).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/api/v1/plugin/enable"))
        .json(&json!({ "tenant": org, "plugin": PLUGIN }))
        .send()
        .await
        .expect("enable request");
    assert!(
        resp.status().is_success(),
        "enable status: {}",
        resp.status()
    );

    let campaigns = r#"{"promote-gui-assert@promotions":["metacraft-labs/GuiAssert","metacraft-labs/TermAssert"]}"#;
    let resp = client
        .put(format!("{base}/api/v1/extensions/defaults"))
        .json(&json!({
            "scope": "org",
            "add": [{ "name": PLUGIN, "options": { "campaigns": campaigns } }]
        }))
        .send()
        .await
        .expect("options request");
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    assert!(status.is_success(), "options status: {status} {body}");

    // Enabling restarted the stand-in host; only lines after the reload count.
    wait_for("the host child after enable", || sup.child_pid().is_some()).await;
    let before = captured(&capture).len();
    post_config_reload(&base).await;
    wait_for("the plugin/options line", || {
        captured(&capture).iter().skip(before).any(|l| l["method"] == "plugin/options")
    })
    .await;
    let line = captured(&capture)
        .into_iter()
        .skip(before)
        .find(|l| l["method"] == "plugin/options")
        .expect("plugin/options line");
    assert_eq!(line["params"]["plugin"], PLUGIN);
    assert_eq!(line["params"]["tenant"], org.as_str());
    assert_eq!(line["params"]["options"]["campaigns"], campaigns);
    assert_eq!(
        read_json(&file)["options"][&org][PLUGIN]["campaigns"],
        campaigns
    );
    assert!(
        read_json(&file)["tenants"][&org]
            .as_array()
            .is_some_and(|a| a.iter().any(|p| p == PLUGIN)),
        "still enabled: {}",
        read_json(&file)
    );

    sup.shutdown().await;
    server.abort();
}
