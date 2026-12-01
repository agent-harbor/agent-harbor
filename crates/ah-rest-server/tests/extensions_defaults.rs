// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX17 verification: the per-scope Extensions-defaults editor surface
//! (`GET/PUT /api/v1/extensions/defaults`), backed by the EX11 `extras` config
//! fragment.
//!
//! - `verify_extensions_defaults_get_reads_fragment` seeds `extensions.<name>.enabled` /
//!   `.options` (and an EX16 disabled marker) in the org `extensions` fragment, then
//!   `GET /extras/defaults?scope=org` returns the enabled set (with options + the
//!   disabled state) plus the effective union in the expected shape.
//! - `verify_extensions_defaults_put_writes_fragment` `PUT`s an enable + option at
//!   the org scope, proving the read-modify-write persists to the fragment
//!   (unrelated keys preserved), the subsequent `GET` reflects it, and a
//!   pinned-disabled Extension (EX16) is NOT re-enabled by a higher-scope enable.
//! - `verify_extensions_defaults_workspace_scope_refuses_legacy_and_unknown_keys`
//!   (WA1): the workspace scope is keyed by the `ws_<ULID>` identity, so a
//!   legacy integer key is `400` and an unknown identity `404`.

use std::collections::BTreeMap;
use std::time::Duration;

use ah_extensions::fragment::{self, ExtensionsFragment};
use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment, TenantContext};
use ah_rest_api_contract::{
    ExtensionDefaultsResponse, ExtensionEnablementState, ExtensionOptionsScope,
    ExtensionsWithEntry, SetExtensionDefaultsRequest,
};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;
use tokio::task::JoinHandle;

/// Spawn the mock REST server, returning its base URL, the join handle, and a
/// clone of its `AppState` (so a test can reach the shared DB pool directly).
async fn spawn_mock_server() -> (String, JoinHandle<()>, AppState) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let state_for_test = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });
    wait_for_health(&bind).await;
    (bind, handle, state_for_test)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Upsert a `(scope, scope_key)` `extensions` fragment from an [`ExtensionsFragment`]
/// builder.
async fn seed_fragment(
    state: &AppState,
    org_id: &str,
    scope: FragmentScope,
    scope_key: &str,
    frag: ExtensionsFragment,
) {
    let store = ConfigFragmentsStore::new(state.db.pool());
    let (document, enforced) = frag.into_parts();
    store
        .upsert_fragment(
            org_id,
            &NewConfigFragment {
                scope,
                scope_key: scope_key.to_string(),
                fragment_name: fragment::FRAGMENT_NAME.to_string(),
                document,
                enforced,
                updated_by: None,
            },
        )
        .await
        .expect("seed extras fragment");
}

/// GET `/api/v1/extensions/defaults` for a scope, returning the decoded response.
async fn get_defaults(base_url: &str, query: &str) -> ExtensionDefaultsResponse {
    let client = Client::new();
    let resp = client
        .get(format!("{}/api/v1/extensions/defaults?{}", base_url, query))
        .send()
        .await
        .expect("get defaults request");
    assert!(resp.status().is_success(), "GET status: {}", resp.status());
    resp.json().await.expect("get defaults json")
}

/// PUT `/api/v1/extensions/defaults`, returning the decoded updated response.
async fn put_defaults(
    base_url: &str,
    body: &SetExtensionDefaultsRequest,
) -> ExtensionDefaultsResponse {
    let client = Client::new();
    let resp = client
        .put(format!("{}/api/v1/extensions/defaults", base_url))
        .json(body)
        .send()
        .await
        .expect("put defaults request");
    assert!(resp.status().is_success(), "PUT status: {}", resp.status());
    resp.json().await.expect("put defaults json")
}

/// Find one enablement entry by name.
fn entry<'a>(
    entries: &'a [ah_rest_api_contract::ExtensionEnablementEntry],
    name: &str,
) -> Option<&'a ah_rest_api_contract::ExtensionEnablementEntry> {
    entries.iter().find(|e| e.name == name)
}

