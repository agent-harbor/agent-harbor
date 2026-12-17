// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9d verification, "end to end from an Extension" (moved to M9h): a granted
//! Extension's panel click opens the cost popup in the viewer that shows the
//! session, through the real path. Nothing is stubbed:
//!
//! - the fixture Extension (`tests/fixtures/extension-intent`) is published into
//!   a real signed registry and installed through `POST /api/v1/extensions/install`,
//!   which records its grants in the organization's owner record;
//! - the real supervised plugin host (`serve.ts`, `worker_threads`) runs its panel;
//! - the click is `POST /api/v1/plugin/events`, and the plugin's `ctx.intents.run`
//!   reaches the core as an `intent/run` line, decided by the installed grant;
//! - the granted popup is delivered down the viewer's own per-viewer stream
//!   (`GET /api/v1/plugin/tui-frames`), which the viewer reads.
//!
//! The viewer is opened with `POST /api/v1/plugin/open`, so the core knows the
//! session it shows. A click about another session is `not-granted` and changes
//! nothing. Revoking the popup grant through the grant records
//! (`POST /api/v1/extensions/{name}/grants/revoke`) refuses the same click while
//! the Extension stays installed.

mod plugin_host_support;
#[path = "support/test_log.rs"]
mod test_log;

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_extensions::{PublisherIdentity, Registry, load_extension};
use ah_plugin_protocol::messages::INTENT_ERROR_NOT_GRANTED;
use ah_plugin_protocol::relay::VIEWER_INTENT_EVENT;
use ah_rest_api_contract::ExtensionInstallPlanResponse;
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

/// The fixture's Extension name, its UI plugin id, and the panel the click is on.
const EXTENSION: &str = "intent-panel";
const PANEL: &str = "intent-panel:panel";
/// What the fixture's panel shows once the host serves it.
const READY: &str = "INTENT_PANEL_READY";
/// A viewer's id, in the form the open route accepts.
const VIEWER: &str = "v-7d2c4f6a903f9c2a7e51b04d6c8a1e0b";
/// The session the viewer shows, and another one it does not.
const VIEWED: &str = "01JDX7Q3VIEWED";
const OTHER: &str = "01JDX7Q3OTHERS";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extension-intent")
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
    RunningServer { base_url, handle }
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

/// The popup intent a panel asks for, as the widget's URL names it.
fn popup_url(session: &str) -> String {
    format!("agent-harbor://session/{session}/popup/cost")
}

/// A frame's attribute as it appears on the SSE stream: the frame's HTML is
/// JSON-encoded there, so its double quotes are escaped.
fn in_frame(html_attr: &str) -> String {
    html_attr.replace('"', "\\\"")
}

/// The click a widget sends: the panel's `run` action with its URL and viewer.
fn click(session: &str) -> Value {
    json!({
        "contributionId": PANEL,
        "surface": "web",
        "type": "action",
        "name": "run",
        "value": { "url": popup_url(session), "viewer": VIEWER },
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_granted_click_opens_the_popup_in_the_viewer_that_shows_the_session() {
    let mut log = test_log::TestLog::new("plugin-intent-end-to-end");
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
    Registry::new(&registry)
        .publish(
            &load_extension(fixture_dir()).unwrap(),
            &fixture_dir(),
            &publisher,
        )
        .expect("publish the fixture Extension");

    let server = spawn_server().await;
    let client = Client::new();
    let mut frames = open_sse(&server.base_url, "/api/v1/plugin/frames").await;

    // Install through the one path, approving what the part requests.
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

    // The host serves the panel once it has loaded the plugin.
    let mut seen = String::new();
    assert!(
        read_until_count(&mut frames, &mut seen, READY, 1, Duration::from_secs(90)).await >= 1,
        "the installed panel must be live before the click"
    );

    // The viewer shows VIEWED, so the core knows it.
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/plugin/open",
        json!({
            "contributionId": PANEL,
            "viewer": VIEWER,
            "session": VIEWED,
            "view": "native-live",
            "boxW": 80,
        }),
    )
    .await;
    assert!(status.is_success(), "{body}");
    let mut tui = open_sse(
        &server.base_url,
        &format!("/api/v1/plugin/tui-frames?viewer={VIEWER}"),
    )
    .await;
    let mut tui_seen = String::new();

    // A click about the viewer's own session: the popup reaches that viewer.
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/plugin/events",
        click(VIEWED),
    )
    .await;
    assert!(status.is_success(), "{body}");
    assert!(
        read_until_count(
            &mut tui,
            &mut tui_seen,
            VIEWER_INTENT_EVENT,
            1,
            Duration::from_secs(20)
        )
        .await
            >= 1,
        "the granted popup must reach the viewer that shows the session"
    );
    assert!(
        tui_seen.contains(&format!("\"viewer\":\"{VIEWER}\"")),
        "the popup names the viewer: {tui_seen}"
    );
    assert!(
        tui_seen.contains("\"popup\":\"cost\""),
        "the popup is the cost popup: {tui_seen}"
    );
    assert!(
        read_until_count(
            &mut frames,
            &mut seen,
            &in_frame(r#"data-ok="true""#),
            1,
            Duration::from_secs(20)
        )
        .await
            >= 1,
        "the plugin's click handler must see the intent run"
    );

    // A click about another session is refused and reaches no viewer.
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/plugin/events",
        click(OTHER),
    )
    .await;
    assert!(status.is_success(), "{body}");
    let refused = in_frame(&format!(r#"data-error="{INTENT_ERROR_NOT_GRANTED}""#));
    assert!(
        read_until_count(&mut frames, &mut seen, &refused, 1, Duration::from_secs(20)).await >= 1,
        "the other session's click must be refused as {INTENT_ERROR_NOT_GRANTED}"
    );
    assert_eq!(
        read_until_count(
            &mut tui,
            &mut tui_seen,
            VIEWER_INTENT_EVENT,
            2,
            Duration::from_secs(2)
        )
        .await,
        1,
        "a refused click changes nothing in the viewer"
    );

    // Revoke the popup grant through the grant records. The Extension stays
    // installed, and the same click on the viewer's own session is refused.
    let (revoked_part, access) = plan
        .parts
        .iter()
        .find_map(|part| {
            part.requested
                .iter()
                .find(|access| {
                    serde_json::to_string(access).unwrap().contains("intent.session.open-popup")
                })
                .map(|access| (part, access.clone()))
        })
        .expect("the plan requests the popup intent");
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        &format!("/extensions/{EXTENSION}/grants/revoke"),
        json!({
            "partType": revoked_part.part_type,
            "partId": revoked_part.part_id,
            "access": access,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let refused_again = in_frame(&format!(r#"data-error="{INTENT_ERROR_NOT_GRANTED}""#));
    let refusals_before = seen.matches(&refused_again).count();
    let (status, body) = post(
        &mut log,
        &client,
        &server.base_url,
        "/plugin/events",
        click(VIEWED),
    )
    .await;
    assert!(status.is_success(), "{body}");
    assert!(
        read_until_count(
            &mut frames,
            &mut seen,
            &refused_again,
            refusals_before + 1,
            Duration::from_secs(20)
        )
        .await
            > refusals_before,
        "after the revocation the viewed click must be refused as {INTENT_ERROR_NOT_GRANTED}"
    );
    assert_eq!(
        read_until_count(
            &mut tui,
            &mut tui_seen,
            VIEWER_INTENT_EVENT,
            2,
            Duration::from_secs(2)
        )
        .await,
        1,
        "a revoked grant delivers nothing to the viewer"
    );
}
