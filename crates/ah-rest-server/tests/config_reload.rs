// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX15 verification: the general, admin-gated server-configuration reload
//! (`POST /api/v1/config/reload`) and its `marketplace` subsystem.
//!
//! - `verify_config_reload_marketplace_subsystem_rescans_and_diffs` drives the
//!   general reload over HTTP against a hermetic on-disk registry: publishing a
//!   signed Extra into the registry dir and reloading returns it in `added`;
//!   removing it and reloading returns it in `removed` — and, because an org had
//!   it enabled, the removal transitions the enablement row to the pinned
//!   `extensions.<name>.disabled` state (EX16) without touching the enabling key —
//!   all without a server restart.
//! - `verify_config_reload_requires_admin` proves the admin gate: an
//!   unauthenticated / non-admin caller is refused (and the denial is
//!   audit-logged); only an admin-gated request re-runs the reload.

use std::collections::BTreeSet;
use std::fs::{File, metadata};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_extensions as ah_extras;
use ah_extras::fragment::{self, ExtrasFragment};
use ah_extras::{PublisherIdentity, Registry, load_extra};
use ah_local_db::{
    AuditEventFilter, AuditEventStore, ConfigFragmentsStore, FragmentScope, NewConfigFragment,
    TenantContext,
};
use ah_rest_api_contract::{ConfigReloadRequest, ConfigReloadResponse};
use ah_rest_server::error::ServerError;
use ah_rest_server::handlers::config_reload::config_reload;
use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
use ah_rest_server::state::AppState;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use axum::extract::State;
use axum::{Extension, Json};
use reqwest::Client;
use tokio::{sync::Mutex, task::JoinHandle};
use uuid::Uuid;

/// Serializes tests that select process-global catalog paths. Each holds this
/// lock for its whole body, including environment restoration.
static ENV_LOCK: Mutex<()> = Mutex::const_new(());

/// Keep each test's reload decisions available without flooding routine test
/// output. On failure, print only the unique log path and size.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ah-config-reload-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create config-reload test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write config-reload test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|entry| entry.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

/// Set/restore `AH_EXTRAS_MARKETPLACE` for the duration of one test.
struct MarketplaceEnvGuard {
    previous: Option<std::ffi::OsString>,
}

impl MarketplaceEnvGuard {
    fn set(dir: &Path) -> Self {
        let previous = std::env::var_os("AH_EXTRAS_MARKETPLACE");
        // SAFETY: the ENV_LOCK held by the caller serializes every test that
        // touches this variable, so no other thread reads/writes it concurrently.
        unsafe {
            std::env::set_var("AH_EXTRAS_MARKETPLACE", dir);
        }
        Self { previous }
    }
}

impl Drop for MarketplaceEnvGuard {
    fn drop(&mut self) {
        // SAFETY: see `set`.
        unsafe {
            match &self.previous {
                Some(prev) => std::env::set_var("AH_EXTRAS_MARKETPLACE", prev),
                None => std::env::remove_var("AH_EXTRAS_MARKETPLACE"),
            }
        }
    }
}

/// A plain (non-privileged) Extra fixture.
fn write_plain_extra(dir: &Path, name: &str, version: &str) {
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"{version}\"\ndescription = \"a plain review helper\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("skills/{name}.md")), "# skill\n").unwrap();
}

/// Publish a plain Extra `name@version` into the registry at `market`.
fn publish_extra(market: &Path, publisher: &PublisherIdentity, name: &str, version: &str) {
    let registry = Registry::new(market);
    let src = market.parent().unwrap().join(format!("{name}-{version}-src"));
    write_plain_extra(&src, name, version);
    registry.publish(&load_extra(&src).unwrap(), &src, publisher).unwrap();
}

/// Spawn the mock REST server, returning its base URL, the join handle, and a
/// clone of its `AppState` (so a test can reach the shared DB pool + catalog
/// state directly).
async fn spawn_mock_server() -> (String, JoinHandle<()>, AppState) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        enable_cors: true,
        ..Default::default()
    };

    spawn_server_with_config(config).await
}

