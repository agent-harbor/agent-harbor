// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9h verification, the `any` path against a real daemon process: a granted
//! Extension intent about a session that a machine's daemon runs reaches the
//! viewer that shows that session in that daemon, and reaches no viewer when
//! none shows it (`specs/Intents.md` § Where the layer runs;
//! `specs/REST-Service/API.md`, daemon-channel kind `viewerIntent`).
//!
//! Nothing below the agent is faked:
//!
//! - the hub is a real `ah server start` process, which runs the real
//!   supervised plugin host (`serve.ts`); the fixture Extension is published to
//!   a signed registry and installed through `POST /api/v1/extensions/install`,
//!   which records its grants;
//! - the launching machine runs a real `ah claude --detach` with its real
//!   per-user daemon, which holds the hub's reverse stream
//!   (`GET /api/v1/daemon-channel`) and serves the daemon's control socket;
//! - the viewer is a real `ah_cli::dashboard_lease` viewer registered on that
//!   socket; the click is `POST /api/v1/plugin/events` on the hub.
//!
//! The machine set-up and the fake agent are copied from
//! `direct_sessions_reach_hub_m20.rs`, the measured original; the copy keeps
//! the launch and drops the transcript fixture, which this test does not read.
//!
//! The first case must reach the viewer. The second moves the viewer to
//! another session: no viewer shows the session, so the intent is answered
//! `unavailable` (an Extension intent opens no page, so there is no task-page
//! fallback) and reaches no viewer.

#![cfg(target_os = "linux")]

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use private_daemon::PrivateDaemon;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_core::dashboard_wire::{ViewerIntent, ViewerPopup};
use ah_extensions::{PublisherIdentity, Registry, load_extension};
use ah_plugin_protocol::messages::{INTENT_ERROR_NOT_GRANTED, INTENT_ERROR_UNAVAILABLE};
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result, anyhow, ensure};
use oss_hub_harness::{Hub, TestLog, ah_bin};
use serde_json::{Value, json};

const SUITE: &str = "granted-intent-reaches-viewer-m9h";

/// The fixture Extension (a copy of the M9d fixture whose intent is `any`),
/// its panel, and the text the panel shows once the host serves it.
const EXTENSION: &str = "intent-panel-any";
const PANEL: &str = "intent-panel-any:panel";
const READY: &str = "INTENT_PANEL_READY";

/// A session the viewer shows instead, after the first case.
const ACCOUNT: &str = "claude:work";
const ELSEWHERE: &str = "ElsewhereM9h";

/// The plugin host cold start, the daemon's launch and the hub's first start
/// are each bounded by this; every wait polls.
const DEADLINE: Duration = Duration::from_secs(180);

/// The fake agent: prints nothing, records its session id, and echoes the lines
/// it is sent until `QUIT`. `@IDS@` is replaced with the ids file.
const FAKE_AGENT: &str = r#"#!/bin/sh
case "$1" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac
printf '%s\n' "$AH_SESSION_ID" >> @IDS@
( sleep 300; kill $$ 2>/dev/null ) &
while IFS= read -r line; do
printf 'agent-got:%s\n' "$line"
[ "$line" = QUIT ] && exit 0
done
"#;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .to_path_buf()
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extension-intent-any")
}

fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .reliable_output()
        .with_context(|| format!("spawn git {args:?}"))?;
    ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// The launching machine: its own home, daemon, sockets, working copy and fake
/// agent, as `direct_sessions_reach_hub_m20.rs` sets them up.
struct Machine {
    label: String,
    root: PathBuf,
    ah_home: PathBuf,
    work: PathBuf,
    bin: PathBuf,
    runtime: PathBuf,
    sockets: PathBuf,
    session_ids: PathBuf,
    log: PathBuf,
}