/// Seeding `extensions.<name>.enabled` / `.options` (and an EX16 disabled marker) and
/// `GET /extras/defaults?scope=org` returns them in the expected shape.
#[tokio::test]
async fn verify_extensions_defaults_get_reads_fragment() {
    let (base_url, _handle, state) = spawn_mock_server().await;
    let org_id = TenantContext::default().org_id().as_str().to_string();

    // Seed the org fragment: one enabled Extension with an option, plus an EX16
    // admin-disabled Extension (which must still surface as a disabled entry).
    let mut frag = ExtensionsFragment::new();
    frag.set_enabled("repo-stats", true)
        .set_option("repo-stats", "window", "90d")
        .set_enabled("legacy", true)
        .set_disabled("legacy", true)
        .set_disabled_reason("legacy", "removed-from-catalog");
    seed_fragment(&state, &org_id, FragmentScope::Org, "", frag).await;

    let resp = get_defaults(&base_url, "scope=org").await;
    assert_eq!(resp.scope, ExtensionOptionsScope::Org);

    // The enabled set carries repo-stats (enabled, with its option) and legacy
    // (disabled, with its remediation reason).
    let stats = entry(&resp.enabled, "repo-stats").expect("repo-stats in enabled set");
    assert_eq!(stats.state, ExtensionEnablementState::Enabled);
    assert_eq!(
        stats.options.as_ref().and_then(|o| o.get("window")).map(String::as_str),
        Some("90d")
    );
    let legacy = entry(&resp.enabled, "legacy").expect("legacy surfaced as disabled entry");
    assert_eq!(legacy.state, ExtensionEnablementState::Disabled);
    assert_eq!(
        legacy.disabled_reason.as_deref(),
        Some("removed-from-catalog")
    );

    // The effective union includes repo-stats (enabled); legacy is shadowed as
    // disabled (the EX16 fail-safe).
    let effective = resp.effective.as_ref().expect("effective union present");
    assert_eq!(
        entry(effective, "repo-stats").map(|e| e.state),
        Some(ExtensionEnablementState::Enabled)
    );
    assert_eq!(
        entry(effective, "legacy").map(|e| e.state),
        Some(ExtensionEnablementState::Disabled)
    );
}