async fn spawn_server_with_config(config: ServerConfig) -> (String, JoinHandle<()>, AppState) {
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

/// An organization administrator must not use the host's catalog reload to
/// enumerate the operator's private upstream servers. Exercise the actual HTTP
/// handler and JWT middleware with distinct organization and platform principals.
#[tokio::test]
async fn servers_reload_rejects_tenant_admins_before_reading_host_catalog() {
    let _lock = ENV_LOCK.lock().await;
    let mut log = TestLog::new("servers-host-authorization");
    let tmp = tempfile::tempdir().expect("catalog fixture");
    let path = tmp.path().join("operator-config.toml");
    let contents = r#"
[servers.private-operator-cluster]
url = "https://private-operator-cluster.example"
auth_mode = "api_key"
api_key = "fixture-operator-secret"
"#;
    std::fs::write(&path, contents).expect("write host catalog");

    struct ServersEnvGuard(Option<std::ffi::OsString>);
    impl Drop for ServersEnvGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(previous) => std::env::set_var("AH_SERVERS_CONFIG", previous),
                None => std::env::remove_var("AH_SERVERS_CONFIG"),
            }
        }
    }
    let _env = ServersEnvGuard(std::env::var_os("AH_SERVERS_CONFIG"));
    // Serialized for the full test, including restoration, by ENV_LOCK.
    std::env::set_var("AH_SERVERS_CONFIG", &path);

    const JWT_SECRET: &str = "config-reload-local-test-signing-secret";
    let (base, handle, state) = spawn_server_with_config(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind address"),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..Default::default()
    })
    .await;
    let client = Client::new();
    let token = |subject: &str, org: &str, role: &str| {
        jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &serde_json::json!({
                "sub": subject,
                "org_id": org,
                "roles": [role],
                "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
            }),
            &jsonwebtoken::EncodingKey::from_secret(JWT_SECRET.as_bytes()),
        )
        .expect("sign fixture JWT")
    };
    let attacker_org = "123e4567-e89b-12d3-a456-426614174000";
    let operator_org = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
    let request = serde_json::json!({ "subsystems": ["servers"] });

    for (role, subsystems) in [
        ("owner", vec!["servers"]),
        ("admin", vec!["servers"]),
        ("operator", vec!["servers"]),
        // Authorization must also precede any earlier subsystem in a batch.
        ("admin", vec!["marketplace", "servers"]),
    ] {
        let response = client
            .post(format!("{base}/api/v1/config/reload"))
            .bearer_auth(token("tenant-administrator", attacker_org, role))
            .json(&serde_json::json!({ "subsystems": subsystems }))
            .send()
            .await
            .expect("tenant catalog reload request");
        let status = response.status();
        let body = response.text().await.expect("denial response");
        log.record(format!("tenant role={role} status={status} body={body}"));
        assert_eq!(status, reqwest::StatusCode::FORBIDDEN);
        for private in [
            "private-operator-cluster",
            "fixture-operator-secret",
            path.to_str().expect("fixture path"),
        ] {
            assert!(
                !body.contains(private),
                "host catalog leaked to tenant: {body}"
            );
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
        assert!(
            state.marketplace_catalog.snapshot_for(attacker_org).is_none(),
            "a refused batch must not reload any subsystem"
        );
    }

    // Control: the host-level principal can still reload and inspect its own
    // catalog; no API keys should be included even in this authorized response.
    let response = client
        .post(format!("{base}/api/v1/config/reload"))
        .bearer_auth(token(
            "platform-administrator",
            operator_org,
            "platform_admin",
        ))
        .json(&request)
        .send()
        .await
        .expect("operator catalog reload request");
    let status = response.status();
    let body = response.text().await.expect("authorized response");
    log.record(format!("platform status={status} body={body}"));
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(body.contains("private-operator-cluster"));
    assert!(!body.contains("fixture-operator-secret"));

    // Refusal must happen before parsing too: malformed host config must not
    // change a tenant's denial into a diagnostic containing private contents.
    std::fs::write(&path, "api_key = \"fixture-operator-secret\"\n[broken").unwrap();
    let response = client
        .post(format!("{base}/api/v1/config/reload"))
        .bearer_auth(token("tenant-administrator", attacker_org, "owner"))
        .json(&request)
        .send()
        .await
        .expect("tenant reload with malformed host config");
    let status = response.status();
    let body = response.text().await.unwrap();
    log.record(format!(
        "malformed host catalog status={status} body={body}"
    ));
    assert_eq!(status, reqwest::StatusCode::FORBIDDEN);
    assert!(!body.contains("fixture-operator-secret"));
    assert!(!body.contains(path.to_str().unwrap()));
    handle.abort();

    // The workstation's authenticated single-user owner retains this operation.
    std::fs::write(&path, contents).unwrap();
    let (base, handle, _) = spawn_server_with_config(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        api_key: Some("fixture-local-owner".to_string()),
        ..Default::default()
    })
    .await;
    let response = client
        .post(format!("{base}/api/v1/config/reload"))
        .header("Authorization", "ApiKey fixture-local-owner")
        .json(&request)
        .send()
        .await
        .expect("local owner reload");
    let status = response.status();
    let body = response.text().await.unwrap();
    log.record(format!("local owner status={status} body={body}"));
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(body.contains("private-operator-cluster"));
    assert!(!body.contains("fixture-operator-secret"));
    handle.abort();
}