impl Machine {
    fn new(root: &Path, label: &str, log: &mut TestLog) -> Result<Self> {
        let base = root.join(label);
        let machine = Self {
            label: label.to_string(),
            ah_home: base.join("h"),
            work: base.join("w"),
            bin: base.join("b"),
            runtime: base.join("r"),
            sockets: base.join("s"),
            session_ids: base.join("ids"),
            log: log.process_log(&format!("{label}-ah")),
            root: base,
        };
        for dir in [
            &machine.ah_home,
            &machine.work,
            &machine.bin,
            &machine.runtime,
            &machine.sockets,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        git(&machine.work, &["init", "-q", "-b", "main"])?;
        git(
            &machine.work,
            &["config", "user.email", "fixture@test.invalid"],
        )?;
        git(&machine.work, &["config", "user.name", "Fixture"])?;
        git(&machine.work, &["config", "commit.gpgsign", "false"])?;
        std::fs::write(machine.work.join("subject.txt"), "base\n")?;
        git(&machine.work, &["add", "-A"])?;
        git(&machine.work, &["commit", "-qm", "base"])?;
        let agent = machine.bin.join("claude");
        std::fs::write(
            &agent,
            FAKE_AGENT.replace("@IDS@", &machine.session_ids.display().to_string()),
        )?;
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(machine)
    }

    /// `ah` as this machine runs it. Its daemon is marked primary, so the hub
    /// reaches this machine's sessions only through the daemon's reverse stream.
    fn ah(&self, cwd: &Path) -> Command {
        // Bounded, so a hung command fails the test with its log.
        let mut command = Command::new("timeout");
        command.arg("120").arg(ah_bin());
        // The daemon's namespace, first: it removes the inherited endpoints,
        // and the variables this machine sets below must come after that.
        PrivateDaemon::new(&self.ah_home).configure(&mut command);
        command
            .current_dir(cwd)
            .stdin(Stdio::null())
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_CLAUDE_BINARY", self.bin.join("claude"))
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_FILE", &self.log)
            .env("RUST_LOG", "info,ah_server=debug")
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("AH_SOCKET_DIR", &self.sockets)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.daemon_socket())
            .env("AH_DEVICE_NAME", format!("m9h-{}", self.label))
            .env(ah_server::direct_upstream::TEST_DAEMON_IS_PRIMARY_ENV, "1")
            .env_remove("AH_SERVERS_CONFIG")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_REST_TOKEN")
            .env_remove("AH_REST_BEARER")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_API_BASE_URL")
            .env_remove("IN_AGENT_SHELL")
            .env_remove("AH_BIN")
            .env_remove("AH_DAEMON_SPAWN_PID_FILE")
            .env_remove("AH_DAEMON_SPAWN_SOCKET")
            .env_remove("AH_DAEMON_SPAWN_OWNER_PID");
        command
    }

    /// The control socket of this machine's daemon.
    fn daemon_socket(&self) -> PathBuf {
        self.ah_home.join("daemon.sock")
    }

