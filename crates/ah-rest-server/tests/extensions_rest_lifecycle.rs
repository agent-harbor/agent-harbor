// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTP-level regression coverage for the complete Extensions management surface.
//!
//! The handlers intentionally share their implementation with the CLI, but the
//! route wiring and JSON contracts still need an end-to-end REST test. This
//! scenario drives every Extensions route against a hermetic `AH_HOME`, workspace,
//! and Marketplace registry.

use std::env;
use std::fs::{File, metadata};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_rest_api_contract::{
    ExtensionInfo, ExtensionInstallPlanResponse, ExtensionInstallResponse, ExtensionsListResponse,
    ExtensionsMutationResponse, MarketplaceBrowseResponse, PublishExtensionResponse,
};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::task::JoinHandle;

#[path = "../../ah-extensions/tests/support/active_proxy_fixture.rs"]
mod active_proxy_fixture;

/// Keep the complete request/response transcript out of routine test output,
/// while retaining it for diagnosis when an assertion fails.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos();
        let root = env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("test-logs/extras-http");
        std::fs::create_dir_all(&root).expect("persistent Extensions HTTP log directory");
        let path = root.join(format!(
            "ah-rest-extras-{name}-{}-{nonce}.log",
            std::process::id()
        ));
        let file = File::create(&path).expect("create Extensions REST test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write Extensions REST test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|entry| entry.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

/// Restore process-global state even when an assertion unwinds. This
/// integration-test binary contains one test, so its environment cannot race
/// another test in the same process.
struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = env::var(key).ok();
        // SAFETY: this integration-test binary contains exactly one test, so no
        // other thread reads or mutates this environment variable concurrently.
        unsafe {
            env::set_var(key, value);
        }
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: see `EnvGuard::set`; restoration happens in the same single
        // test before the process exits.
        unsafe {
            if let Some(previous) = &self.previous {
                env::set_var(self.key, previous);
            } else {
                env::remove_var(self.key);
            }
        }
    }
}

struct CurrentDirGuard {
    previous: PathBuf,
}

impl CurrentDirGuard {
    fn set(path: &Path) -> Self {
        let previous = env::current_dir().expect("read current directory");
        env::set_current_dir(path).expect("enter isolated Extensions workspace");
        Self { previous }
    }
}

impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        let _ = env::set_current_dir(&self.previous);
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_mock_server() -> RunningServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind address"),
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock dependencies");
    let server = Server::with_state(config, deps.into_state()).await.expect("mock server");
    let bound = server.bind().await.expect("bind mock server");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve Extensions REST test");
    });

    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if client
            .get(&healthz)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() <= deadline,
            "mock server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    RunningServer { base_url, handle }
}

fn write_extra_source(root: &Path, name: &str) {
    std::fs::create_dir_all(root.join("skills")).expect("create Extension skill directory");
    std::fs::write(
        root.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"REST lifecycle fixture\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ),
    )
    .expect("write Extension manifest");
    std::fs::write(root.join(format!("skills/{name}.md")), "# REST fixture\n")
        .expect("write Extension skill");
}

async fn send_json<T: DeserializeOwned>(
    log: &mut TestLog,
    request: RequestBuilder,
    expected_status: StatusCode,
) -> T {
    let request = request.build().expect("build HTTP request");
    log.record(format!("{} {}", request.method(), request.url()));
    let response = Client::new().execute(request).await.expect("send HTTP request");
    let status = response.status();
    let body = response.text().await.expect("read HTTP response body");
    log.record(format!("status={status}\n{body}"));
    assert_eq!(status, expected_status, "unexpected response body: {body}");
    serde_json::from_str(&body)
        .unwrap_or_else(|error| panic!("decode response body as JSON: {error}; body: {body}"))
}

