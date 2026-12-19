// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9f verification, "an Extension installed through the one path": a signed
//! fixture Extension with a `[[ui_plugins]]` part and an agent skill, installed
//! through `POST /api/v1/extensions/install` on a real server with a real
//! supervised plugin host, has its install, parts and grants recorded in the
//! organization's owner grants record, its plugin running under its
//! `ah-plugin.json` id, and its link resolved; removing it stops the plugin and
//! drops the link. An artifact signed without an authenticated account is
//! refused and stages nothing.
//!
//! The plugin is asserted running through the host's live frames feed, not
//! through the staging directory: its unique marker appears on the same
//! `/api/v1/plugin/frames` stream the WebUI reads, and stops after removal.

mod plugin_host_support;
#[path = "support/test_log.rs"]
mod test_log;

use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_extensions::{PublisherIdentity, Registry, load_extension};
use ah_local_db::{Database, ExtensionOwnerGrantsStore, TenantId};
use ah_rest_api_contract::{
    ExtensionInstallPlanResponse, ExtensionInstallResponse, ExtensionUninstallResponse,
};
use ah_rest_server::extension_install::link_of;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

/// A token the fixture plugin emits in its panel, and nothing in the base
/// plugin set ever emits.
const MARKER: &str = "X8C_LIVE_MARKER";
/// The fixture Extension's name and its UI plugin's manifest id.
const EXTENSION: &str = "live-panel";
const PLUGIN_ID: &str = "x8c-live";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extension-live")
}

fn copy_tree(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dest.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).unwrap();
        }
    }
}