    fn run(&self, args: &[&str], log: &mut TestLog) -> Result<Output> {
        let output = self
            .ah(&self.work)
            .args(args)
            .reliable_output()
            .with_context(|| format!("run ah {args:?}"))?;
        log.record(format!(
            "ah {args:?}: {}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Ok(output)
    }

    /// `ah servers add hub <url> --api-key-file`: the catalog entry the daemon's
    /// upstream authenticates with.
    fn add_server(&self, name: &str, hub: &Hub, log: &mut TestLog) -> Result<()> {
        let key_file = self.root.join(format!("{name}.apikey"));
        std::fs::write(&key_file, format!("{}\n", hub.api_key))?;
        let output = self.run(
            &[
                "servers",
                "add",
                name,
                &hub.rest_base(),
                "--api-key-file",
                &key_file.to_string_lossy(),
            ],
            log,
        )?;
        ensure!(
            output.status.success(),
            "ah servers add failed; {}",
            log.context()
        );
        Ok(())
    }

    /// `ah claude --detach`: a direct launch, run by this machine's daemon.
    /// Returns the new session's id.
    fn launch_detached(&self, log: &mut TestLog) -> Result<String> {
        let previous = std::fs::read_to_string(&self.session_ids).unwrap_or_default();
        let work = self.work.to_string_lossy().to_string();
        let output = self.run(
            &[
                "claude",
                "--detach",
                "--no-viewer",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--cwd",
                &work,
            ],
            log,
        )?;
        ensure!(
            output.status.success(),
            "ah claude --detach failed; {}",
            log.context()
        );
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(id) = std::fs::read_to_string(&self.session_ids)
                .ok()
                .and_then(|text| text.lines().last().map(str::to_string))
                .filter(|id| !id.is_empty() && !previous.lines().any(|seen| seen == id))
            {
                return Ok(id);
            }
            ensure!(
                Instant::now() < deadline,
                "the agent never started; {}",
                log.context()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Stop this machine's daemon and wait for it to exit.
    fn stop_daemon(&self) {
        let pid = std::fs::read_to_string(self.ah_home.join("server.pid"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|pid| pid.get("pid").and_then(Value::as_i64))
            .and_then(|pid| i32::try_from(pid).ok());
        let Some(pid) = pid else { return };
        // Collect the daemon's tree before it stops: a child it leaves running
        // is reparented to init, where it can no longer be found.
        let tree = tree_of(pid as u32);
        // SAFETY: `kill` takes no pointers.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(20);
        // SAFETY: as above; signal 0 only probes.
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        // SAFETY: as above.
        if unsafe { libc::kill(pid, 0) } == 0 {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        for left in tree.into_iter().rev() {
            // SAFETY: as above.
            unsafe { libc::kill(left as i32, libc::SIGKILL) };
        }
        let _ = std::fs::remove_file(self.ah_home.join("server.pid"));
    }
}

/// The last characters of the frames the viewer's stream carried, for a
/// failure message.
fn tail(text: &str) -> &str {
    let start = text.len().saturating_sub(1200);
    text.get(start..).unwrap_or(text)
}

/// `root` and every process it started, found through `/proc`, `root` first.
/// A child whose parent dies is reparented to init, so this must run while the
/// parent is still alive.
fn tree_of(root: u32) -> Vec<u32> {
    let mut pids = vec![root];
    let mut next = 0;
    while next < pids.len() {
        let parent = pids[next];
        next += 1;
        let Ok(entries) = std::fs::read_dir("/proc") else {
            break;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
            // After the parenthesised command name: state, then the parent's pid.
            let ppid = stat
                .rsplit(')')
                .next()
                .and_then(|rest| rest.split_whitespace().nth(1))
                .and_then(|s| s.parse::<u32>().ok());
            if ppid == Some(parent) && !pids.contains(&pid) {
                pids.push(pid);
            }
        }
    }
    pids
}

/// Kills `root` and everything it started, children first.
fn kill_tree(root: u32) {
    for pid in tree_of(root).into_iter().rev() {
        // SAFETY: `kill` takes no pointers.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
}

/// Kills the hub process and everything it started (the plugin host among
/// them) when the test ends, however it ends.
struct HubTree(u32);

impl Drop for HubTree {
    fn drop(&mut self) {
        kill_tree(self.0);
    }
}

/// Stops a machine's daemon when the test ends, however it ends.
struct StopDaemon<'a>(&'a Machine);

impl Drop for StopDaemon<'_> {
    fn drop(&mut self) {
        self.0.stop_daemon();
    }
}

/// Sends a request to the hub with the hub's API key, returning its status
/// and body.
async fn hub_request(
    hub: &Hub,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<(reqwest::StatusCode, String)> {
    let mut request = reqwest::Client::new()
        .request(method, format!("{}{path}", hub.rest_base()))
        .header("Authorization", format!("ApiKey {}", hub.api_key))
        .timeout(Duration::from_secs(60));
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.with_context(|| format!("request {path}"))?;
    let status = response.status();
    Ok((status, response.text().await.unwrap_or_default()))
}

/// Opens the hub's plugin frame stream, once its headers arrived.
async fn open_frames(hub: &Hub) -> Result<reqwest::Response> {
    let response = reqwest::Client::new()
        .get(format!("{}/api/v1/plugin/frames", hub.rest_base()))
        .header("Authorization", format!("ApiKey {}", hub.api_key))
        .send()
        .await
        .context("open the plugin frame stream")?;
    ensure!(
        response.status().is_success(),
        "the plugin frame stream answered {}",
        response.status()
    );
    Ok(response)
}

/// Read the stream into `acc` until it holds `min` occurrences of `needle`, or
/// `timeout` elapses. Returns whether it does.
async fn read_until_count(
    stream: &mut reqwest::Response,
    acc: &mut String,
    needle: &str,
    min: usize,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    while acc.matches(needle).count() < min {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        match tokio::time::timeout(remaining, stream.chunk()).await {
            Ok(Ok(Some(bytes))) => acc.push_str(&String::from_utf8_lossy(&bytes)),
            _ => return false,
        }
    }
    true
}

/// A frame's attribute as it appears on the stream: the frame's HTML is
/// JSON-encoded there, so its double quotes are escaped.
fn frame_marker(html_attr: &str) -> String {
    html_attr.replace('"', "\\\"")
}

/// The click a widget sends: the panel's `run` action with the popup's URL.
fn click(session: &str) -> Value {
    json!({
        "contributionId": PANEL,
        "surface": "web",
        "type": "action",
        "name": "run",
        "value": { "url": format!("agent-harbor://session/{session}/popup/cost") },
    })
}

/// The panel's click that asks for an account switch of `session` to `to`
/// (`specs/Intents.md` § Switch a session's account).
fn switch_click(session: &str, to: &str) -> Value {
    json!({
        "contributionId": PANEL,
        "surface": "web",
        "type": "action",
        "name": "run",
        "value": { "url": format!("agent-harbor://account/switch?session={session}&to={to}") },
    })
}

/// Installs the fixture Extension on the hub through the one install path,
/// approving every part it requests.
async fn install_fixture(hub: &Hub, registry: &Path, log: &mut TestLog) -> Result<Value> {
    let body = json!({ "name": EXTENSION, "marketplace": registry });
    let (status, text) = hub_request(
        hub,
        reqwest::Method::POST,
        "/api/v1/extensions/install/plan",
        Some(&body),
    )
    .await?;
    log.record(format!("plan -> {status} {text}"));
    ensure!(status.is_success(), "the install plan: {text}");
    let plan: Value = serde_json::from_str(&text).context("decode the install plan")?;
    let approvals: Vec<Value> = plan["parts"]
        .as_array()
        .context("the plan names its parts")?
        .iter()
        .map(|part| {
            json!({
                "partType": part["partType"],
                "partId": part["partId"],
                "approved": part["requested"],
            })
        })
        .collect();
    let body = json!({ "name": EXTENSION, "marketplace": registry, "approvals": approvals });
    let (status, text) = hub_request(
        hub,
        reqwest::Method::POST,
        "/api/v1/extensions/install",
        Some(&body),
    )
    .await?;
    log.record(format!("install -> {status} {text}"));
    ensure!(status.is_success(), "the install: {text}");
    Ok(plan)
}

/// Waits until the hub knows the session.
async fn wait_for_session(hub: &Hub, session_id: &str, log: &mut TestLog) -> Result<()> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let (status, body) = hub_request(
            hub,
            reqwest::Method::GET,
            &format!("/api/v1/sessions/{session_id}"),
            None,
        )
        .await?;
        if status.is_success() {
            log.record(format!("the hub knows {session_id}: {body}"));
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "the hub never learned {session_id}; last {status} {body}; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_granted_intent_about_a_session_another_daemon_runs_reaches_the_viewer_that_shows_it()
-> Result<()> {
    let mut log = TestLog::create(SUITE, "granted_any_intent_reaches_the_viewer")?;
    let tmp = tempfile::Builder::new().prefix("ah-m9h-").tempdir_in("/tmp")?;

    // The hub's plugin host: the base plugin set, the repository's tsx and
    // the host's entry point.
    let plugins_dir = tmp.path().join("plugins");
    copy_tree(
        &repo_root().join("js-libs/plugin-host/tests/fixtures/plugins-live-x5"),
        &plugins_dir,
    )?;
    let tsx = repo_root().join("node_modules/.bin/tsx");
    ensure!(
        tsx.is_file(),
        "the plugin host runs under {} (install the JavaScript dependencies)",
        tsx.display()
    );
    let plugin_env: Vec<(&str, OsString)> = vec![
        ("AH_EXPERIMENTAL_PLUGINS", "1".into()),
        ("AH_PLUGIN_HOST_PLUGINS_DIR", plugins_dir.into_os_string()),
        ("AH_PLUGIN_HOST_TSX_BIN", tsx.into_os_string()),
        (
            "AH_PLUGIN_HOST_SERVE_ENTRY",
            repo_root().join("js-libs/plugin-host/src/serve.ts").into_os_string(),
        ),
    ];

    // The fixture, published to a signed registry, then installed on the hub.
    let registry = tmp.path().join("registry");
    let publisher = PublisherIdentity::from_seed("fixture-publisher", [7; 32]);
    let fixture = fixture_dir();
    ensure!(fixture.is_dir(), "the fixture is at {}", fixture.display());
    Registry::new(&registry)
        .publish(&load_extension(&fixture)?, &fixture, &publisher)
        .map_err(|err| anyhow!("publish the fixture Extension: {err}"))?;

    let hub = Hub::new(tmp.path().join("hub"), "m9h")?;
    let hub_process = hub.start_with_env(&[], &[], &plugin_env, &mut log, "hub").await?;
    // Declared after the child guard, so it runs first: the plugin host and
    // every other child of the hub are killed while the hub is still alive.
    let _hub_tree = HubTree(
        hub_process
            .0
            .as_ref()
            .map(|child| child.id())
            .context("the hub process has an id")?,
    );

    // The session runs on a machine whose real daemon serves the hub.
    let host = Machine::new(tmp.path(), "host", &mut log)?;
    host.add_server("hub", &hub, &mut log)?;
    let session_id = host.launch_detached(&mut log)?;
    let _daemon = StopDaemon(&host);
    wait_for_session(&hub, &session_id, &mut log).await?;

    let plan = install_fixture(&hub, &registry, &mut log).await?;
    let mut frames = open_frames(&hub).await?;
    let mut seen = String::new();
    ensure!(
        read_until_count(&mut frames, &mut seen, READY, 1, DEADLINE).await,
        "the installed panel must be live before the click; {}",
        log.context()
    );

    // The viewer shows the session, through the daemon's control socket.
    let viewer = ah_cli::dashboard_lease::register_viewer(&host.daemon_socket(), &session_id)
        .await
        .map_err(anyhow::Error::msg)?;
    let mut intents = viewer.take_intents().context("the viewer's intent channel")?;

    // A second viewer, on another session of the same daemon, stays open for the
    // whole case: the granted intent must reach the viewer that shows the session
    // and not this one.
    let other = ah_cli::dashboard_lease::register_viewer(&host.daemon_socket(), ELSEWHERE)
        .await
        .map_err(anyhow::Error::msg)?;
    let mut other_intents = other.take_intents().context("the other viewer's intent channel")?;

    // Case 1: the granted click reaches the viewer that shows the session.
    let (status, body) = hub_request(
        &hub,
        reqwest::Method::POST,
        "/api/v1/plugin/events",
        Some(&click(&session_id)),
    )
    .await?;
    log.record(format!("click {session_id} -> {status} {body}"));
    ensure!(status.is_success(), "the click: {body}");
    let delivered = read_until_count(
        &mut frames,
        &mut seen,
        &frame_marker(r#"data-ok="true""#),
        1,
        Duration::from_secs(60),
    )
    .await;
    ensure!(
        delivered,
        "the click handler must see the intent delivered; frames seen: {}; {}",
        tail(&seen),
        log.context()
    );
    let intent = tokio::time::timeout(Duration::from_secs(20), intents.recv())
        .await
        .context("the intent reaches the viewer in time")?
        .context("the viewer's intent channel closed")?;
    ensure!(
        intent
            == ViewerIntent::Popup {
                popup: ViewerPopup::Cost
            },
        "the viewer receives the cost popup, not {intent:?}"
    );
    // The other viewer's intent channel is asserted unchanged after the delivery.
    tokio::time::sleep(Duration::from_millis(500)).await;
    ensure!(
        other_intents.try_recv().is_err(),
        "the other session's viewer must receive no intent; {}",
        log.context()
    );

    // Case 1b: two viewers show the session. The most recently focused takes the
    // intent (Intents.md, Delivery; Handling-AH-URL-Scheme.md, Delivery), and the
    // other viewer's channel stays empty.
    viewer.report_focus().await.map_err(anyhow::Error::msg)?;
    let second = ah_cli::dashboard_lease::register_viewer(&host.daemon_socket(), &session_id)
        .await
        .map_err(anyhow::Error::msg)?;
    let mut second_intents = second.take_intents().context("the second viewer's intent channel")?;
    second.report_focus().await.map_err(anyhow::Error::msg)?;
    let (status, body) = hub_request(
        &hub,
        reqwest::Method::POST,
        "/api/v1/plugin/events",
        Some(&click(&session_id)),
    )
    .await?;
    log.record(format!(
        "click {session_id} with two viewers -> {status} {body}"
    ));
    ensure!(status.is_success(), "the click: {body}");
    let most_recent = tokio::time::timeout(Duration::from_secs(20), second_intents.recv())
        .await
        .context("the most recently focused viewer receives the intent in time")?
        .context("the second viewer's intent channel closed")?;
    ensure!(
        most_recent
            == ViewerIntent::Popup {
                popup: ViewerPopup::Cost
            },
        "the most recently focused viewer receives the cost popup, not {most_recent:?}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    ensure!(
        intents.try_recv().is_err(),
        "the less recently focused viewer must receive no intent; {}",
        log.context()
    );
    second.show_session(ELSEWHERE).await.map_err(anyhow::Error::msg)?;
    second.report_focus().await.map_err(anyhow::Error::msg)?;

    // Case 2: the viewer moves on, so no viewer shows the session. The same
    // click is answered `unavailable` and reaches no viewer.
    viewer.show_session(ELSEWHERE).await.map_err(anyhow::Error::msg)?;
    viewer.report_focus().await.map_err(anyhow::Error::msg)?;
    let (status, body) = hub_request(
        &hub,
        reqwest::Method::POST,
        "/api/v1/plugin/events",
        Some(&click(&session_id)),
    )
    .await?;
    log.record(format!(
        "click {session_id} with no viewer -> {status} {body}"
    ));
    ensure!(status.is_success(), "the click: {body}");
    let unavailable = frame_marker(&format!(r#"data-error="{INTENT_ERROR_UNAVAILABLE}""#));
    ensure!(
        read_until_count(&mut frames, &mut seen, &unavailable, 1, DEADLINE).await,
        "with no viewer showing the session the click must be {INTENT_ERROR_UNAVAILABLE}; {}",
        log.context()
    );
    ensure!(
        intents.try_recv().is_err(),
        "the refused click must reach no viewer"
    );

    // The daemon stops when the guard drops; the hub when its child guard does.
    // Case 3: the grant is revoked through the grant records (the route the M9d
    // test uses). The viewer shows the session again, and the same click is then
    // refused as not-granted: no viewer receives an intent.
    let (revoked_part, access) = plan["parts"]
        .as_array()
        .context("the plan names its parts")?
        .iter()
        .find_map(|part| {
            part["requested"]
                .as_array()?
                .iter()
                .find(|access| access.to_string().contains("intent.session.open-popup"))
                .map(|access| (part.clone(), access.clone()))
        })
        .context("the plan requests the popup intent")?;
    let (status, body) = hub_request(
        &hub,
        reqwest::Method::POST,
        &format!("/api/v1/extensions/{EXTENSION}/grants/revoke"),
        Some(&json!({
            "partType": revoked_part["partType"],
            "partId": revoked_part["partId"],
            "access": access,
        })),
    )
    .await?;
    log.record(format!("revoke -> {status} {body}"));
    ensure!(status.is_success(), "the revoke: {body}");
    viewer.show_session(session_id.as_str()).await.map_err(anyhow::Error::msg)?;
    viewer.report_focus().await.map_err(anyhow::Error::msg)?;
    let (status, body) = hub_request(
        &hub,
        reqwest::Method::POST,
        "/api/v1/plugin/events",
        Some(&click(&session_id)),
    )
    .await?;
    log.record(format!(
        "click {session_id} after revoke -> {status} {body}"
    ));
    ensure!(status.is_success(), "the click: {body}");
    let refused = frame_marker(&format!(r#"data-error="{INTENT_ERROR_NOT_GRANTED}""#));
    ensure!(
        read_until_count(&mut frames, &mut seen, &refused, 1, DEADLINE).await,
        "after the revoke the click must be {INTENT_ERROR_NOT_GRANTED}; {}",
        log.context()
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    ensure!(
        intents.try_recv().is_err(),
        "a revoked grant delivers no intent to the viewer; {}",
        log.context()
    );

    // Case 4 (M9e, delivery to a viewer): two viewers show the session, and an
    // account switch reaches the one focused most recently, with its account
    // (`specs/Intents.md` § Delivery). The revoke above covered only the popup
    // grant, so the switch is still granted.
    let third = ah_cli::dashboard_lease::register_viewer(&host.daemon_socket(), &session_id)
        .await
        .map_err(anyhow::Error::msg)?;
    let mut third_intents = third.take_intents().context("the third viewer's intent channel")?;
    third.report_focus().await.map_err(anyhow::Error::msg)?;
    let ok = frame_marker(r#"data-ok="true""#);
    let oks = seen.matches(&ok).count();
    let (status, body) = hub_request(
        &hub,
        reqwest::Method::POST,
        "/api/v1/plugin/events",
        Some(&switch_click(&session_id, ACCOUNT)),
    )
    .await?;
    log.record(format!(
        "switch {session_id} with two viewers -> {status} {body}"
    ));
    ensure!(status.is_success(), "the switch click: {body}");
    ensure!(
        read_until_count(
            &mut frames,
            &mut seen,
            &ok,
            oks + 1,
            Duration::from_secs(60)
        )
        .await,
        "the switch must be delivered; frames seen: {}; {}",
        tail(&seen),
        log.context()
    );
    let switched = tokio::time::timeout(Duration::from_secs(20), third_intents.recv())
        .await
        .context("the most recently focused viewer receives the switch in time")?
        .context("the third viewer's intent channel closed")?;
    ensure!(
        switched
            == ViewerIntent::SwitchAccount {
                to: Some(ACCOUNT.to_string())
            },
        "the most recently focused viewer receives the switch to {ACCOUNT}, not {switched:?}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    ensure!(
        intents.try_recv().is_err() && other_intents.try_recv().is_err(),
        "the switch reaches no other viewer; {}",
        log.context()
    );

    // Case 5: the most recently focused viewer exits. It leaves the registry, so
    // the same switch reaches the viewer that still shows the session.
    drop(third_intents);
    drop(third);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let oks = seen.matches(&ok).count();
    let (status, body) = hub_request(
        &hub,
        reqwest::Method::POST,
        "/api/v1/plugin/events",
        Some(&switch_click(&session_id, ACCOUNT)),
    )
    .await?;
    log.record(format!(
        "switch {session_id} after the viewer exited -> {status} {body}"
    ));
    ensure!(status.is_success(), "the switch click: {body}");
    ensure!(
        read_until_count(
            &mut frames,
            &mut seen,
            &ok,
            oks + 1,
            Duration::from_secs(60)
        )
        .await,
        "the switch must be delivered to the remaining viewer; frames seen: {}; {}",
        tail(&seen),
        log.context()
    );
    let remaining = tokio::time::timeout(Duration::from_secs(20), intents.recv())
        .await
        .context("the remaining viewer receives the switch in time")?
        .context("the viewer's intent channel closed")?;
    ensure!(
        remaining
            == ViewerIntent::SwitchAccount {
                to: Some(ACCOUNT.to_string())
            },
        "the remaining viewer receives the switch, not {remaining:?}"
    );

    Ok(())
}