/// `PUT` enabling an Extension + setting an option persists (RMW; unrelated keys
/// preserved) and the subsequent `GET` reflects it; a pinned-disabled Extension
/// (EX16) is not re-enabled by a higher-scope write.
#[tokio::test]
async fn verify_extensions_defaults_put_writes_fragment() {
    let (base_url, _handle, state) = spawn_mock_server().await;
    let org_id = TenantContext::default().org_id().as_str().to_string();

    // Seed the org fragment with an unrelated enabled Extension (must survive the RMW)
    // and a pinned-disabled Extension (EX16 fail-safe: a higher-scope enable must not
    // resurrect it).
    let mut frag = ExtensionsFragment::new();
    frag.set_enabled("keep-me", true)
        .set_enabled("blocked", true)
        .set_disabled("blocked", true)
        .set_disabled_reason("blocked", "admin-removed")
        .pin_disabled("blocked");
    seed_fragment(&state, &org_id, FragmentScope::Org, "", frag).await;

    // PUT: enable a new Extension at the org scope, carrying a per-scope option.
    let mut options = BTreeMap::new();
    options.insert("api-base".to_string(), "https://figma.example".to_string());
    let put_resp = put_defaults(
        &base_url,
        &SetExtensionDefaultsRequest {
            scope: ExtensionOptionsScope::Org,
            workspace_id: None,
            repo_id: None,
            add: vec![ExtensionsWithEntry {
                name: "figma-wireframing".to_string(),
                version: None,
                options: Some(options),
            }],
            remove: Vec::new(),
        },
    )
    .await;

    // The returned view reflects the write: figma-wireframing enabled with its
    // option, and keep-me still present (RMW preserved the unrelated key).
    let figma = entry(&put_resp.enabled, "figma-wireframing").expect("figma enabled after PUT");
    assert_eq!(figma.state, ExtensionEnablementState::Enabled);
    assert_eq!(
        figma.options.as_ref().and_then(|o| o.get("api-base")).map(String::as_str),
        Some("https://figma.example")
    );
    assert!(
        entry(&put_resp.enabled, "keep-me").is_some(),
        "unrelated key preserved through RMW"
    );

    // Re-read the fragment directly: the write is durable, unrelated keys and the
    // EX16 disabled pin survive.
    let store = ConfigFragmentsStore::new(state.db.pool());
    let row = store
        .get_fragment(&org_id, FragmentScope::Org, "", fragment::FRAGMENT_NAME)
        .await
        .unwrap()
        .expect("org extras fragment present");
    assert_eq!(
        row.document["extensions"]["figma-wireframing"]["enabled"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        row.document["extensions"]["figma-wireframing"]["options"]["api-base"],
        serde_json::Value::String("https://figma.example".to_string())
    );
    assert_eq!(
        row.document["extensions"]["keep-me"]["enabled"],
        serde_json::Value::Bool(true),
        "unrelated key preserved in the fragment"
    );
    assert!(
        row.enforced.contains(&fragment::disabled_key("blocked")),
        "EX16 disabled pin preserved through the RMW: {:?}",
        row.enforced
    );

    // A subsequent GET reflects the enable.
    let get_resp = get_defaults(&base_url, "scope=org").await;
    assert_eq!(
        entry(&get_resp.enabled, "figma-wireframing").map(|e| e.state),
        Some(ExtensionEnablementState::Enabled)
    );

    // A higher-scope (workspace) enable of the pinned-disabled Extension does NOT
    // re-enable it: the org pin binds, so the effective union keeps it disabled.
    // The workspace scope is keyed by a catalog workspace's identity.
    let workspace: ah_rest_api_contract::Workspace = Client::new()
        .post(format!("{base_url}/api/v1/workspaces"))
        .json(&ah_rest_api_contract::CreateWorkspaceRequest {
            name: "extras-defaults".to_string(),
        })
        .send()
        .await
        .expect("create workspace request")
        .json()
        .await
        .expect("created workspace json");
    put_defaults(
        &base_url,
        &SetExtensionDefaultsRequest {
            scope: ExtensionOptionsScope::Workspace,
            workspace_id: Some(workspace.id.clone()),
            repo_id: None,
            add: vec![ExtensionsWithEntry {
                name: "blocked".to_string(),
                version: None,
                options: None,
            }],
            remove: Vec::new(),
        },
    )
    .await;

    let ws_resp = get_defaults(
        &base_url,
        &format!("scope=workspace&workspaceId={}", workspace.id),
    )
    .await;
    assert_eq!(ws_resp.scope, ExtensionOptionsScope::Workspace);
    assert_eq!(ws_resp.workspace_id, Some(workspace.id.clone()));
    let effective = ws_resp.effective.as_ref().expect("effective union present");
    assert_eq!(
        entry(effective, "blocked").map(|e| e.state),
        Some(ExtensionEnablementState::Disabled),
        "pinned-disabled Extension is not re-enabled by a higher-scope write"
    );
}

/// WA1: the workspace scope is keyed by the workspace's `ws_<ULID>` catalog
/// identity. A legacy integer `workspaceId` (what clients sent before WA1) is
/// refused with `400`, on read and on write, and a well-formed identity the
/// catalog does not have is `404`; neither writes a fragment.
///
/// Vacuity guard: the same request with a catalog workspace's identity
/// succeeds, so the refusals come from the key, not from the request shape.
#[tokio::test]
async fn verify_extensions_defaults_workspace_scope_refuses_legacy_and_unknown_keys() {
    let (base_url, _handle, state) = spawn_mock_server().await;
    let org_id = TenantContext::default().org_id().as_str().to_string();
    let client = Client::new();
    let put = |workspace_id: &str| SetExtensionDefaultsRequest {
        scope: ExtensionOptionsScope::Workspace,
        workspace_id: Some(workspace_id.to_string()),
        repo_id: None,
        add: vec![ExtensionsWithEntry {
            name: "probe".to_string(),
            version: None,
            options: None,
        }],
        remove: Vec::new(),
    };
    let unknown = "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6";
    let mut statuses = Vec::new();
    for key in ["42", unknown] {
        let read = client
            .get(format!(
                "{base_url}/api/v1/extensions/defaults?scope=workspace&workspaceId={key}"
            ))
            .send()
            .await
            .expect("get defaults request");
        let write = client
            .put(format!("{base_url}/api/v1/extensions/defaults"))
            .json(&put(key))
            .send()
            .await
            .expect("put defaults request");
        statuses.push((key, read.status().as_u16(), write.status().as_u16()));
    }
    assert_eq!(statuses, vec![("42", 400, 400), (unknown, 404, 404)]);
    let stored = ConfigFragmentsStore::new(state.db.pool())
        .list_fragments(&org_id, FragmentScope::Workspace, "42")
        .await
        .expect("list legacy-keyed fragments")
        .len()
        + ConfigFragmentsStore::new(state.db.pool())
            .list_fragments(&org_id, FragmentScope::Workspace, unknown)
            .await
            .expect("list unknown-keyed fragments")
            .len();
    assert_eq!(stored, 0, "a refused key writes nothing");

    // Vacuity guard: a catalog workspace's identity is accepted.
    let workspace: ah_rest_api_contract::Workspace = client
        .post(format!("{base_url}/api/v1/workspaces"))
        .json(&ah_rest_api_contract::CreateWorkspaceRequest {
            name: "extras-defaults-keys".to_string(),
        })
        .send()
        .await
        .expect("create workspace request")
        .json()
        .await
        .expect("created workspace json");
    let accepted = put_defaults(&base_url, &put(&workspace.id)).await;
    assert_eq!(accepted.workspace_id, Some(workspace.id));
}