/// Sets environment variables for the test and restores them on drop.
struct EnvGuard(Vec<(&'static str, Option<String>)>);

impl EnvGuard {
    fn set(vars: &[(&'static str, &std::ffi::OsStr)]) -> Self {
        let previous = vars.iter().map(|(key, _)| (*key, env::var(key).ok())).collect();
        for (key, value) in vars {
            unsafe { env::set_var(key, value) };
        }
        Self(previous)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            unsafe {
                match value {
                    Some(value) => env::set_var(key, value),
                    None => env::remove_var(key),
                }
            }
        }
    }
}

struct RunningServer {
    base_url: String,
    db: Arc<Database>,
    handle: JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server() -> RunningServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock dependencies");
    let state = deps.into_state();
    let db = state.db.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    RunningServer {
        base_url,
        db,
        handle,
    }
}

/// Publish the fixture into `registry`, signed by `publisher`'s account.
fn publish_fixture(registry: &Path, publisher: &PublisherIdentity) {
    Registry::new(registry)
        .publish(
            &load_extension(fixture_dir()).unwrap(),
            &fixture_dir(),
            publisher,
        )
        .expect("publish the fixture Extension");
}

/// Publish a copy of the fixture named `name`, then rewrite its signature in
/// the legacy scheme, which names a registry-selected publisher label rather
/// than an authenticated account.
fn publish_legacy(registry_dir: &Path, publisher: &PublisherIdentity, name: &str, work: &Path) {
    let source = work.join(name);
    copy_tree(&fixture_dir(), &source);
    let manifest = std::fs::read_to_string(source.join("extension.toml")).unwrap();
    std::fs::write(
        source.join("extension.toml"),
        manifest.replace(
            &format!("name = \"{EXTENSION}\""),
            &format!("name = \"{name}\""),
        ),
    )
    .unwrap();
    // A different plugin id, so the refusal is about the signature alone.
    let plugin = std::fs::read_to_string(source.join("plugin/ah-plugin.json")).unwrap();
    std::fs::write(
        source.join("plugin/ah-plugin.json"),
        plugin.replace(PLUGIN_ID, "legacy-live"),
    )
    .unwrap();
    let extra = load_extension(&source).unwrap();
    let registry = Registry::new(registry_dir);
    registry.publish(&extra, &source, publisher).unwrap();
    let artifact = registry.verify(name, "0.1.0").unwrap();
    let dir = registry_dir.join(name).join("0.1.0");
    let sidecar = std::fs::read_to_string(dir.join("publisher.toml")).unwrap();
    let legacy: String = sidecar
        .lines()
        .filter(|line| !line.starts_with("signature_scheme"))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(dir.join("publisher.toml"), legacy).unwrap();
    std::fs::write(
        dir.join("extra.sig"),
        hex::encode(publisher.sign(artifact.identity())),
    )
    .unwrap();
    assert!(
        registry.verify(name, "0.1.0").unwrap().authenticated_publisher_id().is_none(),
        "the rewritten artifact must verify as a legacy one"
    );
}

/// Open an SSE connection, returning it once the `200` headers arrived.
async fn open_sse(base_url: &str, path: &str) -> TcpStream {
    let addr = base_url.trim_start_matches("http://");
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: text/event-stream\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut headers = String::new();
    let seen = read_until_count(
        &mut stream,
        &mut headers,
        "\r\n\r\n",
        1,
        Duration::from_secs(5),
    )
    .await;
    assert!(
        seen >= 1 && headers.starts_with("HTTP/1.1 200"),
        "SSE {path}: {headers}"
    );
    stream
}

/// Read into `acc` until it holds `min` occurrences of `needle` or `timeout`
/// elapses; returns the count.
async fn read_until_count(
    stream: &mut TcpStream,
    acc: &mut String,
    needle: &str,
    min: usize,
    timeout: Duration,
) -> usize {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    while acc.matches(needle).count() < min {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
    }
    acc.matches(needle).count()
}

async fn post(
    log: &mut test_log::TestLog,
    client: &Client,
    base_url: &str,
    path: &str,
    body: Value,
) -> (StatusCode, String) {
    let response = client
        .post(format!("{base_url}/api/v1{path}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    log.record(format!("POST {path} {body}\n-> {status} {text}"));
    (status, text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_extension_installed_through_the_one_path_runs_its_plugin_and_links_it() {
    let mut log = test_log::TestLog::new("extension-install-activation");
    let tmp = tempfile::tempdir().unwrap();
    let ah_home = tmp.path().join("ah-home");
    let plugins_dir = tmp.path().join("plugins");
    let registry = tmp.path().join("registry");
    std::fs::create_dir_all(&ah_home).unwrap();
    // The base plugin set the host serves before anything is installed.
    copy_tree(
        &repo_root().join("js-libs/plugin-host/tests/fixtures/plugins-live-x5"),
        &plugins_dir,
    );
    assert!(!plugins_dir.join(PLUGIN_ID).exists());
    let _env = EnvGuard::set(&[
        ("AH_HOME", ah_home.as_os_str()),
        ("AH_EXPERIMENTAL_PLUGINS", "1".as_ref()),
        ("AH_PLUGIN_HOST_PLUGINS_DIR", plugins_dir.as_os_str()),
        (
            "AH_PLUGIN_HOST_TSX_BIN",
            plugin_host_support::repo_tsx_bin().as_os_str(),
        ),
        (
            "AH_PLUGIN_HOST_SERVE_ENTRY",
            repo_root().join("js-libs/plugin-host/src/serve.ts").as_os_str(),
        ),
    ]);

    let publisher = PublisherIdentity::from_seed("fixture-publisher", [7; 32]);
    publish_fixture(&registry, &publisher);
    publish_legacy(&registry, &publisher, "legacy-panel", tmp.path());

    let server = spawn_server().await;
    let client = Client::new();
    let org = TenantId::default().as_str().to_string();
    let mut frames = open_sse(&server.base_url, "/api/v1/plugin/frames").await;
    let mut seen = String::new();
    assert!(
        read_until_count(
            &mut frames,
            &mut seen,
            "Repository Stats",
            1,
            Duration::from_secs(60)
        )
        .await
            >= 1,
        "the base plugin feed must be live before the install"
    );
    assert_eq!(seen.matches(MARKER).count(), 0);

    // The plan names the plugin's part and its requests.
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/extensions/install/plan",
        json!({ "name": EXTENSION, "marketplace": registry }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let plan: ExtensionInstallPlanResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(plan.publisher.as_deref(), Some("fixture-publisher"));
    let ui = plan
        .parts
        .iter()
        .find(|part| part.plugin_id.as_deref() == Some(PLUGIN_ID))
        .expect("the plan names the ui_plugin part by its manifest id");
    assert_eq!(ui.part_id, "plugin");

    // Install, approving everything each part requests.
    let approvals: Vec<Value> = plan
        .parts
        .iter()
        .map(|part| {
            json!({ "partType": part.part_type, "partId": part.part_id, "approved": part.requested })
        })
        .collect();
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/extensions/install",
        json!({ "name": EXTENSION, "marketplace": registry, "approvals": approvals }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let installed: ExtensionInstallResponse = serde_json::from_str(&body).unwrap();
    assert_eq!(installed.publisher, "fixture-publisher");
    assert_eq!(installed.staged_plugins, [PLUGIN_ID]);
    assert!(installed.default.contains(&EXTENSION.to_string()));
    let ui_state = installed
        .parts
        .iter()
        .find(|part| part.part_id == "plugin")
        .expect("the ui_plugin part's state");
    assert_eq!(ui_state.state, "granted", "{body}");

    // The owner grants record holds the install, part states and grants.
    let record = ExtensionOwnerGrantsStore::for_database(&server.db)
        .load(&org)
        .await
        .unwrap()
        .expect("the install wrote the organization's owner grants record");
    let entry = &record.document["extensions"][EXTENSION];
    assert_eq!(entry["installed"]["revision"], installed.revision.as_str());
    assert_eq!(entry["installed"]["ui-plugins"][PLUGIN_ID], "plugin");
    assert!(entry["parts"]["ui-plugin"]["plugin"].is_object(), "{entry}");
    assert!(
        entry["grants"]["ui-plugin"]["plugin"].is_object(),
        "{entry}"
    );

    // The link resolves the running plugin to its Extension.
    let link = link_of(&server.db, &org, PLUGIN_ID).await.unwrap().expect("a link");
    assert_eq!(link.extension, EXTENSION);
    assert_eq!(link.part_id, "plugin");
    assert_eq!(link.publisher, "fixture-publisher");
    assert_eq!(link.revision, installed.revision);
    // Another organization installed nothing, so it has no link.
    assert!(
        link_of(&server.db, "another-org", PLUGIN_ID).await.unwrap().is_none(),
        "a link belongs to the organization that installed the Extension"
    );

    // The plugin runs: its marker reaches the live feed.
    assert!(
        read_until_count(&mut frames, &mut seen, MARKER, 1, Duration::from_secs(60)).await >= 1,
        "the installed Extension's plugin must stream on the frames feed"
    );

    // Negative control: a legacy-signed artifact is refused and stages nothing.
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/extensions/install",
        json!({ "name": "legacy-panel", "marketplace": registry, "approvals": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("account-authenticated signature"), "{body}");
    assert!(!plugins_dir.join("legacy-live").exists());
    assert!(link_of(&server.db, &org, "legacy-live").await.unwrap().is_none());

    // Removal drops the record and the link, and the plugin stops.
    let markers_before = seen.matches(MARKER).count();
    let base_before = seen.matches("Repository Stats").count();
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/extensions/uninstall",
        json!({ "name": EXTENSION }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let removed: ExtensionUninstallResponse = serde_json::from_str(&body).unwrap();
    assert!(removed.removed);
    assert!(!plugins_dir.join(PLUGIN_ID).exists());
    assert!(link_of(&server.db, &org, PLUGIN_ID).await.unwrap().is_none());
    // The reloaded host streams the base feed again, without the marker.
    assert!(
        read_until_count(
            &mut frames,
            &mut seen,
            "Repository Stats",
            base_before + 1,
            Duration::from_secs(60)
        )
        .await
            > base_before,
        "the reloaded host must resume the base feed"
    );
    let markers_after_reload = seen.matches(MARKER).count();
    read_until_count(
        &mut frames,
        &mut seen,
        MARKER,
        markers_after_reload + 1,
        Duration::from_secs(5),
    )
    .await;
    assert!(
        seen.matches(MARKER).count() == markers_after_reload
            && markers_after_reload >= markers_before,
        "the removed Extension's plugin must emit no further frames"
    );
}