/// Exercise every implemented Extensions and Extensions-Marketplace HTTP route with
/// real filesystem side effects and signed-registry verification.
#[tokio::test]
async fn extensions_rest_lifecycle_covers_management_and_marketplace_routes() {
    let mut log = TestLog::new("lifecycle");
    let temp = tempfile::tempdir().expect("create Extensions REST scratch directory");
    let ah_home = temp.path().join("ah-home");
    let workspace = temp.path().join("workspace");
    let source = temp.path().join("source");
    let registry = temp.path().join("registry");
    std::fs::create_dir_all(&ah_home).expect("create isolated AH_HOME");
    std::fs::create_dir_all(&workspace).expect("create isolated workspace");
    write_extra_source(&source, "rest-fixture");
    let active_manifest =
        active_proxy_fixture::append_parts(&source).expect("mixed Active Proxy source");

    let _home_guard = EnvGuard::set("AH_HOME", &ah_home);
    let _cwd_guard = CurrentDirGuard::set(&workspace);
    let server = spawn_mock_server().await;
    let client = Client::new();
    let api = |path: &str| format!("{}/api/v1{path}", server.base_url);

    let openapi: serde_json::Value =
        send_json(&mut log, client.get(api("/openapi.json")), StatusCode::OK).await;
    let schemas = &openapi["components"]["schemas"];
    assert_eq!(
        schemas["ActiveProxyManifest"]["properties"]["limits"]["$ref"],
        "#/components/schemas/ActiveProxyResourceLimits"
    );
    assert!(schemas["ActiveProxyResourceLimits"]["properties"]["deadline_ms"].is_object());
    assert!(schemas["ActiveProxyResourceLimits"]["properties"].get("cpu").is_none());

    let published: PublishExtensionResponse = send_json(
        &mut log,
        client.post(api("/extensions/publish")).json(&json!({
            "path": source,
            "requester": "rest-test",
            "marketplace": registry,
        })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(published.target, "outward");
    assert!(
        Path::new(&published.artifact_dir).join("extra.toml").is_file(),
        "publish response must identify the written artifact"
    );

    let catalog: MarketplaceBrowseResponse = send_json(
        &mut log,
        client
            .get(api("/marketplace/extensions"))
            .query(&[("registry", registry.to_string_lossy().as_ref())]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(catalog.extensions.len(), 1);
    assert_eq!(catalog.extensions[0].name, "rest-fixture");
    assert!(catalog.extensions[0].privileged && catalog.extensions[0].affects_sessions);
    assert_eq!(catalog.extensions[0].ui_plugins, ["ui-panel"]);
    // The old browse path answers the same for the deployed website, the one
    // client the alias is kept for.
    let aliased: MarketplaceBrowseResponse = send_json(
        &mut log,
        client
            .get(api("/marketplace/extras"))
            .query(&[("registry", registry.to_string_lossy().as_ref())]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(aliased, catalog);
    // The deployed website reads the catalog under its old field name, so the
    // server sends it under both until that website is redeployed
    // (REST-Service/API.md § Marketplace).
    assert_eq!(
        catalog.extras, catalog.extensions,
        "the old field mirrors the new one"
    );
    // Every other old route is gone.
    let gone = client.get(api("/extras")).send().await.unwrap().status();
    assert_eq!(
        gone,
        StatusCode::NOT_FOUND,
        "no alias is kept for /api/v1/extras"
    );
    assert_eq!(
        catalog.extensions[0].active_proxy_plugins[0].manifest,
        active_manifest
    );
    assert_eq!(
        catalog.extensions[0].active_proxy_plugins[0].state,
        ah_extensions::active_proxy::ActiveProxyAvailability::GrantBlockedRuntimeUnavailable
    );

    // The one install path: plan, then install approving every request.
    let plan: ExtensionInstallPlanResponse = send_json(
        &mut log,
        client.post(api("/extensions/install/plan")).json(&json!({
            "name": "rest-fixture",
            "marketplace": registry,
        })),
        StatusCode::OK,
    )
    .await;
    let approvals: Vec<serde_json::Value> = plan
        .parts
        .iter()
        .map(|part| {
            json!({ "partType": part.part_type, "partId": part.part_id, "approved": part.requested })
        })
        .collect();
    let installed: ExtensionInstallResponse = send_json(
        &mut log,
        client.post(api("/extensions/install")).json(&json!({
            "name": "rest-fixture",
            "marketplace": registry,
            "approvals": approvals,
        })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(installed.default, vec!["rest-fixture"]);

    let list: ExtensionsListResponse =
        send_json(&mut log, client.get(api("/extensions")), StatusCode::OK).await;
    assert_eq!(list.default, vec!["rest-fixture"]);
    assert_eq!(list.installed, vec!["rest-fixture"]);
    // The unfiltered listing names the installed Extension, enabled by the
    // server's own default set.
    let row = list
        .extensions
        .iter()
        .find(|row| row.name == "rest-fixture")
        .expect("the listing names the installed Extension");
    assert_eq!(row.state, "enabled");
    assert_eq!(row.scopes, ["host"]);
    assert_eq!(row.version.as_deref(), Some("1.0.0"));
    assert!(row.affects_sessions);

    let info: ExtensionInfo = send_json(
        &mut log,
        client.get(api("/extensions/rest-fixture")),
        StatusCode::OK,
    )
    .await;
    assert_eq!(info.name, "rest-fixture");
    assert_eq!(info.version, "1.0.0");
    assert_eq!(info.skills, vec!["skills/rest-fixture.md"]);
    assert_eq!(
        info.active_proxy_plugins,
        catalog.extensions[0].active_proxy_plugins
    );
    assert_eq!(info.ui_plugins, catalog.extensions[0].ui_plugins);
    let verified = ah_extensions::Registry::new(&registry)
        .verify("rest-fixture", "1.0.0")
        .expect("real signed registry verification");
    assert_eq!(
        info.active_proxy_plugins,
        verified.info().active_proxy_plugins
    );
    assert_eq!(
        verified.active_proxy_requests().expect("account-bound requests").len(),
        1
    );

    let installed_manifest_path = if ah_home.join("extensions/rest-fixture/extra.toml").is_file() {
        ah_home.join("extensions/rest-fixture/extra.toml")
    } else if ah_home.join("extensions/rest-fixture/extension.toml").is_file() {
        ah_home.join("extensions/rest-fixture/extension.toml")
    } else {
        ah_home.join("extras/rest-fixture/extra.toml")
    };
    let installed_manifest = std::fs::read(&installed_manifest_path).unwrap();
    let config_before = std::fs::read(ah_home.join("config.toml")).unwrap();
    let nested_before = std::fs::read(source.join("active/plugin.toml")).unwrap();
    std::fs::write(source.join("active/plugin.toml"), "unknown=true").unwrap();
    let response = client
        .post(api("/extensions"))
        .json(&json!({"name":"rest-fixture", "from":source}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    log.record(format!("invalid mixed install status={status} body={text}"));
    assert!(!status.is_success());
    assert_eq!(
        std::fs::read(&installed_manifest_path).unwrap(),
        installed_manifest
    );
    assert_eq!(
        std::fs::read(ah_home.join("config.toml")).unwrap(),
        config_before
    );
    std::fs::write(source.join("active/plugin.toml"), nested_before).unwrap();

    let removed: ExtensionsMutationResponse = send_json(
        &mut log,
        client.delete(api("/extensions/rest-fixture")).query(&[("purge", "true")]),
        StatusCode::OK,
    )
    .await;
    assert!(removed.default.is_empty());
    assert!(
        !ah_home.join("extensions/rest-fixture").exists()
            && !ah_home.join("extras/rest-fixture").exists(),
        "purge must remove the installed Extension tree"
    );

    let added: ExtensionsMutationResponse = send_json(
        &mut log,
        client.post(api("/extensions")).json(&json!({
            "name": "rest-fixture",
            "from": source,
        })),
        StatusCode::OK,
    )
    .await;
    assert_eq!(added.default, vec!["rest-fixture"]);
    assert!(
        ah_home.join("extensions/rest-fixture/extra.toml").is_file()
            || ah_home.join("extensions/rest-fixture/extension.toml").is_file()
            || ah_home.join("extras/rest-fixture/extra.toml").is_file()
    );

    log.record("PASS: all seven Extensions REST routes completed");
}