/// Removing the last authorized key must revoke access, not turn every caller
/// into an unauthenticated single-user owner. The absent map remains the explicit
/// no-auth configuration; an explicitly empty map still enables the auth gate.
#[tokio::test]
async fn empty_api_key_catalog_keeps_protected_resources_private() {
    let mut log = TestLog::new("empty-api-key-catalog");
    let client = Client::new();
    const OWNER_KEY: &str = "fixture-owner-api-key";
    const TASK_ID: &str = "operator-private-task";
    const PROMPT: &str = "private operator deployment instructions";

    for revoked in [false, true] {
        let keys = if revoked {
            std::collections::HashMap::new()
        } else {
            std::collections::HashMap::from([(OWNER_KEY.to_string(), "operator".to_string())])
        };
        let (base, handle, state) = spawn_server_with_config(ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("test bind address"),
            api_keys: Some(keys),
            ..Default::default()
        })
        .await;
        let tenant = TenantContext::default();
        ah_local_db::TaskStore::for_database(state.db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(TASK_ID.to_string())),
                prompt: PROMPT.to_string(),
                workspace_path: None,
                created_by_user_id: Some("operator".to_string()),
            })
            .await
            .expect("seed protected task");

        for key in [None, Some("fixture-attacker-key"), Some(OWNER_KEY)] {
            let mut request = client.get(format!("{base}/api/v1/tasks"));
            if let Some(key) = key {
                request = request.header("Authorization", format!("ApiKey {key}"));
            }
            let response = request.send().await.expect("task list request");
            let status = response.status();
            let body = response.text().await.expect("task list response");
            let authorized = !revoked && key == Some(OWNER_KEY);
            log.record(format!(
                "revoked={revoked} authorized={authorized} status={status} body={body}"
            ));
            if authorized {
                assert_eq!(status, reqwest::StatusCode::OK);
                assert!(body.contains(TASK_ID), "owner must see its task: {body}");
                assert!(body.contains(PROMPT));
            } else {
                assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED);
                assert!(!body.contains(TASK_ID), "task identifier leaked: {body}");
                assert!(!body.contains(PROMPT), "task content leaked: {body}");
            }
        }
        handle.abort();
    }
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

/// POST `/api/v1/config/reload` with the given optional subsystem, returning the
/// decoded per-subsystem effects.
async fn reload(base_url: &str, subsystem: Option<&str>) -> ConfigReloadResponse {
    let client = Client::new();
    let body = ConfigReloadRequest {
        subsystems: subsystem.map(|s| vec![s.to_string()]),
    };
    let resp = client
        .post(format!("{}/api/v1/config/reload", base_url))
        .json(&body)
        .send()
        .await
        .expect("reload request");
    assert!(
        resp.status().is_success(),
        "reload status: {}",
        resp.status()
    );
    resp.json().await.expect("reload json")
}

/// Extract the `marketplace` subsystem effect from a reload response.
fn marketplace_effect(
    resp: &ConfigReloadResponse,
) -> &ah_rest_api_contract::ConfigReloadSubsystemEffect {
    resp.subsystems
        .get("marketplace")
        .expect("marketplace subsystem effect present")
}

/// The catalog entry names of a subsystem effect, in order.
fn catalog_names(effect: &ah_rest_api_contract::ConfigReloadSubsystemEffect) -> Vec<String> {
    effect.catalog.iter().map(|e| e.name.clone()).collect()
}

