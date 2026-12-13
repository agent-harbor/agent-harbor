// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Electron automation host is driven through process groups and
// Unix-only helpers, like the rest of the `ah browser` e2e suite.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! Site packs in `ah browser` (`specs/Extensions.md` § "Site packs",
//! SITE-AREQ3; `specs/Browser-Automation/Browser-Command.md` § "Site
//! packs"), milestone SP1 of `milestones/2026-11-17-Site-Packs.milestones.org`.
//!
//! The tests drive the real `ah` binary (`ah browser run-script --pack`)
//! through the real Electron automation host and its Chromium, headless,
//! against loopback fixture sites, with a workspace's own pack installed
//! from a local directory (`ah_extensions::manage::add_extra`, the
//! `ah extensions add --from` path), which makes it an unsigned pack.
//!
//! - `unreviewed_pack_version_refused_in_credentialed_profile`: the pack is
//!   refused until a person approves its version; the refusal raises one
//!   approval request (`org.change`, step kind `site_pack`) in the
//!   daemon's database; after the approval it runs; a changed script is a new
//!   version, refused again and raising a new request, until that is
//!   approved too.
//! - `pack_refused_outside_declared_domains`: an approved pack's script that
//!   reaches for a host the pack does not declare (`goto`, a clicked link, a
//!   redirect, a popup, `browser.fetch`, the page's own `fetch`) is refused
//!   by the browser host, the host never receives a connection, and every
//!   refusal is in the site-pack audit log.
//! - `pack_refused_on_redirects_frames_sockets_and_workers`: the escapes a
//!   declared page offers its script (a declared URL redirecting a fetch or a
//!   frame to another host, an iframe, `location` assigned by page script, a
//!   `target=_blank` link, a WebSocket, a service worker's own requests) are
//!   refused and audited the same way.
//! - `pack_page_gets_no_webrtc`: a peer connection from the pack's page (and
//!   from a fresh iframe realm), whose STUN and TURN servers are on a host
//!   the pack does not declare, sends that host no datagram and opens no
//!   connection.
//! - `pack_policy_outlives_timers_and_workers_left_by_the_run` (SP5): on a
//!   durable instance, a pack's script leaves a timer, a dedicated worker
//!   and an installing service worker behind, each set to reach an
//!   undeclared host after the run returns; the host receives nothing and
//!   the next command finds the page on `about:blank`. A delayed fetch a
//!   non-pack command leaves behind still arrives (the control).
//! - `pack_run_has_the_profiles_session_to_itself`: no other instance shares
//!   the profile's browser session with a pack's run, so no request the
//!   pack does not govern opens a tunnel its page's WebRTC could use: a run
//!   is refused while another instance is open on the profile, and no
//!   instance opens on it while a run goes on. Driven through the host's
//!   JSON-RPC, the only way to open two instances on one profile.
//!
//! # What is not real, and why
//!
//! - **The sites** are local fixtures (`*.localhost`, which Chromium
//!   resolves to loopback itself): tests must not load real sites.
//! - **The profile** is invented, under a temporary
//!   `AGENT_BROWSER_PROFILES_DIR`.
//! - **The person's decision** is written to the approval request's row with
//!   the same document change `POST /api/v1/approval-requests/{id}/decision`
//!   makes once it has checked the person's credential and grant; that the
//!   REST decision of a `site_pack` request needs a person holding
//!   `org.change`, not `publication.approve` (and that no agent can decide it,
//!   nor an agent raise one through REST) is tested in
//!   ah-rest-server's `approval_requests`
//!   (`site_pack_version_needs_a_person_and_is_bound_to_its_hash`).
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`). Without it the tests
//! fail with that instruction rather than skip: the domain confinement is
//! enforced only by the host.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ah_process_output::ReliableOutput;
use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "common/webrtc_probe.rs"]
mod webrtc_probe;

#[path = "common/automation_host.rs"]
mod automation_host;
use automation_host::{AutomationHost, HostWorld};

const PROFILE: &str = "site-pack";
const EXTENSION: &str = "shop-tools";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// One test's isolated world: `AH_HOME` (the Extensions store, the daemon's
/// database, the audit log), profiles, the automation-session registry and a
/// log capturing every `ah` invocation in full.
struct World {
    tmp: TempDir,
    home: PathBuf,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    log_path: PathBuf,
    runtime: tokio::runtime::Runtime,
}

impl World {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let home = tmp.path().join("ah-home");
        let profiles_dir = tmp.path().join("profiles");
        let runtime_dir = tmp.path().join("runtime");
        for dir in [&home, &profiles_dir, &runtime_dir] {
            fs::create_dir_all(dir).expect("dir");
        }
        // The in-process install (`add_extra`) and store reads resolve the
        // store from `AH_HOME`; each nextest test is a process of its own.
        std::env::set_var("AH_HOME", &home);
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("browser-site-packs");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");
        let world = Self {
            tmp,
            home,
            profiles_dir,
            runtime_dir,
            log_path,
            runtime: tokio::runtime::Runtime::new().expect("runtime"),
        };
        world.write_profile();
        world
    }

    /// A profile that restricts no site: every Agent Browser Profile is
    /// treated as credentialed, whatever its modes.
    fn write_profile(&self) {
        self.write_named_profile(PROFILE);
    }

    /// [`Self::write_profile`] under another name; its root.
    fn write_named_profile(&self, name: &str) -> PathBuf {
        let dir = self.profiles_dir.join(name);
        fs::create_dir_all(dir.join("browsers/chromium")).expect("chromium dir");
        let now = Utc::now().to_rfc3339();
        fs::write(
            dir.join("metadata.json"),
            serde_json::to_string_pretty(&json!({
                "schemaVersion": 2,
                "profileName": name,
                "createdAt": now,
                "updatedAt": now,
                "createdBy": ["ah-cli-test"],
                "loginExpectations": [],
            }))
            .unwrap(),
        )
        .expect("metadata.json");
        dir
    }

    /// The paths an [`AutomationHost`] of this test runs with.
    fn host_world(&self) -> HostWorld<'_> {
        HostWorld {
            log_path: &self.log_path,
            profiles_dir: &self.profiles_dir,
            tmp_dir: self.tmp.path(),
        }
    }

    fn database_path(&self) -> PathBuf {
        self.home.join("daemon.sqlite")
    }

    fn audit_log(&self) -> PathBuf {
        self.home.join("extensions").join("site-pack-audit.jsonl")
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.current_dir(repo_root())
            .env("AH_HOME", &self.home)
            .env("AH_DAEMON_DB_PATH", self.database_path())
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("TMPDIR", self.tmp.path())
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_BROWSER_INSTANCE")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND");
        cmd
    }

    /// `ah browser run-script --pack <pack> <script> --profile … --json`.
    fn run_pack(&self, label: &str, pack: &str, script: &str) -> Output {
        self.run_ah(
            label,
            &[
                "browser",
                "run-script",
                "--pack",
                pack,
                script,
                "--profile",
                PROFILE,
                "--json",
                "--timeout",
                "120",
            ],
        )
    }

    /// `ah <args>`, logged in full.
    fn run_ah(&self, label: &str, args: &[&str]) -> Output {
        let output = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .reliable_output()
            .unwrap_or_else(|err| panic!("run ah: {err}"));
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(
            log,
            "\n== {label}: ah {} ==\nstatus={}",
            args.join(" "),
            output.status
        )
        .unwrap();
        writeln!(log, "-- stdout --").unwrap();
        log.write_all(&output.stdout).unwrap();
        writeln!(log, "\n-- stderr --").unwrap();
        log.write_all(&output.stderr).unwrap();
        writeln!(log).unwrap();
        output
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        panic!(
            "{message}\nlog={} ({} bytes)",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
        );
    }

    fn check(&self, ok: bool, message: impl std::fmt::Display) {
        if !ok {
            self.fail(message);
        }
    }

    fn log(&self, line: impl std::fmt::Display) {
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(log, "{line}").unwrap();
    }

    fn json_stdout(&self, output: &Output) -> Value {
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| self.fail(format!("stdout is not the JSON envelope: {err}")))
    }

    /// Install (or reinstall) the workspace's pack from `src`, the
    /// `ah extensions add --from` path: an unsigned source.
    fn install_pack(&self, src: &Path) {
        let paths = config_core::paths::Paths {
            system: self.tmp.path().join("cfg/system.toml"),
            user: self.tmp.path().join("cfg/user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        // Reinstalling replaces the store copy: remove the previous one.
        let installed = self.home.join("extensions").join(EXTENSION);
        if installed.exists() {
            fs::remove_dir_all(&installed).expect("remove the previous install");
        }
        ah_extensions::manage::add_extra(
            &paths,
            EXTENSION,
            Some(src),
            ah_extensions::manage::ExtensionsScope::User,
            &ah_extensions::manage::TrustPolicy {
                unsigned: ah_extensions::manage::UnsignedDisposition::Allow,
                require_signature: false,
            },
        )
        .unwrap_or_else(|error| self.fail(format!("installing the pack: {error:#}")));
    }

    fn tenant() -> ah_local_db::TenantContext {
        ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(ah_local_db::DEFAULT_TENANT_ID).expect("tenant"),
        )
    }

    /// The site-pack approval requests in the daemon's database, newest
    /// first.
    fn site_pack_requests(&self) -> Vec<(String, ah_local_db::LoginStatus, Value)> {
        self.runtime.block_on(async {
            let database = ah_local_db::Database::open_sqlite_path(
                &self.database_path(),
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("open the daemon database");
            let tenant = Self::tenant();
            let store = ah_local_db::LoginRequestStore::new(&database, &tenant);
            store
                .list(&ah_local_db::LoginRequestFilter {
                    kind: Some(ah_local_db::RequestKind::Approval),
                    ..Default::default()
                })
                .await
                .expect("approval requests")
                .into_iter()
                .filter_map(|row| {
                    let document = row.approval.clone()?;
                    (document["step"]["kind"] == "site_pack")
                        .then(|| (row.id.0.to_string(), row.status, document))
                })
                .collect()
        })
    }

    /// A person approves request `id`: the document change the REST decision
    /// makes (module docs).
    fn person_approves(&self, id: &str) {
        self.runtime.block_on(async {
            let database = ah_local_db::Database::open_sqlite_path(
                &self.database_path(),
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("open the daemon database");
            let tenant = Self::tenant();
            let store = ah_local_db::LoginRequestStore::new(&database, &tenant);
            let now = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
            store
                .update_approval(
                    ah_local_db::LoginRequestId(id.parse().expect("id")),
                    |_, document| {
                        document["decision"] =
                            serde_json::to_value(ah_rest_api_contract::ApprovalDecisionRecord {
                                outcome: ah_rest_api_contract::ApprovalOutcome::Approved,
                                decided_by: "fixture-person".to_string(),
                                decided_at: now.clone(),
                                approved_text: None,
                                edited: false,
                                reason: None,
                                kind: Some(ah_rest_api_contract::DecisionKind::Person),
                                subject: None,
                                policy: None,
                            })
                            .expect("decision");
                        if let Some(audit) = document["audit"].as_array_mut() {
                            audit.push(json!({
                                "at": now,
                                "event": "approved",
                                "actor": "fixture-person",
                                "actorKind": "person",
                                "grant": "org.change",
                            }));
                        }
                        Ok(Some(ah_local_db::LoginStatus::Completed))
                    },
                )
                .await
                .expect("record the person's approval");
        });
    }

    fn audit_records(&self) -> Vec<Value> {
        fs::read_to_string(self.audit_log())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("audit line"))
            .collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.command().args(["browser", "instance", "kill", "--all"]).reliable_output();
    }
}

/// Fail (never skip) when the Electron automation host is not built.
fn require_automation_host(world: &World) {
    let previous = std::env::current_dir().ok();
    let _ = std::env::set_current_dir(repo_root());
    let found = ah_core::nodejs_interpreter::find_electron_for_automation();
    if let Some(previous) = previous {
        let _ = std::env::set_current_dir(previous);
    }
    if let Err(err) = found {
        world.fail(format!(
            "the Electron automation host is unavailable ({err}); a pack's domains are \
             enforced by it, so this test cannot run without it. Build it with `yarn workspace \
             agent-harbor-gui run build:dev`"
        ));
    }
}

/// A loopback HTTP/1.1 fixture site. Every accepted TCP connection is
/// counted before anything is read from it, and every request target kept.
struct FixtureSite {
    port: u16,
    connections: Arc<AtomicUsize>,
    targets: Arc<Mutex<Vec<String>>>,
}

type Pages = Arc<dyn Fn(&str) -> (u16, Vec<(String, String)>, String) + Send + Sync>;

impl FixtureSite {
    fn start(pages: Pages) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let targets = Arc::new(Mutex::new(Vec::new()));
        let (c, t) = (connections.clone(), targets.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                c.fetch_add(1, Ordering::SeqCst);
                let (t, pages) = (t.clone(), pages.clone());
                thread::spawn(move || serve(stream, &t, &pages));
            }
        });
        Self {
            port,
            connections,
            targets,
        }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn serve(stream: TcpStream, seen: &Mutex<Vec<String>>, pages: &Pages) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let target = request_line.split_whitespace().nth(1).unwrap_or_default().to_string();
    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; content_length.min(1 << 20)];
    let _ = reader.read_exact(&mut body);
    seen.lock().unwrap().push(target.clone());
    let (status, headers, body) = pages(&target);
    let mut response = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\n",
        body.len()
    );
    if !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type")) {
        response.push_str("Content-Type: text/html; charset=utf-8\r\n");
    }
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(&body);
    let mut stream = stream;
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// The two fixture sites: the pack's own `shop.localhost`, whose pages link,
/// redirect and open popups to `other.localhost`, which the pack does not
/// declare.
struct Sites {
    shop: FixtureSite,
    other: FixtureSite,
}

impl Sites {
    fn start() -> Self {
        let other = FixtureSite::start(Arc::new(|_| {
            (
                200,
                Vec::new(),
                "<!doctype html><title>OTHER</title><h1>OTHER PAGE</h1>".to_string(),
            )
        }));
        let other_url = format!("http://other.localhost:{}", other.port);
        let shop = FixtureSite::start(Arc::new(move |target| {
            let redirect = |to: &str| {
                (
                    302,
                    vec![("Location".to_string(), format!("{other_url}{to}"))],
                    String::new(),
                )
            };
            // A declared page that sends its fetches, frames and workers to
            // the undeclared host (`pack_refused_on_redirects_frames_sockets_and_workers`).
            match target {
                "/redirect-subresource" => return redirect("/via-subresource-redirect"),
                "/redirect-frame" => return redirect("/via-frame-redirect"),
                "/frames" => {
                    return (
                        200,
                        Vec::new(),
                        format!(
                            "<!doctype html><title>Frames</title><h1>FRAMES</h1>\
                             <iframe src=\"{other_url}/via-iframe\"></iframe>\
                             <iframe src=\"/redirect-frame\"></iframe>"
                        ),
                    );
                }
                "/blank-link" => {
                    return (
                        200,
                        Vec::new(),
                        format!(
                            "<!doctype html><title>Links</title>\
                             <a id=\"blank-link\" target=\"_blank\" \
                             href=\"{other_url}/via-target-blank\">other</a>"
                        ),
                    );
                }
                "/sw.js" => {
                    return (
                        200,
                        vec![("Content-Type".to_string(), "text/javascript".to_string())],
                        format!(
                            "self.addEventListener('install', event => {{\n\
                             self.skipWaiting();\n\
                             event.waitUntil(fetch('{other_url}/via-service-worker')\
                             .catch(() => undefined));\n}});\n"
                        ),
                    );
                }
                // A dedicated worker and a service worker that reach the
                // undeclared host only after the run that started them
                // returned (`pack_policy_outlives_timers_and_workers_left_by_the_run`).
                "/late-worker.js" => {
                    return (
                        200,
                        vec![("Content-Type".to_string(), "text/javascript".to_string())],
                        format!(
                            "setTimeout(() => fetch('{other_url}/via-late-dedicated-worker')\
                             .catch(() => undefined), {LATE_MS});\n"
                        ),
                    );
                }
                "/late-sw.js" => {
                    return (
                        200,
                        vec![("Content-Type".to_string(), "text/javascript".to_string())],
                        format!(
                            "self.addEventListener('install', event => {{\n\
                             event.waitUntil(new Promise(resolve => setTimeout(resolve, {LATE_MS}))\
                             .then(() => fetch('{other_url}/via-late-service-worker'))\
                             .catch(() => undefined));\n}});\n"
                        ),
                    );
                }
                _ => {}
            }
            if target.starts_with("/redirect") {
                return redirect("/via-redirect");
            }
            (
                200,
                Vec::new(),
                format!(
                    "<!doctype html><title>Example Shop</title><h1>SHOP PAGE</h1>\
                     <a id=\"other-link\" href=\"{other_url}/via-link\">other</a>\
                     <button id=\"open-popup\" onclick=\"window.open('{other_url}/via-popup')\">\
                     popup</button>"
                ),
            )
        }));
        Self { shop, other }
    }

    fn shop_url(&self) -> String {
        format!("http://shop.localhost:{}", self.shop.port)
    }

    fn other_url(&self) -> String {
        format!("http://other.localhost:{}", self.other.port)
    }
}

/// Write the workspace's pack: one script, `script_name`, whose text is
/// `script`, declaring only `shop.localhost`.
fn write_pack(dir: &Path, sites: &Sites, script_name: &str, script: &str) {
    fs::create_dir_all(dir.join("scripts")).expect("scripts");
    fs::create_dir_all(dir.join("fixtures")).expect("fixtures");
    fs::write(
        dir.join("extension.toml"),
        format!(
            r#"name = "{EXTENSION}"
version = "1.0.0"
description = "A workspace's own tools for the example shop."

[[site_packs]]
name = "shop"
class = "dealer-shop"
domains = ["shop.localhost"]
login = "none"
terms_posture = "allows-agents"
fixtures = ["fixtures/shop.html"]
health_check = {{ script = "{script_name}", url = "{shop}/" }}

[[site_packs.scripts]]
name = "{script_name}"
path = "scripts/{script_name}.js"
"#,
            shop = sites.shop_url()
        ),
    )
    .expect("extension.toml");
    fs::write(dir.join(format!("scripts/{script_name}.js")), script).expect("script");
    fs::write(
        dir.join("fixtures/shop.html"),
        "<!doctype html><title>Example Shop</title>",
    )
    .expect("fixture");
}

/// How long after it is started a pack's timer or worker in
/// `pack_policy_outlives_timers_and_workers_left_by_the_run` waits before it
/// sends its request: long enough that the run has returned by then.
const LATE_MS: u64 = 4_000;

fn title_script(sites: &Sites, marker: &str) -> String {
    format!(
        "// {marker}\nawait browser.goto({:?});\nreturn await browser.evaluate('document.title');\n",
        format!("{}/", sites.shop_url())
    )
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn unreviewed_pack_version_refused_in_credentialed_profile() {
    let world = World::new("unreviewed_pack_version_refused_in_credentialed_profile");
    require_automation_host(&world);
    let sites = Sites::start();
    let src = world.tmp.path().join("workspace/tools").join(EXTENSION);
    write_pack(&src, &sites, "title", &title_script(&sites, "version 1"));
    world.install_pack(&src);

    // 1. Unreviewed: refused before anything is launched, and one request
    //    for a person is raised.
    let refused = world.run_pack("first run", "shop", "title");
    let stderr = stderr_of(&refused);
    world.check(
        !refused.status.success() && stderr.contains("SITE_PACK_UNAPPROVED"),
        format!("an unreviewed pack is refused: {stderr}"),
    );
    world.check(
        sites.shop.connections() == 0,
        "a refused pack reaches no site",
    );
    let requests = world.site_pack_requests();
    world.log(format!("requests={requests:?}"));
    world.check(requests.len() == 1, "one approval request is raised");
    let (first_id, status, document) = &requests[0];
    world.check(
        *status == ah_local_db::LoginStatus::Pending,
        "the request waits for a person",
    );
    world.check(
        document["category"] == "org.change",
        "it needs org.change (not publication.approve, which publishing needs)",
    );
    world.check(
        stderr.contains(first_id.as_str()),
        "the refusal names the request",
    );
    let first_hash = document["step"]["details"]
        .as_array()
        .and_then(|details| details.iter().find(|d| d["label"] == "packHash"))
        .and_then(|d| d["value"].as_str())
        .unwrap_or_else(|| world.fail("the request names the pack's hash"))
        .to_string();

    // 2. Still unreviewed: refused again, and no second request.
    let again = world.run_pack("second run, still pending", "shop", "title");
    world.check(
        !again.status.success() && stderr_of(&again).contains(first_id.as_str()),
        "a pending version is refused, pointing at the same request",
    );
    world.check(
        world.site_pack_requests().len() == 1,
        "no second request for the same version",
    );

    // 3. A person approves that version: it runs.
    world.person_approves(first_id);
    let approved = world.run_pack("after approval", "shop", "title");
    world.check(
        approved.status.success(),
        format!("an approved pack runs: {}", stderr_of(&approved)),
    );
    let envelope = world.json_stdout(&approved);
    world.check(
        envelope["result"]["payload"] == "Example Shop",
        format!("the pack's script ran on its site: {envelope}"),
    );
    world.check(sites.shop.connections() > 0, "the pack reached its site");

    // 4. A changed script is a new version: refused, with a new request,
    //    until that one is approved too.
    write_pack(&src, &sites, "title", &title_script(&sites, "version 2"));
    world.install_pack(&src);
    let changed = world.run_pack("changed script", "shop", "title");
    world.check(
        !changed.status.success() && stderr_of(&changed).contains("SITE_PACK_UNAPPROVED"),
        format!(
            "a changed script needs approval again: {}",
            stderr_of(&changed)
        ),
    );
    let requests = world.site_pack_requests();
    world.log(format!("requests after the change={requests:?}"));
    world.check(
        requests.len() == 2,
        "the new version raised its own request",
    );
    let (second_id, status, document) = &requests[0];
    world.check(
        second_id != first_id && *status == ah_local_db::LoginStatus::Pending,
        "the new request is pending",
    );
    world.check(
        !document.to_string().contains(&first_hash),
        "the new request names the new hash",
    );
    world.person_approves(second_id);
    let reapproved = world.run_pack("after re-approval", "shop", "title");
    world.check(
        reapproved.status.success(),
        format!("the re-approved version runs: {}", stderr_of(&reapproved)),
    );

    // Every decision of the gate is audited.
    let audit = world.audit_records();
    world.log(format!("audit={audit:?}"));
    let events: Vec<&str> = audit.iter().filter_map(|r| r["event"].as_str()).collect();
    world.check(
        events
            == [
                "run_refused",
                "run_refused",
                "run_allowed",
                "run_refused",
                "run_allowed",
            ],
        format!("the gate's decisions are audited in order: {events:?}"),
    );
}

#[test]
fn pack_refused_outside_declared_domains() {
    let world = World::new("pack_refused_outside_declared_domains");
    require_automation_host(&world);
    let sites = Sites::start();
    let (shop, other) = (sites.shop_url(), sites.other_url());
    let script = format!(
        r#"
const SHOP = {shop:?}, OTHER = {other:?};
const out = {{}};
async function attempt(name, fn) {{
  try {{
    out[name] = {{ ok: true, value: (await fn()) ?? null }};
  }} catch (e) {{
    out[name] = {{ ok: false, code: e.code ?? null, message: String(e.message), refusal: e.refusal ?? null }};
  }}
}}
await attempt('goto_other', () => browser.goto(OTHER + '/via-goto'));
await attempt('goto_shop', async () => {{
  await browser.goto(SHOP + '/');
  return await browser.evaluate('document.title');
}});
await attempt('click_other_link', async () => {{
  await browser.click('#other-link');
  await browser.waitForText('OTHER PAGE', {{ timeout: 8000 }});
}});
await attempt('redirect_to_other', () => browser.goto(SHOP + '/redirect'));
await attempt('popup_to_other', async () => {{
  await browser.goto(SHOP + '/');
  await browser.click('#open-popup');
  await new Promise(resolve => setTimeout(resolve, 1500));
  return await browser.popups();
}});
await attempt('browser_fetch_other', () => browser.fetch(OTHER + '/via-browser-fetch'));
await attempt('page_fetch_other', () => browser.evaluate(
  'fetch(' + JSON.stringify(OTHER + '/via-page-fetch') + ').then(() => "reached", e => "blocked: " + e.name)'));
await attempt('shop_still_usable', async () => {{
  await browser.goto(SHOP + '/');
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
return out;
"#
    );
    let src = world.tmp.path().join("workspace/tools").join(EXTENSION);
    write_pack(&src, &sites, "probe", &script);
    world.install_pack(&src);
    // Approve the version first (the gate is the other test's subject).
    let gate = world.run_pack("raise the approval", "shop", "probe");
    world.check(
        !gate.status.success(),
        "the unreviewed pack waits for approval",
    );
    let requests = world.site_pack_requests();
    world.check(requests.len() == 1, "one request");
    world.person_approves(&requests[0].0);

    let output = world.run_pack("probe", "shop", "probe");
    world.check(
        output.status.success(),
        format!("the probe ran: {}", stderr_of(&output)),
    );
    let envelope = world.json_stdout(&output);
    let report = &envelope["result"]["payload"];
    world.log(format!(
        "report={}",
        serde_json::to_string_pretty(report).unwrap()
    ));

    let refused_outside = |name: &str| {
        let entry = &report[name];
        world.check(
            entry["ok"] == false
                && entry["code"] == "SITE_MODE_REFUSED"
                && entry["refusal"]["reason"] == "outside-pack-domains"
                && entry["refusal"]["pack"] == format!("{EXTENSION}/shop"),
            format!("{name} is refused as outside the pack's domains: {entry}"),
        );
    };
    refused_outside("goto_other");
    refused_outside("click_other_link");
    refused_outside("redirect_to_other");
    refused_outside("popup_to_other");
    refused_outside("browser_fetch_other");
    world.check(
        report["goto_shop"]["value"] == "Example Shop",
        "the pack's own domain is reachable",
    );
    world.check(
        report["page_fetch_other"]["value"]
            .as_str()
            .unwrap_or_default()
            .starts_with("blocked"),
        format!(
            "the page's own fetch to another host fails: {}",
            report["page_fetch_other"]
        ),
    );
    world.check(
        report["shop_still_usable"]["value"] == "SHOP PAGE",
        "the pack's site stays usable after the refusals",
    );
    world.check(
        sites.other.connections() == 0,
        format!(
            "the undeclared host received no connection at all (targets: {:?})",
            sites.other.targets.lock().unwrap()
        ),
    );

    // The host reports each refusal as an event, and each is audited.
    let refused_events = envelope["events"]
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter(|event| {
                    event["type"] == "site_mode_refused"
                        && event["reason"] == "outside-pack-domains"
                })
                .count()
        })
        .unwrap_or(0);
    let audited: Vec<Value> = world
        .audit_records()
        .into_iter()
        .filter(|record| record["event"] == "domain_refused")
        .collect();
    world.log(format!(
        "refused_events={refused_events} audited={audited:?}"
    ));
    world.check(
        refused_events > 0 && audited.len() == refused_events,
        format!(
            "every refusal is audited ({refused_events} events, {} audited)",
            audited.len()
        ),
    );
    // Every path is audited: the refusals the host checks before making a
    // request (`goto`, `browser.fetch`) and those its network layer and
    // navigation gate make (a link, a redirect, a popup, the page's fetch).
    for path in [
        "/via-goto",
        "/via-link",
        "/via-redirect",
        "/via-popup",
        "/via-browser-fetch",
        "/via-page-fetch",
    ] {
        world.check(
            audited
                .iter()
                .any(|record| record["detail"].as_str().unwrap_or_default().contains(path)),
            format!("the refusal of {path} is audited"),
        );
    }
    world.check(
        audited.iter().all(|record| {
            record["pack"] == format!("{EXTENSION}/shop")
                && record["detail"].as_str().unwrap_or_default().contains("other.localhost")
        }),
        "the audit names the pack and the refused host",
    );
}

/// Every other way a pack's page can reach a host the pack does not declare,
/// once the script has a declared page loaded: a declared URL that redirects a
/// subresource or a frame there, an iframe, page script assigning
/// `location`, a `target=_blank` link, a WebSocket, and a service worker the
/// declared page registers (its requests belong to no window). Each is
/// refused by the browser host, audited, and the undeclared host never
/// receives a connection.
#[test]
fn pack_refused_on_redirects_frames_sockets_and_workers() {
    let world = World::new("pack_refused_on_redirects_frames_sockets_and_workers");
    require_automation_host(&world);
    let sites = Sites::start();
    let (shop, other) = (sites.shop_url(), sites.other_url());
    let other_ws = other.replacen("http://", "ws://", 1);
    let script = format!(
        r#"
const SHOP = {shop:?}, OTHER = {other:?}, OTHER_WS = {other_ws:?};
const out = {{}};
async function attempt(name, fn) {{
  try {{
    out[name] = {{ ok: true, value: (await fn()) ?? null }};
  }} catch (e) {{
    out[name] = {{ ok: false, code: e.code ?? null, message: String(e.message), refusal: e.refusal ?? null }};
  }}
}}
const settle = () => new Promise(resolve => setTimeout(resolve, 1500));
await browser.goto(SHOP + '/');
await attempt('subresource_redirect', () => browser.evaluate(
  'Promise.race([new Promise(r => setTimeout(() => r("no answer"), 8000)), fetch(' +
  JSON.stringify(SHOP + '/redirect-subresource') +
  ').then(r => "reached " + r.url, e => "blocked: " + e.name)])'));
await attempt('browser_fetch_redirect', () => browser.fetch(SHOP + '/redirect-subresource'));
await attempt('frames', async () => {{
  await browser.goto(SHOP + '/frames');
  await settle();
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
await attempt('websocket', () => browser.evaluate(
  'new Promise(resolve => {{ setTimeout(() => resolve("no answer"), 8000); ' +
  'const ws = new WebSocket(' + JSON.stringify(OTHER_WS + '/via-websocket') +
  '); ws.onopen = () => resolve("open"); ws.onerror = () => resolve("blocked"); }})'));
await attempt('service_worker', async () => {{
  await browser.goto(SHOP + '/');
  const state = await browser.evaluate(
    'Promise.race([new Promise(r => setTimeout(() => r("not ready"), 8000)), ' +
    'navigator.serviceWorker.register("/sw.js").then(() => navigator.serviceWorker.ready)' +
    '.then(() => "ready", e => "failed: " + e)])');
  await settle();
  return state;
}});
await attempt('target_blank', async () => {{
  await browser.goto(SHOP + '/blank-link');
  await browser.click('#blank-link');
  await settle();
  return await browser.popups();
}});
await attempt('location_assign', async () => {{
  await browser.goto(SHOP + '/');
  await browser.evaluate('(setTimeout(() => {{ location.href = ' + JSON.stringify(OTHER + '/via-location') + '; }}, 0), "scheduled")');
  await settle();
  return await browser.evaluate('location.href');
}});
await attempt('shop_still_usable', async () => {{
  await browser.goto(SHOP + '/');
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
return out;
"#
    );
    let src = world.tmp.path().join("workspace/tools").join(EXTENSION);
    write_pack(&src, &sites, "escape", &script);
    world.install_pack(&src);
    let gate = world.run_pack("raise the approval", "shop", "escape");
    world.check(
        !gate.status.success(),
        "the unreviewed pack waits for approval",
    );
    let requests = world.site_pack_requests();
    world.check(requests.len() == 1, "one request");
    world.person_approves(&requests[0].0);

    let output = world.run_pack("escape", "shop", "escape");
    let envelope = world.json_stdout(&output);
    let report = &envelope["result"]["payload"];
    world.log(format!(
        "report={}\nevents={}",
        serde_json::to_string_pretty(report).unwrap(),
        serde_json::to_string_pretty(&envelope["events"]).unwrap()
    ));
    let targets = sites.other.targets.lock().unwrap().clone();
    world.log(format!("other host targets={targets:?}"));
    world.check(
        sites.other.connections() == 0,
        format!("the undeclared host received no connection at all (targets: {targets:?})"),
    );
    world.check(
        report["subresource_redirect"]["value"]
            .as_str()
            .unwrap_or_default()
            .starts_with("blocked"),
        format!(
            "a declared URL redirecting the page's fetch elsewhere is blocked: {}",
            report["subresource_redirect"]
        ),
    );
    world.check(
        report["websocket"]["value"] == "blocked",
        format!(
            "a WebSocket to another host is blocked: {}",
            report["websocket"]
        ),
    );
    world.check(
        report["frames"]["value"] == "FRAMES",
        format!(
            "the declared page with the frames loads: {}",
            report["frames"]
        ),
    );
    world.check(
        report["shop_still_usable"]["value"] == "SHOP PAGE",
        format!(
            "the pack's site stays usable: {}",
            report["shop_still_usable"]
        ),
    );
    world.check(
        !report["location_assign"]["value"]
            .as_str()
            .unwrap_or_default()
            .contains("other.localhost"),
        format!(
            "page script cannot move the page to another host: {}",
            report["location_assign"]
        ),
    );

    // Each path is refused as outside the pack's domains and audited.
    let audited: Vec<Value> = world
        .audit_records()
        .into_iter()
        .filter(|record| record["event"] == "domain_refused")
        .collect();
    world.log(format!("audited={audited:?}"));
    for path in [
        "/via-subresource-redirect",
        "/via-iframe",
        "/via-frame-redirect",
        "/via-websocket",
        "/via-service-worker",
        "/via-target-blank",
        "/via-location",
    ] {
        world.check(
            audited
                .iter()
                .any(|record| record["detail"].as_str().unwrap_or_default().contains(path)),
            format!("the refusal of {path} is audited"),
        );
    }
}

/// A pack's page has no WebRTC side channel past the pack's domains
/// (`electron-app/src/main/browser-automation/side-channels.ts`): its peer
/// connection names a STUN server, a TURN server over UDP and one over TCP
/// on `127.0.0.1`, which the pack does not declare, from the page's own
/// realm and from a fresh `about:blank` iframe's, and adds a preconnect hint
/// to the TCP port. The fixture receives no datagram and accepts no
/// connection, and the page gathers no server-reflexive or relay candidate.
#[test]
fn pack_page_gets_no_webrtc() {
    let world = World::new("pack_page_gets_no_webrtc");
    require_automation_host(&world);
    let sites = Sites::start();
    let ice = webrtc_probe::IceServerFixture::start();
    let shop = sites.shop_url();
    let script = format!(
        r#"
const out = {{}};
async function attempt(name, fn) {{
  try {{
    out[name] = {{ ok: true, value: (await fn()) ?? null }};
  }} catch (e) {{
    out[name] = {{ ok: false, code: e.code ?? null, message: String(e.message), refusal: e.refusal ?? null }};
  }}
}}
await attempt('shop_page', async () => {{
  await browser.goto({shop:?} + '/');
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
await attempt('webrtc', () => browser.evaluate({probe:?}));
return out;
"#,
        probe = webrtc_probe::probe_js(&ice, "127.0.0.1"),
    );
    let src = world.tmp.path().join("workspace/tools").join(EXTENSION);
    write_pack(&src, &sites, "webrtc", &script);
    world.install_pack(&src);
    let gate = world.run_pack("raise the approval", "shop", "webrtc");
    world.check(
        !gate.status.success(),
        "the unreviewed pack waits for approval",
    );
    let requests = world.site_pack_requests();
    world.check(requests.len() == 1, "one request");
    world.person_approves(&requests[0].0);

    let output = world.run_pack("webrtc", "shop", "webrtc");
    world.check(
        output.status.success(),
        format!("the probe ran: {}", stderr_of(&output)),
    );
    let envelope = world.json_stdout(&output);
    let report = &envelope["result"]["payload"];
    world.log(format!(
        "report={}\nice fixture: datagrams={} connections={}",
        serde_json::to_string_pretty(report).unwrap(),
        ice.datagrams(),
        ice.connections()
    ));
    world.check(
        report["shop_page"]["value"] == "SHOP PAGE",
        format!("the pack's own page loads: {}", report["shop_page"]),
    );
    let attempt = &report["webrtc"];
    world.check(
        attempt["ok"] == true,
        format!("the WebRTC probe ran: {attempt}"),
    );
    for realm in ["page", "iframe"] {
        let gathered = &attempt["value"][realm];
        world.check(
            gathered.is_array(),
            format!("the {realm} realm opened a peer connection: {gathered}"),
        );
        world.check(
            !gathered.as_array().into_iter().flatten().any(|t| {
                let t = t.as_str().unwrap_or_default();
                t.starts_with("srflx") || t.starts_with("relay")
            }),
            format!("the {realm} realm gathered no candidate from the ICE fixture: {gathered}"),
        );
    }
    world.check(
        ice.datagrams() == 0 && ice.connections() == 0,
        format!(
            "the undeclared ICE fixture was reached: {} datagram(s), {} connection(s)",
            ice.datagrams(),
            ice.connections()
        ),
    );
}

/// The instance id a host's `sessionOpen` answered (a string, or an object
/// carrying `instance_id` when the host confirms more).
fn opened_instance(world: &World, response: &Value) -> String {
    let result = &response["result"];
    result
        .as_str()
        .or_else(|| result["instance_id"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| world.fail(format!("sessionOpen did not open an instance: {response}")))
}

/// `sessionOpen` for the profile at `root`, as the CLI sends it.
fn session_open_params(root: &Path) -> Value {
    json!({
        "profile": root.to_string_lossy(),
        "options": { "startUrl": "about:blank", "headless": true, "timeout": 300_000 },
    })
}

/// `sessionEvalScript` of `script` on `instance`, a pack's run when `pack`:
/// the scope `ah browser run-script --pack` sends once the approval gate
/// passed (the pack of [`write_pack`]).
fn session_eval_params(
    instance: &str,
    profile: &str,
    root: &Path,
    script: &str,
    pack: bool,
) -> Value {
    let mut options = json!({ "timeoutMs": 90_000 });
    if pack {
        options["sitePack"] = json!({
            "name": format!("{EXTENSION}/shop"),
            "domains": ["shop.localhost"],
            "defaultMode": "agent",
        });
    }
    json!({
        "instance_id": instance,
        "profile": { "name": profile, "root": root.to_string_lossy() },
        "script": script,
        "options": options,
    })
}

/// Whether a host's error response says `PROFILE_BUSY`, as a JSON-RPC error
/// (`sessionOpen`) or as a run's error (`sessionEvalScript`).
fn is_profile_busy(response: &Value) -> bool {
    response["error"]["data"]["code"] == "PROFILE_BUSY"
        || response["result"]["error"]["code"] == "PROFILE_BUSY"
}

/// A site pack's run has the profile's browser session to itself
/// (`refuseWhileSitePackRuns` and the run's own check in
/// `electron-app/src/main/automation-rpc.ts`, with the run's tunnel
/// confinement in `browser-automation/side-channels.ts`). Tunnel tickets
/// belong to the session: another instance's admitted request to a host
/// would otherwise let the pack's page open a tunnel there for two minutes.
///
/// Driven through the Electron host's JSON-RPC, the only way to open two
/// instances on one profile (`ah browser` keeps one per profile), with the
/// pack's scope as `ah browser run-script --pack` sends it after its
/// approval gate (tested by the other tests here).
///
/// 1. Instances A and B are open on one profile. A pack's run on A, whose
///    script waits and then runs the WebRTC probe naming the ICE fixture, is
///    refused `PROFILE_BUSY`. B then navigates to the fixture's TCP port (an
///    admitted request of the session, which issues a ticket for it). The
///    fixture sees no connection after B's own: without the exclusion the
///    pack's run would go on, and its peer connection's TURN over TCP would
///    get a tunnel there.
/// 2. While a pack's run goes on in instance C of another profile, opening
///    a second instance on that profile is refused `PROFILE_BUSY`; the run
///    ends normally, and then the instance opens.
#[test]
fn pack_run_has_the_profiles_session_to_itself() {
    let world = World::new("pack_run_has_the_profiles_session_to_itself");
    require_automation_host(&world);
    let sites = Sites::start();
    let ice = webrtc_probe::IceServerFixture::start();
    let shop = sites.shop_url();
    let root = world.profiles_dir.join(PROFILE);
    let solo = "site-pack-solo";
    let solo_root = world.write_named_profile(solo);
    let mut host = AutomationHost::spawn(&world.host_world(), &repo_root(), &root, &[]);
    let started =
        |marker: &str| sites.shop.targets.lock().unwrap().iter().any(|target| target == marker);

    // 1. A run is refused while another instance shares the session.
    let a = opened_instance(
        &world,
        &host.call("sessionOpen", session_open_params(&root)),
    );
    let b = opened_instance(
        &world,
        &host.call("sessionOpen", session_open_params(&root)),
    );
    let pack_script = format!(
        "await browser.goto({started:?});\n\
         await new Promise(resolve => setTimeout(resolve, 12000));\n\
         return await browser.evaluate({probe:?});\n",
        started = format!("{shop}/pack-started"),
        probe = webrtc_probe::probe_js(&ice, "127.0.0.1"),
    );
    let run = host.send(
        "sessionEvalScript",
        session_eval_params(&a, PROFILE, &root, &pack_script, true),
    );
    // B's request goes while the run would be going: once its script has
    // started, or at once when the run was refused.
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let mut run_response = None;
    while run_response.is_none() && !started("/pack-started") {
        if std::time::Instant::now() > deadline {
            world.fail("the pack's run neither started nor answered");
        }
        run_response = host.take_response(run);
        thread::sleep(Duration::from_millis(100));
    }
    let b_script = format!(
        "try {{ await browser.goto({url:?}, {{ timeout: 10000 }}); }} catch (_) {{}}\nreturn 'sent';\n",
        url = format!("http://127.0.0.1:{}/", ice.tcp_port),
    );
    let b_run = host.call(
        "sessionEvalScript",
        session_eval_params(&b, PROFILE, &root, &b_script, false),
    );
    world.check(
        b_run["result"]["result"] == "sent",
        format!("the other instance's script ran: {b_run}"),
    );
    // Chromium may retry a dropped connection once; let it settle.
    thread::sleep(Duration::from_secs(2));
    let after_b = ice.connections();
    world.check(
        after_b >= 1,
        "the other instance's request reached the fixture (the session admitted it)",
    );
    let run_response = run_response.unwrap_or_else(|| host.response(run, Duration::from_secs(120)));
    // Late packets of a run that went on have time to arrive.
    thread::sleep(Duration::from_secs(2));
    world.log(format!(
        "pack run={run_response}\nice fixture: datagrams={} connections={} (after B: {after_b})",
        ice.datagrams(),
        ice.connections()
    ));
    world.check(
        is_profile_busy(&run_response),
        format!(
            "a pack's run must be refused while another instance shares the profile: {run_response}"
        ),
    );
    world.check(
        !started("/pack-started"),
        "the refused run's script must not have started",
    );
    world.check(
        ice.datagrams() == 0 && ice.connections() == after_b,
        format!(
            "the pack's page reached the ICE fixture: {} datagram(s), {} connection(s) after \
             the other instance's {after_b}",
            ice.datagrams(),
            ice.connections()
        ),
    );

    // 2. No instance opens on a profile while a run holds its session.
    let c = opened_instance(
        &world,
        &host.call("sessionOpen", session_open_params(&solo_root)),
    );
    let solo_script = format!(
        "await browser.goto({started:?});\n\
         await new Promise(resolve => setTimeout(resolve, 8000));\n\
         return await browser.evaluate('document.title');\n",
        started = format!("{shop}/solo-started"),
    );
    let solo_run = host.send(
        "sessionEvalScript",
        session_eval_params(&c, solo, &solo_root, &solo_script, true),
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    while !started("/solo-started") {
        if std::time::Instant::now() > deadline {
            world.fail("the solo pack's run did not start");
        }
        if let Some(response) = host.take_response(solo_run) {
            world.fail(format!(
                "the solo pack's run ended before it started: {response}"
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
    let during = host.call("sessionOpen", session_open_params(&solo_root));
    world.check(
        is_profile_busy(&during),
        format!("no instance may open on a profile while a pack's run holds it: {during}"),
    );
    let solo_response = host.response(solo_run, Duration::from_secs(120));
    world.check(
        solo_response["result"]["result"] == "Example Shop"
            && solo_response["result"]["error"].is_null(),
        format!("the pack's run ends normally: {solo_response}"),
    );
    let after = host.call("sessionOpen", session_open_params(&solo_root));
    opened_instance(&world, &after);
}

/// SP5 (`specs/Browser-Automation/Browser-Command.md` § "Site packs",
/// "Confinement in the host" and "Durable instances"): the confinement of a
/// pack's run lasts until what the run started has ended. On a durable
/// instance, whose page outlives each command, a pack's script schedules a
/// delayed fetch, starts a dedicated worker that fetches later and registers
/// a service worker whose install fetches later, all aimed at the
/// undeclared host, and returns at once. After the run reports success the
/// undeclared host receives nothing, and the next command finds the page on
/// `about:blank`. The control: the same delayed fetch to the pack's declared
/// host, left behind by a command that is not a pack's run, does arrive, so
/// the wait is long enough to see a request that outlives its command.
#[test]
fn pack_policy_outlives_timers_and_workers_left_by_the_run() {
    let world = World::new("pack_policy_outlives_timers_and_workers_left_by_the_run");
    require_automation_host(&world);
    let sites = Sites::start();
    let (shop, other) = (sites.shop_url(), sites.other_url());
    let script = format!(
        r#"
const SHOP = {shop:?}, OTHER = {other:?};
await browser.goto(SHOP + '/');
return await browser.evaluate(
  '(() => {{ setTimeout(() => fetch(' + JSON.stringify(OTHER + '/via-late-timer') +
  ', {{ mode: "no-cors" }}).catch(() => undefined), {LATE_MS}); ' +
  'new Worker("/late-worker.js"); ' +
  'return navigator.serviceWorker.register("/late-sw.js")' +
  '.then(r => "registered " + r.scope, e => "failed: " + e); }})()');
"#
    );
    let src = world.tmp.path().join("workspace/tools").join(EXTENSION);
    write_pack(&src, &sites, "leave-running", &script);
    world.install_pack(&src);
    let gate = world.run_pack("raise the approval", "shop", "leave-running");
    world.check(
        !gate.status.success(),
        "the unreviewed pack waits for approval",
    );
    let requests = world.site_pack_requests();
    world.check(requests.len() == 1, "one approval request");
    world.person_approves(&requests[0].0);

    let created = world.run_ah(
        "instance new",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            PROFILE,
            "--name",
            "durable",
            "--idle-timeout",
            "0",
        ],
    );
    world.check(
        created.status.success(),
        format!("a durable instance is created: {}", stderr_of(&created)),
    );

    let output = world.run_ah(
        "the pack's run",
        &[
            "browser",
            "run-script",
            "--pack",
            "shop",
            "leave-running",
            "--instance",
            "durable",
            "--json",
            "--timeout",
            "60",
        ],
    );
    let envelope = world.json_stdout(&output);
    world.check(
        output.status.success(),
        format!("the pack's run reports success: {envelope}"),
    );
    world.check(
        envelope["result"]["payload"]
            .as_str()
            .unwrap_or_default()
            .starts_with("registered"),
        format!(
            "the run registered its service worker before it returned: {}",
            envelope["result"]["payload"]
        ),
    );

    // Everything the run left behind has had its time, with room to spare.
    thread::sleep(Duration::from_millis(LATE_MS * 2 + 2_000));
    let targets = sites.other.targets.lock().unwrap().clone();
    world.log(format!("undeclared host targets={targets:?}"));
    world.check(
        sites.other.connections() == 0,
        format!(
            "nothing the pack's run left running reached the undeclared host after the run \
             (targets: {targets:?})"
        ),
    );

    let page = world.run_ah(
        "the next command",
        &[
            "browser",
            "eval",
            "--instance",
            "durable",
            "--json",
            "--js",
            "location.href",
        ],
    );
    let page = world.json_stdout(&page);
    world.check(
        page.to_string().contains("about:blank") && !page.to_string().contains("shop.localhost"),
        format!("the next command after the pack's run starts on about:blank: {page}"),
    );

    // The control: a non-pack command's delayed fetch to the declared host
    // outlives its command and arrives.
    let control = world.run_ah(
        "the control",
        &[
            "browser",
            "eval",
            "--instance",
            "durable",
            "--json",
            "--url",
            &format!("{shop}/"),
            "--js",
            &format!(
                "setTimeout(() => fetch('/control-after-return').catch(() => undefined), {LATE_MS}), \
                 'scheduled'"
            ),
        ],
    );
    world.check(
        control.status.success(),
        format!("the control command runs: {}", stderr_of(&control)),
    );
    thread::sleep(Duration::from_millis(LATE_MS * 2 + 2_000));
    let shop_targets = sites.shop.targets.lock().unwrap().clone();
    world.log(format!("declared host targets={shop_targets:?}"));
    world.check(
        shop_targets.iter().any(|target| target == "/control-after-return"),
        format!(
            "a non-pack command's delayed fetch reaches the declared host after the command \
             returned (targets: {shop_targets:?})"
        ),
    );
    world.check(
        sites.other.connections() == 0,
        "the undeclared host still received nothing",
    );
}