/// The `added` / `removed` diff entry names of a subsystem effect.
fn diff_names(entries: &[ah_rest_api_contract::ConfigReloadDiffEntry]) -> Vec<String> {
    entries.iter().map(|e| e.name.clone()).collect()
}

/// Publishing a signed Extra into the registry dir and reloading returns it in
/// `added`; removing it and reloading returns it in `removed`, and (because an
/// org had it enabled) transitions it to the pinned disabled state — all live,
/// no restart.
#[tokio::test]
async fn verify_config_reload_marketplace_subsystem_rescans_and_diffs() {
    let _lock = ENV_LOCK.lock().await;
    let mut log = TestLog::new("marketplace-rescan-and-diff");
    let tmp = tempfile::tempdir().unwrap();
    let market = tmp.path().join("market");
    let publisher = PublisherIdentity::generate("metacraft");
    log.record(format!("marketplace={}", market.display()));

    // Baseline: a single published Extra so the registry is non-empty.
    publish_extra(&market, &publisher, "spec-review", "1.0.0");
    let _env = MarketplaceEnvGuard::set(&market);

    let (base_url, _handle, state) = spawn_mock_server().await;

    // Reload #1 establishes the baseline snapshot: spec-review is `added`.
    let r1 = reload(&base_url, None).await;
    let m1 = marketplace_effect(&r1);
    log.record(format!("baseline={m1:?}"));
    assert_eq!(
        m1.registry.as_deref(),
        Some(market.display().to_string().as_str())
    );
    assert_eq!(catalog_names(m1), vec!["spec-review".to_string()]);
    assert_eq!(diff_names(&m1.diff.added), vec!["spec-review".to_string()]);
    assert!(m1.diff.removed.is_empty());
    // The catalog carries the published version + title from the manifest.
    assert_eq!(m1.catalog[0].version, "1.0.0");
    assert_eq!(
        m1.catalog[0].title.as_deref(),
        Some("a plain review helper")
    );

    // Publish a new Extra into the registry dir and reload (--subsystem
    // marketplace): it appears live in `added` with no restart.
    publish_extra(&market, &publisher, "figma-wireframing", "1.0.0");
    let r2 = reload(&base_url, Some("marketplace")).await;
    let m2 = marketplace_effect(&r2);
    log.record(format!("after_publish={m2:?}"));
    assert_eq!(
        diff_names(&m2.diff.added),
        vec!["figma-wireframing".to_string()]
    );
    assert!(m2.diff.removed.is_empty());
    assert_eq!(
        catalog_names(m2),
        vec!["figma-wireframing".to_string(), "spec-review".to_string()]
    );

    // An org has figma-wireframing enabled in its `extensions` fragment (EX11).
    let org_id = TenantContext::default().org_id().as_str().to_string();
    let store = ConfigFragmentsStore::new(state.db.pool());
    let mut frag = ExtrasFragment::new();
    frag.set_enabled("figma-wireframing", true);
    let (document, enforced) = frag.into_parts();
    store
        .upsert_fragment(
            &org_id,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: fragment::FRAGMENT_NAME.to_string(),
                document,
                enforced,
                updated_by: None,
            },
        )
        .await
        .unwrap();

    // Remove (unpublish) the Extra from the registry dir and reload: it appears
    // in `removed`, and the removal drives the EX16 disabled transition.
    std::fs::remove_dir_all(market.join("figma-wireframing")).unwrap();
    let r3 = reload(&base_url, None).await;
    let m3 = marketplace_effect(&r3);
    log.record(format!("after_remove={m3:?}"));
    assert_eq!(
        diff_names(&m3.diff.removed),
        vec!["figma-wireframing".to_string()]
    );
    assert_eq!(m3.diff.removed[0].version, "1.0.0");
    assert!(m3.diff.added.is_empty());
    assert_eq!(catalog_names(m3), vec!["spec-review".to_string()]);
    assert_eq!(
        m3.disabled.len(),
        1,
        "removed offered Extra transitions to disabled"
    );
    assert_eq!(m3.disabled[0].name, "figma-wireframing");
    assert_eq!(
        m3.disabled[0].reason.as_deref(),
        Some("removed-from-catalog")
    );

    // The fragment now pins `extensions.figma-wireframing.disabled = true` while the
    // enabling key survives untouched (the pinned disabled marker shadows it).
    let fragment_row = store
        .get_fragment(&org_id, FragmentScope::Org, "", fragment::FRAGMENT_NAME)
        .await
        .unwrap()
        .expect("extras fragment present after transition");
    assert_eq!(
        fragment_row.document["extensions"]["figma-wireframing"]["disabled"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        fragment_row.document["extensions"]["figma-wireframing"]["enabled"],
        serde_json::Value::Bool(true),
        "enablement key is retained; the pinned disabled marker shadows it"
    );
    assert!(
        fragment_row.enforced.contains(&fragment::disabled_key("figma-wireframing")),
        "disabled key is pinned (enforced): {:?}",
        fragment_row.enforced
    );

    // The effective enabled set now excludes the disabled Extra (the fail-safe).
    let effective = fragment::effective_enabled_set(&fragment_row.document);
    log.record(format!(
        "fragment={} enforced={:?} effective={effective:?}",
        fragment_row.document, fragment_row.enforced
    ));
    assert!(!effective.contains("figma-wireframing"));
}

/// The admin gate: a non-admin / unauthenticated caller is refused (and
/// audit-logged); only an admin-gated request re-runs the reload.
#[tokio::test]
async fn verify_config_reload_requires_admin() {
    let _lock = ENV_LOCK.lock().await;
    let mut log = TestLog::new("admin-gate");
    let tmp = tempfile::tempdir().unwrap();
    let market = tmp.path().join("market");
    let publisher = PublisherIdentity::generate("metacraft");
    log.record(format!("marketplace={}", market.display()));
    publish_extra(&market, &publisher, "spec-review", "1.0.0");
    let _env = MarketplaceEnvGuard::set(&market);

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    let tenant = TenantContext::default();

    // A non-admin (viewer) caller is refused with 403.
    let viewer = AuthenticatedTenantPrincipal {
        user_id: Some("viewer-user".to_string()),
        role: Some("viewer".to_string()),
    };
    let denied = config_reload(
        Extension(tenant.clone()),
        Extension(viewer),
        State(state.clone()),
        Json(ConfigReloadRequest::default()),
    )
    .await;
    log.record(format!("viewer_denied={denied:?}"));
    assert!(
        matches!(denied, Err(ServerError::Forbidden(_))),
        "non-admin caller must be refused, got: {:?}",
        denied.map(|_| "ok")
    );

    // An unauthenticated caller (no role) is likewise refused.
    let anonymous = AuthenticatedTenantPrincipal {
        user_id: None,
        role: None,
    };
    let denied_anon = config_reload(
        Extension(tenant.clone()),
        Extension(anonymous),
        State(state.clone()),
        Json(ConfigReloadRequest::default()),
    )
    .await;
    log.record(format!("anonymous_denied={denied_anon:?}"));
    assert!(
        matches!(denied_anon, Err(ServerError::Forbidden(_))),
        "unauthenticated caller must be refused"
    );

    // The refusals are audit-logged as authz failures against the endpoint.
    let audit = AuditEventStore::new(state.db.pool(), &tenant);
    let denials = audit
        .list(&AuditEventFilter {
            path_prefix: Some("/api/v1/config/reload".to_string()),
            denied_only: true,
            ..Default::default()
        })
        .await
        .unwrap();
    log.record(format!("audit_denials={denials:?}"));
    assert!(
        denials.len() >= 2,
        "both refusals are audit-logged, found {}",
        denials.len()
    );

    // An admin-gated (owner) request re-runs the reload and returns the
    // marketplace subsystem's re-scanned catalog.
    let admin = AuthenticatedTenantPrincipal {
        user_id: Some("owner-user".to_string()),
        role: Some("owner".to_string()),
    };
    let allowed = config_reload(
        Extension(tenant.clone()),
        Extension(admin),
        State(state.clone()),
        Json(ConfigReloadRequest {
            subsystems: Some(vec!["marketplace".to_string()]),
        }),
    )
    .await
    .expect("admin reload succeeds");
    let effect = allowed.0.subsystems.get("marketplace").expect("marketplace effect present");
    let catalog: BTreeSet<String> = effect.catalog.iter().map(|e| e.name.clone()).collect();
    log.record(format!("admin_catalog={catalog:?}"));
    assert!(
        catalog.contains("spec-review"),
        "admin reload re-scans the registry: {:?}",
        catalog
    );
}
