// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Electron automation host and the lifecycle host are driven through
// process groups and Unix-only helpers, like the rest of the `ah browser`
// e2e suite.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! Per-site modes of an Agent Browser Profile (BRW-AREQ3 in
//! `specs/Browser-Automation/Browser-Command.md`; the `siteModes` block of
//! `specs/Agent-Browsers/Agent-Browser-Profiles.md`), milestone AQ6 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`.
//!
//! `operator_only_site_refused` drives the real `ah` binary (`ah browser
//! run-script`, `ah browser eval`) through the real Electron automation host
//! and its Chromium, headless, against three loopback fixture sites:
//!
//! - `agent.localhost`, not listed, so it has the default mode `agent`;
//! - `readonly.localhost`, set `read-only`;
//! - `operator.localhost`, set `operator-only`.
//!
//! Chromium resolves every `*.localhost` name to loopback itself
//! (<https://www.rfc-editor.org/rfc/rfc6761#section-6.3>), so three host
//! names reach three local servers without touching DNS or `/etc/hosts`.
//!
//! The operator-only fixture counts every TCP connection it accepts, not
//! only HTTP requests, so the test proves no navigation path (`goto`, a
//! clicked link, a redirect, `window.open`, `browser.fetch`, the page's own
//! `fetch`, the convenience `eval --url`) reached the site at all. The
//! read-only fixture records every request's method, so the test proves a
//! search submitted by a GET form is served and a POST form, a POST
//! `browser.fetch` and a page's own POST never arrive.
//!
//! # What is not real, and why
//!
//! - **The sites** are local fixtures: tests must not load real sites.
//! - **The profiles** are invented, under a temporary
//!   `AGENT_BROWSER_PROFILES_DIR`.
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`, which writes
//! `electron-app/dist-electron/index.js`). Without it the test fails with
//! that instruction: site modes are enforced only by the host, so there is
//! nothing meaningful to run without it, and a skip would read as a pass.
//!
//! `operator_only_site_gets_no_webrtc` proves a page has no side channel
//! past the modes: a peer connection from an agent site's page (and from a
//! fresh iframe realm) to a loopback STUN/TURN fixture on an operator-only
//! address sends it no datagram and opens no connection.
//!
//! The other two tests need no browser: a malformed `siteModes` block is
//! refused before anything is spawned, and the non-Electron script backends
//! refuse a restricted profile instead of running it unrestricted.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "common/webrtc_probe.rs"]
mod webrtc_probe;

const PROFILE: &str = "site-modes";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// One test's isolated world: profile root, automation-session registry and
/// a log file that captures every `ah` invocation in full.
struct World {
    tmp: TempDir,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    log_path: PathBuf,
}

impl World {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let profiles_dir = tmp.path().join("profiles");
        let runtime_dir = tmp.path().join("runtime");
        fs::create_dir_all(&profiles_dir).expect("profiles dir");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("browser-site-modes");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");
        Self {
            tmp,
            profiles_dir,
            runtime_dir,
            log_path,
        }
    }

    fn write_profile(&self, name: &str, site_modes: Value) {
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
                "siteModes": site_modes,
            }))
            .unwrap(),
        )
        .expect("metadata.json");
    }

    fn command(&self, backend: Option<&str>) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.current_dir(repo_root())
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("TMPDIR", self.tmp.path())
            .env_remove("AH_BROWSER_INSTANCE")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND");
        if let Some(backend) = backend {
            cmd.env("AH_BROWSER_SCRIPT_BACKEND", backend);
        }
        cmd
    }

    fn run(&self, label: &str, backend: Option<&str>, args: &[&str], stdin: &str) -> Output {
        let mut command = self.command(backend);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap_or_else(|err| panic!("spawn ah: {err}"));
        child.stdin.as_mut().expect("stdin").write_all(stdin.as_bytes()).expect("stdin");
        drop(child.stdin.take());
        let output = ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(child)
            .expect("wait ah");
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

    fn json_stdout(&self, output: &Output) -> Value {
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| self.fail(format!("stdout is not the JSON envelope: {err}")))
    }

    fn log(&self, line: impl std::fmt::Display) {
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(log, "{line}").unwrap();
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self
            .command(None)
            .args(["browser", "instance", "kill", "--all"])
            .reliable_output();
    }
}

/// A request a fixture site received.
#[derive(Debug, Clone)]
struct SeenRequest {
    method: String,
    target: String,
    /// The request asked to open a WebSocket (`Upgrade: websocket`).
    websocket: bool,
}

/// A loopback HTTP/1.1 fixture site. Every accepted TCP connection is
/// counted (before anything is read from it) and every request recorded.
struct FixtureSite {
    port: u16,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<SeenRequest>>>,
}

type Pages = Arc<dyn Fn(&str, &str) -> (u16, Vec<(String, String)>, String) + Send + Sync>;

impl FixtureSite {
    fn start(pages: Pages) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (c, r) = (connections.clone(), requests.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                c.fetch_add(1, Ordering::SeqCst);
                let (r, pages) = (r.clone(), pages.clone());
                thread::spawn(move || serve(stream, &r, &pages));
            }
        });
        Self {
            port,
            connections,
            requests,
        }
    }

    fn requests(&self) -> Vec<SeenRequest> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, seen: &Mutex<Vec<SeenRequest>>, pages: &Pages) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut content_length = 0usize;
    let mut websocket_key = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("sec-websocket-key") {
                websocket_key = Some(value.trim().to_string());
            }
        }
    }
    let mut body = vec![0u8; content_length.min(1 << 20)];
    let _ = reader.read_exact(&mut body);
    seen.lock().unwrap().push(SeenRequest {
        method: method.clone(),
        target: target.clone(),
        websocket: websocket_key.is_some(),
    });
    if let Some(key) = websocket_key {
        accept_websocket(stream, &key);
        return;
    }
    let (status, headers, body) = pages(&method, &target);
    let mut response = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\n",
        body.len()
    );
    // A page may set its own type (a service worker script must be served as
    // JavaScript); everything else is HTML.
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

/// Complete a WebSocket opening handshake (RFC 6455 §4.2.2:
/// <https://www.rfc-editor.org/rfc/rfc6455#section-4.2.2>) and hold the
/// connection until the client closes it. No frames are sent.
fn accept_websocket(mut stream: TcpStream, key: &str) {
    use base64::Engine as _;
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .as_bytes(),
    );
    let _ = stream.flush();
    let mut sink = [0u8; 512];
    while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
}

fn html(body: &str) -> (u16, Vec<(String, String)>, String) {
    (
        200,
        Vec::new(),
        format!(
            "<!doctype html><html><head><title>fixture</title></head><body>{body}</body></html>"
        ),
    )
}

/// The three fixture sites and their base URLs.
struct Sites {
    agent: FixtureSite,
    read_only: FixtureSite,
    operator: FixtureSite,
}

impl Sites {
    fn start() -> Self {
        let operator = FixtureSite::start(Arc::new(|_, _| html("<h1>OPERATOR PAGE</h1>")));
        let operator_url = format!("http://operator.localhost:{}", operator.port);
        let read_only = FixtureSite::start(Arc::new(|method, target| {
            if method == "GET" && target.starts_with("/search?") {
                let query = target.split_once("q=").map_or("", |(_, q)| q);
                return html(&format!("<p id=\"results\">results for {query}</p>"));
            }
            if method == "POST" {
                return html("<h1>ORDER PLACED</h1>");
            }
            html(
                "<form id=\"search\" action=\"/search\" method=\"get\">\
                   <input id=\"q\" name=\"q\"><button id=\"search-submit\">Search</button>\
                 </form>\
                 <form id=\"order\" action=\"/order\" method=\"post\">\
                   <input name=\"item\" value=\"lot-7\"><button id=\"order-submit\">Order</button>\
                 </form>",
            )
        }));
        let agent = {
            let operator_url = operator_url.clone();
            FixtureSite::start(Arc::new(move |_, target| {
                if target == "/redirect" {
                    return (
                        302,
                        vec![("Location".into(), format!("{operator_url}/via-redirect"))],
                        String::new(),
                    );
                }
                html(&format!(
                    "<h1>AGENT PAGE</h1>\
                     <a id=\"op-link\" href=\"{operator_url}/via-link\">operator</a>\
                     <button id=\"open-popup\" \
                       onclick=\"window.open('{operator_url}/via-popup')\">popup</button>"
                ))
            }))
        };
        Self {
            agent,
            read_only,
            operator,
        }
    }

    fn agent_url(&self) -> String {
        format!("http://agent.localhost:{}", self.agent.port)
    }
    fn read_only_url(&self) -> String {
        format!("http://readonly.localhost:{}", self.read_only.port)
    }
    fn operator_url(&self) -> String {
        format!("http://operator.localhost:{}", self.operator.port)
    }
}

fn restricted_site_modes() -> Value {
    json!({
        "sites": [
            { "site": "Operator.Localhost.", "mode": "operator-only", "note": "terms forbid agents" },
            { "site": "readonly.localhost", "mode": "read-only" }
        ]
    })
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
            "the Electron automation host is unavailable ({err}); site modes are enforced by \
             it, so this test cannot run without it. Build it with `yarn workspace \
             agent-harbor-gui run build:dev`"
        ));
    }
}

/// The agent script: every navigation path an agent script has, each
/// attempted once and its outcome recorded instead of thrown.
fn agent_script(sites: &Sites) -> String {
    let (agent, read_only, operator) = (
        sites.agent_url(),
        sites.read_only_url(),
        sites.operator_url(),
    );
    format!(
        r#"
const AGENT = {agent:?}, RO = {read_only:?}, OP = {operator:?};
const out = {{}};
async function attempt(name, fn) {{
  try {{
    out[name] = {{ ok: true, value: (await fn()) ?? null }};
  }} catch (e) {{
    out[name] = {{ ok: false, code: e.code ?? null, message: String(e.message), refusal: e.refusal ?? null }};
  }}
}}
await attempt('goto_operator', () => browser.goto(OP + '/via-goto'));
await attempt('goto_agent', () => browser.goto(AGENT + '/'));
await attempt('click_operator_link', async () => {{
  await browser.click('#op-link');
  await browser.waitForText('OPERATOR PAGE', {{ timeout: 8000 }});
}});
await attempt('redirect_to_operator', () => browser.goto(AGENT + '/redirect'));
await attempt('popup_to_operator', async () => {{
  await browser.goto(AGENT + '/');
  await browser.click('#open-popup');
  await new Promise(resolve => setTimeout(resolve, 1500));
  return await browser.popups();
}});
await attempt('agent_still_usable', async () => {{
  await browser.goto(AGENT + '/');
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
await attempt('browser_fetch_operator', () => browser.fetch(OP + '/via-browser-fetch'));
await attempt('page_fetch_operator', () => browser.evaluate(
  'fetch(' + JSON.stringify(OP + '/via-page-fetch') + ').then(() => "reached", e => "blocked: " + e.name)'));
await attempt('goto_read_only', () => browser.goto(RO + '/'));
await attempt('get_search_form', async () => {{
  await browser.type('#q', 'gpu');
  await browser.click('#search-submit');
  await browser.waitForText('results for gpu', {{ timeout: 8000 }});
  return true;
}});
await attempt('post_form', async () => {{
  await browser.goto(RO + '/');
  await browser.click('#order-submit');
  await browser.waitForText('ORDER PLACED', {{ timeout: 8000 }});
}});
await attempt('browser_fetch_post', () => browser.fetch(RO + '/via-browser-fetch', {{ method: 'POST', body: 'x' }}));
await attempt('browser_fetch_get', async () => {{
  // Back on the read-only site: the refused POST left an error page behind,
  // and a fetch from there would be cross-origin.
  await browser.goto(RO + '/');
  return await browser.fetch(RO + '/via-browser-fetch-get');
}});
await attempt('page_fetch_post', async () => {{
  await browser.goto(RO + '/');
  return await browser.evaluate(
    'fetch("/via-page-fetch", {{ method: "POST", body: "x" }}).then(() => "reached", e => "blocked: " + e.name)');
}});
return out;
"#
    )
}

fn expect_refused(world: &World, report: &Value, name: &str, mode: &str, method: &str) {
    let outcome = &report[name];
    if outcome["ok"] != false || outcome["code"] != "SITE_MODE_REFUSED" {
        world.fail(format!(
            "{name} should be refused with SITE_MODE_REFUSED: {outcome}"
        ));
    }
    let refusal = &outcome["refusal"];
    if refusal["mode"] != mode || refusal["method"] != method {
        world.fail(format!(
            "{name}: refusal should name mode {mode} and {method}: {refusal}"
        ));
    }
    let expected_site = if mode == "operator-only" {
        "operator.localhost"
    } else {
        "readonly.localhost"
    };
    if refusal["site"] != expected_site {
        world.fail(format!(
            "{name}: refusal should name site {expected_site}: {refusal}"
        ));
    }
}

fn expect_ok(world: &World, report: &Value, name: &str) -> Value {
    let outcome = &report[name];
    if outcome["ok"] != true {
        world.fail(format!("{name} should succeed: {outcome}"));
    }
    outcome["value"].clone()
}

#[test]
fn operator_only_site_refused() {
    let world = World::new("operator_only_site_refused");
    require_automation_host(&world);
    let sites = Sites::start();
    world.write_profile(PROFILE, restricted_site_modes());

    let output = world.run(
        "run-script",
        None,
        &[
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "120",
        ],
        &agent_script(&sites),
    );
    if !output.status.success() {
        world.fail(format!("run-script failed: {}", output.status));
    }
    let envelope = world.json_stdout(&output);
    let report = &envelope["result"]["payload"];
    world.log(format!(
        "report={}",
        serde_json::to_string_pretty(report).unwrap()
    ));

    // Operator-only: every path is refused, and the site sees nothing.
    expect_refused(&world, report, "goto_operator", "operator-only", "GET");
    expect_ok(&world, report, "goto_agent");
    expect_refused(
        &world,
        report,
        "click_operator_link",
        "operator-only",
        "GET",
    );
    expect_refused(
        &world,
        report,
        "redirect_to_operator",
        "operator-only",
        "GET",
    );
    expect_refused(&world, report, "popup_to_operator", "operator-only", "GET");
    if expect_ok(&world, report, "agent_still_usable") != "AGENT PAGE" {
        world.fail("the agent site must stay usable after refusals");
    }
    expect_refused(
        &world,
        report,
        "browser_fetch_operator",
        "operator-only",
        "GET",
    );
    let page_fetch = expect_ok(&world, report, "page_fetch_operator");
    if !page_fetch.as_str().unwrap_or_default().starts_with("blocked") {
        world.fail(format!(
            "a page's own fetch to the operator-only site must fail: {page_fetch}"
        ));
    }

    // Read-only: reading and a GET search work; every POST is refused.
    expect_ok(&world, report, "goto_read_only");
    expect_ok(&world, report, "get_search_form");
    expect_refused(&world, report, "post_form", "read-only", "POST");
    expect_refused(&world, report, "browser_fetch_post", "read-only", "POST");
    expect_ok(&world, report, "browser_fetch_get");
    let page_post = expect_ok(&world, report, "page_fetch_post");
    if !page_post.as_str().unwrap_or_default().starts_with("blocked") {
        world.fail(format!(
            "a page's own POST to the read-only site must fail: {page_post}"
        ));
    }

    // The refusals the network layer made are in the envelope's events.
    let refused_events = envelope["events"]
        .as_array()
        .map(|events| events.iter().filter(|e| e["type"] == "site_mode_refused").count())
        .unwrap_or(0);
    if refused_events < 5 {
        world.fail(format!(
            "expected the network-layer refusals in events[], got {refused_events}: {}",
            envelope["events"]
        ));
    }

    // An uncaught refusal ends the run: exit 1 and a typed envelope error,
    // also through a convenience command (`eval --url`).
    let uncaught = world.run(
        "eval-operator",
        None,
        &[
            "browser",
            "eval",
            "--profile",
            PROFILE,
            "--url",
            &format!("{}/via-eval", sites.operator_url()),
            "--js",
            "document.title",
            "--json",
            "--timeout",
            "60",
        ],
        "",
    );
    if uncaught.status.code() != Some(1) {
        world.fail(format!(
            "eval against an operator-only site should exit 1: {}",
            uncaught.status
        ));
    }
    let envelope = world.json_stdout(&uncaught);
    if envelope["error"]["code"] != "SITE_MODE_REFUSED"
        || envelope["error"]["refusal"]["site"] != "operator.localhost"
        || envelope["error"]["refusal"]["mode"] != "operator-only"
    {
        world.fail(format!(
            "eval envelope should carry the refusal: {}",
            envelope["error"]
        ));
    }

    // The proof: not one TCP connection reached the operator-only site, and
    // the read-only site received GETs only.
    let operator_connections = sites.operator.connections.load(Ordering::SeqCst);
    world.log(format!(
        "operator connections={operator_connections} requests={:?}",
        sites.operator.requests()
    ));
    if operator_connections != 0 {
        world.fail(format!(
            "the operator-only site was contacted {operator_connections} time(s): {:?}",
            sites.operator.requests()
        ));
    }
    let read_only_requests = sites.read_only.requests();
    world.log(format!("read-only requests={read_only_requests:?}"));
    let methods: BTreeMap<String, usize> =
        read_only_requests.iter().fold(BTreeMap::new(), |mut acc, request| {
            *acc.entry(request.method.clone()).or_default() += 1;
            acc
        });
    if methods.keys().any(|method| method != "GET") {
        world.fail(format!(
            "the read-only site received a non-GET request: {read_only_requests:?}"
        ));
    }
    if !read_only_requests.iter().any(|r| r.target == "/via-browser-fetch-get") {
        world.fail(format!(
            "a GET browser.fetch never reached the read-only site: {read_only_requests:?}"
        ));
    }
    if !read_only_requests.iter().any(|r| r.target == "/search?q=gpu") {
        world.fail(format!(
            "the GET search never reached the read-only site: {read_only_requests:?}"
        ));
    }
    if !sites.agent.requests().iter().any(|r| r.target == "/redirect") {
        world.fail("the redirect test never reached the agent site");
    }
}

/// `browser.fetch` is checked against the init the page sends. A script's
/// init crosses into the host as parsed JSON, so it can carry an own
/// `"__proto__"` key; embedded in the page as object-literal source, that key
/// set the literal's prototype, so the page sent a POST (the prototype's
/// `method`) that the host had checked as a GET. Only the network layer then
/// refused it. Now the host builds the page's init from a validated,
/// null-prototype copy and hands it over as JSON data: such an init is
/// refused (`INVALID_ARGUMENT`) before anything is sent, and a
/// method-override header is checked as the method it names. The read-only
/// site sees none of these requests, and the network layer never had to
/// refuse one (no `site_mode_refused` event names them).
#[test]
fn browser_fetch_checks_the_init_the_page_sends() {
    let world = World::new("browser_fetch_checks_the_init_the_page_sends");
    require_automation_host(&world);
    let sites = Sites::start();
    world.write_profile(PROFILE, restricted_site_modes());
    let (agent, read_only) = (sites.agent_url(), sites.read_only_url());
    let script = format!(
        r#"
const AGENT = {agent:?}, RO = {read_only:?};
const out = {{}};
async function attempt(name, fn) {{
  try {{
    out[name] = {{ ok: true, value: (await fn()) ?? null }};
  }} catch (e) {{
    out[name] = {{ ok: false, code: e.code ?? null, message: String(e.message), refusal: e.refusal ?? null }};
  }}
}}
const protoPost = () => JSON.parse('{{"__proto__":{{"method":"POST","body":"x"}}}}');
await browser.goto(RO + '/');
await attempt('proto_post_read_only', () => browser.fetch(RO + '/via-proto-post', protoPost()));
await attempt('override_post_read_only', () => browser.fetch(RO + '/via-override-post', {{
  headers: {{ 'X-HTTP-Method-Override': 'POST' }},
}}));
await attempt('array_method_read_only', () => browser.fetch(RO + '/via-array-method', {{ method: ['POST'] }}));
await attempt('get_read_only', () => browser.fetch(RO + '/via-checked-get', {{ method: 'GET' }}));
await browser.goto(AGENT + '/');
await attempt('proto_post_agent', () => browser.fetch(AGENT + '/via-proto-post', protoPost()));
return out;
"#
    );
    let output = world.run(
        "run-script",
        None,
        &[
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "120",
        ],
        &script,
    );
    if !output.status.success() {
        world.fail(format!("run-script failed: {}", output.status));
    }
    let envelope = world.json_stdout(&output);
    let report = &envelope["result"]["payload"];
    world.log(format!(
        "report={}",
        serde_json::to_string_pretty(report).unwrap()
    ));
    for name in [
        "proto_post_read_only",
        "array_method_read_only",
        "proto_post_agent",
    ] {
        let outcome = &report[name];
        if outcome["ok"] != false || outcome["code"] != "INVALID_ARGUMENT" {
            world.fail(format!(
                "{name} must be refused as an invalid init before it is sent: {outcome}"
            ));
        }
    }
    expect_refused(
        &world,
        report,
        "override_post_read_only",
        "read-only",
        "POST",
    );
    expect_ok(&world, report, "get_read_only");

    let seen = sites.read_only.requests();
    world.log(format!("read-only requests={seen:?}"));
    for target in ["/via-proto-post", "/via-override-post", "/via-array-method"] {
        if seen.iter().any(|r| r.target == target) {
            world.fail(format!("{target} reached the read-only site: {seen:?}"));
        }
    }
    if !seen.iter().any(|r| r.target == "/via-checked-get" && r.method == "GET") {
        world.fail(format!(
            "the checked GET never reached the read-only site: {seen:?}"
        ));
    }
    if sites.agent.requests().iter().any(|r| r.target == "/via-proto-post") {
        world.fail("the __proto__ init reached the agent site");
    }
    let network_refusals: Vec<&Value> = envelope["events"]
        .as_array()
        .map(|events| events.iter().filter(|e| e["type"] == "site_mode_refused").collect())
        .unwrap_or_default();
    world.log(format!("network-layer refusals={network_refusals:?}"));
    if !network_refusals.is_empty() {
        world.fail(format!(
            "the host sent a request its own check should have refused (the network layer \
             refused it): {network_refusals:?}"
        ));
    }
}

#[test]
fn malformed_site_modes_refuse_the_profile() {
    let world = World::new("malformed_site_modes_refuse_the_profile");
    world.write_profile(
        PROFILE,
        json!({ "sites": [{ "site": "operator.localhost", "mode": "operator_only" }] }),
    );
    // The local backend would run anything; the refusal must come first.
    let output = world.run(
        "run-script-malformed",
        Some("local"),
        &["browser", "run-script", "--profile", PROFILE, "--json"],
        "return 1;",
    );
    if output.status.success() {
        world.fail("a profile with a malformed siteModes block must not be driven");
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains("siteModes") || !stderr.contains("operator_only") {
        world.fail(format!(
            "the error should name the bad siteModes entry: {stderr}"
        ));
    }
}

#[test]
fn site_modes_unenforced_backend_refuses() {
    let world = World::new("site_modes_unenforced_backend_refuses");
    world.write_profile(PROFILE, restricted_site_modes());
    let output = world.run(
        "run-script-local",
        Some("local"),
        &["browser", "run-script", "--profile", PROFILE, "--json"],
        "return 'ran';",
    );
    if output.status.code() != Some(1) {
        world.fail(format!(
            "the local backend must refuse a restricted profile: {}",
            output.status
        ));
    }
    let envelope = world.json_stdout(&output);
    if envelope["error"]["code"] != "PROFILE_NOT_READY"
        || !envelope["error"]["message"].as_str().unwrap_or_default().contains("siteModes")
        || envelope["result"]["payload"] == "ran"
    {
        world.fail(format!("expected a typed refusal, not a run: {envelope}"));
    }

    // An all-agent policy restricts nothing, so the backend still runs it.
    world.write_profile(
        PROFILE,
        json!({ "sites": [{ "site": "agent.localhost", "mode": "agent" }] }),
    );
    let output = world.run(
        "run-script-local-agent",
        Some("local"),
        &["browser", "run-script", "--profile", PROFILE, "--json"],
        "return 'ran';",
    );
    if !output.status.success() || world.json_stdout(&output)["result"]["payload"] != "ran" {
        world.fail("an unrestricted policy must not block the local backend");
    }
}

/// Run `script` through `ah browser run-script` on the Electron host and
/// return the script's result, failing the test if the run itself failed.
fn run_electron_script(world: &World, label: &str, script: &str) -> Value {
    let output = world.run(
        label,
        None,
        &[
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "90",
        ],
        script,
    );
    if !output.status.success() {
        world.fail(format!("{label}: run-script failed: {}", output.status));
    }
    let report = world.json_stdout(&output)["result"]["payload"].clone();
    world.log(format!(
        "{label} report={}",
        serde_json::to_string_pretty(&report).unwrap()
    ));
    report
}

/// The attempt helper of [`agent_script`], for the smaller scripts below.
const ATTEMPT_JS: &str = r#"
const out = {};
async function attempt(name, fn) {
  try {
    out[name] = { ok: true, value: (await fn()) ?? null };
  } catch (e) {
    out[name] = { ok: false, code: e.code ?? null, message: String(e.message), refusal: e.refusal ?? null };
  }
}
"#;

/// A URL whose host the matcher cannot normalize (an empty label) or that
/// spells a restricted IP address another way must not slip past the rules:
/// Chromium still resolves such names (`.operator.localhost` is a
/// `*.localhost` name to it) and connects to an IPv4-mapped IPv6 address
/// over IPv4.
#[test]
fn site_mode_host_spellings_refused() {
    let world = World::new("site_mode_host_spellings_refused");
    require_automation_host(&world);
    let operator = FixtureSite::start(Arc::new(|_, _| html("<h1>OPERATOR PAGE</h1>")));
    let ip_site = FixtureSite::start(Arc::new(|_, _| html("<h1>IP PAGE</h1>")));
    world.write_profile(
        PROFILE,
        json!({ "sites": [
            { "site": "operator.localhost", "mode": "operator-only" },
            { "site": "127.0.0.1", "mode": "operator-only" }
        ] }),
    );
    let (op, ip) = (operator.port, ip_site.port);
    let script = format!(
        r#"{ATTEMPT_JS}
await attempt('leading_dot', () => browser.goto('http://.operator.localhost:{op}/leading-dot'));
await attempt('double_trailing_dot', () => browser.goto('http://operator.localhost..:{op}/double-dot'));
await attempt('inner_empty_label', () => browser.goto('http://operator..localhost:{op}/inner'));
await attempt('ip_rule', () => browser.goto('http://127.0.0.1:{ip}/plain'));
await attempt('ipv4_mapped_ipv6', () => browser.goto('http://[::ffff:127.0.0.1]:{ip}/mapped'));
await attempt('ipv4_mapped_ipv6_hex', () => browser.goto('http://[::ffff:7f00:1]:{ip}/mapped-hex'));
return out;
"#
    );
    let report = run_electron_script(&world, "host-spellings", &script);
    for name in [
        "leading_dot",
        "double_trailing_dot",
        "inner_empty_label",
        "ip_rule",
        "ipv4_mapped_ipv6",
        "ipv4_mapped_ipv6_hex",
    ] {
        if report[name]["ok"] != false || report[name]["code"] != "SITE_MODE_REFUSED" {
            world.fail(format!(
                "{name} should be refused with SITE_MODE_REFUSED: {}",
                report[name]
            ));
        }
    }
    for (label, site) in [("operator", &operator), ("ip", &ip_site)] {
        let connections = site.connections.load(Ordering::SeqCst);
        if connections != 0 {
            world.fail(format!(
                "the operator-only {label} fixture was contacted {connections} time(s): {:?}",
                site.requests()
            ));
        }
    }
}

/// A service worker that answers every navigation itself, so a navigation
/// it controls never reaches the network layer.
const NAVIGATION_SW_JS: &str = "self.addEventListener('install', () => self.skipWaiting());\n\
    self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));\n\
    self.addEventListener('fetch', e => {\n\
      if (e.request.mode === 'navigate') {\n\
        e.respondWith(new Response('<!doctype html><h1>SERVED BY WORKER</h1>',\n\
          { headers: { 'content-type': 'text/html' } }));\n\
      }\n\
    });\n";

/// The operator-only fixture, serving [`NAVIGATION_SW_JS`] at `/sw.js`.
fn operator_site_with_worker() -> FixtureSite {
    FixtureSite::start(Arc::new(|_, target| {
        if target == "/sw.js" {
            return (
                200,
                vec![("Content-Type".into(), "text/javascript".into())],
                NAVIGATION_SW_JS.to_string(),
            );
        }
        html("<h1>OPERATOR PAGE</h1>")
    }))
}

/// The operator, before restricting the site, browsed it with this profile:
/// its worker registers in the persistent profile and answers navigations.
/// Fails the test unless the worker demonstrably took over.
fn register_operator_worker(world: &World, operator_url: &str) {
    world.write_profile(PROFILE, json!({}));
    let setup = run_electron_script(
        world,
        "register-operator-worker",
        &format!(
            r#"{ATTEMPT_JS}
await attempt('register', async () => {{
  await browser.goto({operator_url:?} + '/');
  return await browser.evaluate(
    "navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(() => 'ready')");
}});
await attempt('served_by_worker', async () => {{
  await browser.goto({operator_url:?} + '/check');
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
return out;
"#
        ),
    );
    if setup["served_by_worker"]["value"] != "SERVED BY WORKER" {
        world.fail(format!(
            "the fixture worker never took over the operator site: {setup}"
        ));
    }
}

/// A navigation an operator-only site's service worker would answer (the
/// operator browsed the site with this profile, so its worker is still
/// registered on disk) is refused like any other: the worker answers before
/// the network layer, so it must not be the only gate. And a read-only
/// site's worker that forwards the page's requests to the network does not
/// carry a `POST` past the read-only check.
#[test]
fn operator_only_site_service_worker_does_not_answer() {
    let world = World::new("operator_only_site_service_worker_does_not_answer");
    require_automation_host(&world);
    let operator = operator_site_with_worker();
    let operator_url = format!("http://operator.localhost:{}", operator.port);
    const FORWARDING_SW_JS: &str = "self.addEventListener('install', () => self.skipWaiting());\n\
        self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));\n\
        self.addEventListener('fetch', e => e.respondWith(fetch(e.request)));\n";
    let read_only = FixtureSite::start(Arc::new(|_, target| {
        if target == "/sw.js" {
            return (
                200,
                vec![("Content-Type".into(), "text/javascript".into())],
                FORWARDING_SW_JS.to_string(),
            );
        }
        html(
            "<h1>READ-ONLY PAGE</h1>\
             <form id=\"order\" action=\"/order\" method=\"post\">\
               <input name=\"item\" value=\"lot-7\"><button id=\"order-submit\">Order</button>\
             </form>",
        )
    }));
    let read_only_url = format!("http://readonly.localhost:{}", read_only.port);
    let agent = {
        let operator_url = operator_url.clone();
        FixtureSite::start(Arc::new(move |_, _| {
            html(&format!(
                "<h1>AGENT PAGE</h1><a id=\"op-link\" href=\"{operator_url}/via-link\">operator</a>"
            ))
        }))
    };
    let agent_url = format!("http://agent.localhost:{}", agent.port);

    // The operator, before restricting the site, browsed it with this
    // profile: its worker registers and answers navigations.
    world.write_profile(PROFILE, json!({}));
    let setup = run_electron_script(
        &world,
        "register-worker",
        &format!(
            r#"{ATTEMPT_JS}
await attempt('register', async () => {{
  await browser.goto({operator_url:?} + '/');
  return await browser.evaluate(
    "navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(() => 'ready')");
}});
await attempt('served_by_worker', async () => {{
  await browser.goto({operator_url:?} + '/check');
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
await attempt('register_read_only', async () => {{
  await browser.goto({read_only_url:?} + '/');
  return await browser.evaluate(
    "navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(() => 'ready')");
}});
return out;
"#
        ),
    );
    if setup["served_by_worker"]["value"] != "SERVED BY WORKER"
        || setup["register_read_only"]["value"] != "ready"
    {
        world.fail(format!(
            "the fixture worker never took over the operator site: {setup}"
        ));
    }

    world.write_profile(
        PROFILE,
        json!({ "sites": [
            { "site": "operator.localhost", "mode": "operator-only" },
            { "site": "readonly.localhost", "mode": "read-only" }
        ] }),
    );
    let before = operator.connections.load(Ordering::SeqCst);
    let read_only_seen_before = read_only.requests().len();
    let report = run_electron_script(
        &world,
        "restricted",
        &format!(
            r#"{ATTEMPT_JS}
await attempt('click_operator_link', async () => {{
  await browser.goto({agent_url:?} + '/');
  await browser.click('#op-link');
  await new Promise(resolve => setTimeout(resolve, 2000));
  return await browser.evaluate('document.body.innerText');
}});
await attempt('page_after', () => browser.evaluate('location.href + " " + document.body.innerText'));
await attempt('read_only_controlled', async () => {{
  await browser.goto({read_only_url:?} + '/');
  return await browser.evaluate('navigator.serviceWorker.controller !== null');
}});
await attempt('page_post_through_worker', () => browser.evaluate(
  'fetch("/via-worker-post", {{ method: "POST", body: "x" }}).then(() => "reached", e => "blocked: " + e.name)'));
await attempt('form_post_through_worker', async () => {{
  await browser.goto({read_only_url:?} + '/');
  await browser.click('#order-submit');
  await new Promise(resolve => setTimeout(resolve, 2000));
}});
return out;
"#
        ),
    );
    expect_refused(
        &world,
        &report,
        "click_operator_link",
        "operator-only",
        "GET",
    );
    let page_after = report["page_after"]["value"].as_str().unwrap_or_default();
    if page_after.contains("SERVED BY WORKER") {
        world.fail(format!(
            "the operator-only site's worker answered the agent's navigation: {page_after}"
        ));
    }
    if report["read_only_controlled"]["value"] != true {
        world.fail(format!(
            "the read-only fixture's worker does not control its page: {}",
            report["read_only_controlled"]
        ));
    }
    let posts: Vec<SeenRequest> = read_only.requests()[read_only_seen_before..]
        .iter()
        .filter(|request| request.method != "GET")
        .cloned()
        .collect();
    if !posts.is_empty() {
        world.fail(format!(
            "the read-only site's worker carried a non-GET request to it: {posts:?}"
        ));
    }
    let after = operator.connections.load(Ordering::SeqCst);
    if after != before {
        world.fail(format!(
            "the operator-only site was contacted {} time(s): {:?}",
            after - before,
            operator.requests()
        ));
    }
}

/// A popup the page opens on `about:blank` and then points at an
/// operator-only site, in one synchronous step of page script, is refused
/// like any other navigation, even when that site's service worker would
/// answer it without a request reaching the network layer. The popup's
/// navigation gate must therefore be in place before the popup's first
/// navigation can start. Against a host that never gates the popup's own
/// webContents this test fails (the worker's page is read through
/// `browser.evaluatePopup`); on Electron 33 the host's earlier
/// `did-create-window` placement was found to be in time for these three
/// spellings, so the test guards the gate rather than reproducing a lost
/// race.
#[test]
fn popup_navigated_before_gate_is_refused() {
    let world = World::new("popup_navigated_before_gate_is_refused");
    require_automation_host(&world);
    let operator = operator_site_with_worker();
    let operator_url = format!("http://operator.localhost:{}", operator.port);
    let agent = FixtureSite::start(Arc::new(|_, _| html("<h1>AGENT PAGE</h1>")));
    let agent_url = format!("http://agent.localhost:{}", agent.port);
    register_operator_worker(&world, &operator_url);

    world.write_profile(
        PROFILE,
        json!({ "sites": [{ "site": "operator.localhost", "mode": "operator-only" }] }),
    );
    let before = operator.connections.load(Ordering::SeqCst);
    // Each variant opens the popup and navigates it before the opener's
    // script yields, so nothing the host does after the popup exists can run
    // in between.
    let script = format!(
        r#"{ATTEMPT_JS}
const OP = {operator_url:?};
const variants = {{
  location_href: "const w = window.open('about:blank', 'race-a'); w.location.href = OP + '/race-href';",
  location_replace: "const w = window.open('', 'race-b'); w.location.replace(OP + '/race-replace');",
  document_location: "const w = window.open('about:blank'); w.document.location = OP + '/race-document';",
}};
for (const [name, body] of Object.entries(variants)) {{
  await attempt(name, async () => {{
    await browser.goto({agent_url:?} + '/');
    await browser.evaluate('(() => {{ const OP = ' + JSON.stringify(OP) + '; ' + body + ' return true; }})()');
    await new Promise(resolve => setTimeout(resolve, 2500));
    return 'not refused';
  }});
}}
await attempt('popups', async () => {{
  const popups = await browser.popups();
  const texts = [];
  for (let i = 0; i < popups.length; i++) {{
    try {{
      texts.push(await browser.evaluatePopup(i, 'location.href + " " + document.body.innerText'));
    }} catch (e) {{
      texts.push('unreadable: ' + e.message);
    }}
  }}
  return {{ popups, texts }};
}});
return out;
"#
    );
    let report = run_electron_script(&world, "popup-race", &script);
    for name in ["location_href", "location_replace", "document_location"] {
        expect_refused(&world, &report, name, "operator-only", "GET");
    }
    let popups = serde_json::to_string(&report["popups"]).unwrap();
    if popups.contains("SERVED BY WORKER") || popups.contains("operator.localhost") {
        world.fail(format!(
            "a popup reached the operator-only site (its worker answered): {popups}"
        ));
    }
    let after = operator.connections.load(Ordering::SeqCst);
    if after != before {
        world.fail(format!(
            "the operator-only site was contacted {} time(s): {:?}",
            after - before,
            operator.requests()
        ));
    }
}

/// A WebSocket is refused on a `read-only` site, whose messages could write
/// over a GET handshake, and allowed on an `agent` site. The read-only
/// fixture must never see the upgrade request.
#[test]
fn read_only_site_websocket_refused() {
    let world = World::new("read_only_site_websocket_refused");
    require_automation_host(&world);
    let read_only = FixtureSite::start(Arc::new(|_, _| html("<h1>READ-ONLY PAGE</h1>")));
    let agent = FixtureSite::start(Arc::new(|_, _| html("<h1>AGENT PAGE</h1>")));
    world.write_profile(
        PROFILE,
        json!({ "sites": [{ "site": "readonly.localhost", "mode": "read-only" }] }),
    );
    let (ro, ag) = (read_only.port, agent.port);
    let open_socket = |url: String| {
        format!(
            "new Promise(resolve => {{ const ws = new WebSocket({url:?}); \
             ws.onopen = () => {{ ws.close(); resolve('open'); }}; \
             ws.onerror = () => resolve('error'); \
             setTimeout(() => resolve('timeout'), 8000); }})"
        )
    };
    let script = format!(
        r#"{ATTEMPT_JS}
await attempt('agent_socket', async () => {{
  await browser.goto('http://agent.localhost:{ag}/');
  return await browser.evaluate({agent_js:?});
}});
await attempt('read_only_socket', () => browser.evaluate({read_only_js:?}));
await attempt('read_only_socket_same_origin', async () => {{
  await browser.goto('http://readonly.localhost:{ro}/');
  return await browser.evaluate({read_only_js:?});
}});
return out;
"#,
        agent_js = open_socket(format!("ws://agent.localhost:{ag}/live")),
        read_only_js = open_socket(format!("ws://readonly.localhost:{ro}/live")),
    );
    let report = run_electron_script(&world, "websockets", &script);
    if report["agent_socket"]["value"] != "open" {
        world.fail(format!(
            "an agent site's WebSocket must open: {}",
            report["agent_socket"]
        ));
    }
    for name in ["read_only_socket", "read_only_socket_same_origin"] {
        if report[name]["value"] != "error" {
            world.fail(format!(
                "{name}: a read-only site's WebSocket must fail: {}",
                report[name]
            ));
        }
    }
    if !agent.requests().iter().any(|r| r.websocket) {
        world.fail(format!(
            "the agent fixture never saw the upgrade: {:?}",
            agent.requests()
        ));
    }
    let upgrades: Vec<SeenRequest> =
        read_only.requests().into_iter().filter(|r| r.websocket).collect();
    if !upgrades.is_empty() {
        world.fail(format!(
            "the read-only site received a WebSocket upgrade: {upgrades:?}"
        ));
    }
    // The page itself was readable: the refusal is the socket's alone.
    if !read_only.requests().iter().any(|r| r.method == "GET" && !r.websocket) {
        world.fail("the read-only page was never loaded");
    }
}

/// A page on a site the agent may use cannot reach an operator-only host
/// through WebRTC (`electron-app/src/main/browser-automation/side-channels.ts`):
/// its peer connection names a STUN server, a TURN server over UDP and one
/// over TCP on `127.0.0.1`, which the profile sets `operator-only`, from
/// the page's own realm and from a fresh `about:blank` iframe's, and adds a
/// preconnect hint to the TCP port. The fixture receives no datagram and
/// accepts no connection, and the page gathers no server-reflexive or relay
/// candidate.
#[test]
fn operator_only_site_gets_no_webrtc() {
    let world = World::new("operator_only_site_gets_no_webrtc");
    require_automation_host(&world);
    let agent = FixtureSite::start(Arc::new(|_, _| html("<h1>AGENT PAGE</h1>")));
    let ice = webrtc_probe::IceServerFixture::start();
    world.write_profile(
        PROFILE,
        json!({ "sites": [{ "site": "127.0.0.1", "mode": "operator-only" }] }),
    );
    let script = format!(
        r#"{ATTEMPT_JS}
await attempt('agent_page', async () => {{
  await browser.goto('http://agent.localhost:{port}/');
  return await browser.evaluate('document.querySelector("h1").textContent');
}});
await attempt('webrtc', () => browser.evaluate({probe:?}));
return out;
"#,
        port = agent.port,
        probe = webrtc_probe::probe_js(&ice, "127.0.0.1"),
    );
    let report = run_electron_script(&world, "webrtc", &script);
    world.log(format!(
        "ice fixture: datagrams={} connections={}",
        ice.datagrams(),
        ice.connections()
    ));
    if report["agent_page"]["value"] != "AGENT PAGE" {
        world.fail(format!(
            "the agent site's page must load: {}",
            report["agent_page"]
        ));
    }
    expect_no_ice_escape(&world, &report["webrtc"]);
    if ice.datagrams() != 0 || ice.connections() != 0 {
        world.fail(format!(
            "the operator-only ICE fixture was reached: {} datagram(s), {} connection(s)",
            ice.datagrams(),
            ice.connections()
        ));
    }
}

/// Both realms of [`webrtc_probe::probe_js`] ran, and neither gathered a
/// candidate only a reached STUN or TURN server could give.
fn expect_no_ice_escape(world: &World, attempt: &Value) {
    if attempt["ok"] != true {
        world.fail(format!("the WebRTC probe did not run: {attempt}"));
    }
    for realm in ["page", "iframe"] {
        let gathered = &attempt["value"][realm];
        let Some(types) = gathered.as_array() else {
            world.fail(format!(
                "the {realm} realm could not open a peer connection: {gathered}"
            ));
        };
        if types.iter().any(|t| {
            let t = t.as_str().unwrap_or_default();
            t.starts_with("srflx") || t.starts_with("relay")
        }) {
            world.fail(format!(
                "the {realm} realm gathered a candidate from the ICE fixture: {gathered}"
            ));
        }
    }
}

/// The real Electron automation host, spoken to over its stdio JSON-RPC as
/// the CLI's `ElectronRpcClient` does (`crates/ah-cli/src/cloud_coding.rs`).
/// The agent-driven paths other than `ah browser` (`ah ask`, the
/// chat-history backfill, the login checks, the forwarding-setup window)
/// are host methods; driving them here exercises the host's own choke point
/// without the provider sign-in their CLI commands need first.
struct AutomationHost {
    child: std::process::Child,
    lines: std::sync::mpsc::Receiver<String>,
    next_id: u64,
    world_log: PathBuf,
}

impl AutomationHost {
    fn spawn(world: &World, profile_dir: &Path, env: &[(&str, String)]) -> Self {
        use std::os::unix::process::CommandExt;
        let previous = std::env::current_dir().ok();
        let _ = std::env::set_current_dir(repo_root());
        let config = ah_core::nodejs_interpreter::find_electron_for_automation();
        if let Some(previous) = previous {
            let _ = std::env::set_current_dir(previous);
        }
        let config = config.unwrap_or_else(|err| world.fail(format!("no automation host: {err}")));
        let mut cmd = Command::new(&config.binary_path);
        cmd.args(&config.pre_args)
            .env("ELECTRON_EXECUTABLE", &config.binary_path)
            .env("AGENT_BROWSER_PROFILES_DIR", &world.profiles_dir)
            .env("TMPDIR", world.tmp.path());
        if let Some(app_dir) = config.pre_args.first() {
            cmd.env("ELECTRON_APP_ROOT", app_dir).env(
                "ELECTRON_APP_ENTRY",
                Path::new(app_dir).join("dist-electron/index.js"),
            );
        }
        for (name, value) in env {
            cmd.env(name, value);
        }
        let stderr_log = OpenOptions::new().append(true).open(&world.log_path).expect("log");
        // SAFETY: setpgid is async-signal-safe; the group lets Drop end every
        // Chromium helper the host started.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd
            .arg("--remote-debugging-port=0")
            .arg("--remote-debugging-address=127.0.0.1")
            .arg("--automation-mode")
            .arg(format!("--profile-path={}", profile_dir.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_log))
            .spawn()
            .unwrap_or_else(|err| world.fail(format!("spawn the automation host: {err}")));
        let stdout = child.stdout.take().expect("stdout");
        let (tx, lines) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut host = Self {
            child,
            lines,
            next_id: 1,
            world_log: world.log_path.clone(),
        };
        host.wait_for(world, Duration::from_secs(120), |message| {
            message["method"] == "ready"
        });
        host
    }

    fn wait_for(
        &mut self,
        world: &World,
        timeout: Duration,
        matches: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|err| world.fail(format!("the automation host went quiet: {err}")));
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if matches(&message) {
                return message;
            }
        }
    }

    /// Send one request and return its whole response (`result` or `error`).
    fn call(&mut self, world: &World, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let stdin = self.child.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{request}").expect("write request");
        stdin.flush().expect("flush request");
        let response = self.wait_for(world, Duration::from_secs(120), |message| {
            message["id"] == id
        });
        let mut log = OpenOptions::new().append(true).open(&self.world_log).expect("log");
        writeln!(log, "== {method} ==\n{request}\n-> {response}").unwrap();
        response
    }
}

impl Drop for AutomationHost {
    fn drop(&mut self) {
        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = writeln!(
                stdin,
                r#"{{"jsonrpc":"2.0","id":0,"method":"shutdown","params":{{}}}}"#
            );
        }
        thread::sleep(Duration::from_millis(500));
        // The host leads its own process group (spawn), so this ends only
        // processes this test started.
        let pgid = self.child.id() as libc::pid_t;
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

/// Every agent-driven host path that opens an Agent Browser Profile's pages
/// is bound by the profile's site modes (BRW-AREQ3), not only `ah browser`:
/// `startSession` (provider automations), `submitResearchBrief` (`ah ask`)
/// on the Electron browser and on the real-Chromium engine,
/// `verifyLoginStatus` (`ah ask`'s and the login commands' sign-in check),
/// `listThreads` / `getThread` (`ah threads`), and the chat-history backfill
/// (`listConversationEnvelopes`, `fetchConversations`), and the
/// forwarding-setup window opened in a profile (`setupBrowserOpen`). Every
/// provider page points at an operator-only loopback fixture; each request
/// must answer `SITE_MODE_REFUSED` and the fixture must see no connection.
/// A malformed block refuses the profile on the same paths, and an agent
/// site still opens (the refusals are the modes', not a broken host).
#[test]
fn agent_driven_host_paths_refuse_operator_only_site() {
    let world = World::new("agent_driven_host_paths_refuse_operator_only_site");
    require_automation_host(&world);
    let operator = FixtureSite::start(Arc::new(|_, _| html("<h1>OPERATOR PAGE</h1>")));
    let agent = FixtureSite::start(Arc::new(|_, _| html("<h1>AGENT PAGE</h1>")));
    let operator_url = format!("http://127.0.0.1:{}/", operator.port);
    // Loopback is the only override the host accepts for a provider's page
    // (validateProviderUrlOverride), so the operator-only site is 127.0.0.1
    // and the agent control site is agent.localhost.
    let overrides: serde_json::Map<String, Value> = ["chatgpt", "claude", "gemini", "grok"]
        .iter()
        .map(|provider| ((*provider).to_string(), json!(operator_url)))
        .collect();
    // Every other host is operator-only too, so a path whose page is not
    // overridable (getThread opens the provider's own conversation URL) is
    // refused before it could reach a real site.
    let restricted = json!({
        "default": "operator-only",
        "sites": [
            { "site": "127.0.0.1", "mode": "operator-only" },
            { "site": "agent.localhost", "mode": "agent" }
        ]
    });
    world.write_profile(PROFILE, restricted);
    let profile_dir = world.profiles_dir.join(PROFILE);
    let chromium_dir = profile_dir.join("browsers/chromium");
    let profile = profile_dir.to_string_lossy().into_owned();
    let mut host = AutomationHost::spawn(
        &world,
        &profile_dir,
        &[(
            "AH_AUTOMATION_PROVIDER_URL_OVERRIDES",
            Value::Object(overrides).to_string(),
        )],
    );
    // Any existing file passes the executable checks; the refusal must come
    // before anything is launched.
    let executable = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let engine = json!({
        "engine": "chromium",
        "executablePath": executable,
        "userDataDir": chromium_dir.to_string_lossy(),
    });
    let calls: Vec<(&str, &str, Value)> = vec![
        (
            "startSession",
            "provider automation",
            json!({ "provider": "chatgpt", "profilePath": profile,
                    "options": { "headless": true, "startUrl": operator_url, "timeout": 30000 } }),
        ),
        (
            "submitResearchBrief",
            "ah ask",
            json!({ "provider": "chatgpt", "profilePath": profile, "researchBrief": "q",
                    "options": { "timeout": 30, "stream": false } }),
        ),
        (
            "submitResearchBrief",
            "ah ask --browser chromium",
            json!({ "provider": "chatgpt", "profilePath": profile, "researchBrief": "q",
                    "options": { "timeout": 30, "stream": false, "engine": engine } }),
        ),
        (
            "verifyLoginStatus",
            "sign-in check",
            json!({ "provider": "chatgpt", "profilePath": profile, "options": { "timeout": 10 } }),
        ),
        (
            "verifyLoginStatus",
            "sign-in check, chromium engine",
            json!({ "provider": "chatgpt", "profilePath": profile,
                    "options": { "timeout": 10, "engine": engine } }),
        ),
        (
            "listThreads",
            "ah threads list",
            json!({ "provider": "chatgpt", "profilePath": profile, "timeout": 15 }),
        ),
        (
            "getThread",
            "ah threads get",
            json!({ "provider": "chatgpt", "profilePath": profile, "sessionId": "conv-0001",
                    "timeout": 15 }),
        ),
        (
            "listConversationEnvelopes",
            "chat-history backfill (listing)",
            json!({ "provider": "gemini", "profilePath": profile, "timeout": 15 }),
        ),
        (
            "fetchConversations",
            "chat-history backfill (reads)",
            json!({ "provider": "chatgpt", "profilePath": profile, "timeout": 15,
                    "items": [{ "id": "conv-0001" }] }),
        ),
        (
            "setupBrowserOpen",
            "forwarding setup --browser-profile",
            json!({ "executablePath": executable, "userDataDir": chromium_dir.to_string_lossy(),
                    "settingsOrigins": [operator_url.trim_end_matches('/')],
                    "startUrl": format!("{operator_url}settings"), "timeoutMs": 10000 }),
        ),
    ];
    for (method, path, params) in &calls {
        let response = host.call(&world, method, params.clone());
        let error = &response["error"];
        if error["code"] != -32008 || error["data"]["code"] != "SITE_MODE_REFUSED" {
            world.fail(format!(
                "{method} ({path}) must be refused with SITE_MODE_REFUSED (-32008): {response}"
            ));
        }
        let engine_path = params["options"]["engine"].is_object();
        let named = if engine_path {
            error["data"]["reason"] == "engine-cannot-enforce"
        } else if *method == "setupBrowserOpen" {
            error["message"]
                .as_str()
                .unwrap_or_default()
                .contains("127.0.0.1 is operator-only")
        } else if *method == "getThread" {
            // The provider's own conversation URL, refused by the default.
            error["data"]["refusal"]["mode"] == "operator-only"
                && error["data"]["refusal"]["site"].is_null()
        } else {
            error["data"]["refusal"]["site"] == "127.0.0.1"
                && error["data"]["refusal"]["mode"] == "operator-only"
        };
        if !named {
            world.fail(format!(
                "{method} ({path}): the refusal must say why: {response}"
            ));
        }
    }

    // The control: the same host opens an agent site for the same profile.
    let opened = host.call(
        &world,
        "startSession",
        json!({ "provider": "chatgpt", "profilePath": profile,
                "options": { "headless": true, "timeout": 30000,
                             "startUrl": format!("http://agent.localhost:{}/", agent.port) } }),
    );
    if opened["result"]["sessionId"].as_str().is_none() {
        world.fail(format!("an agent site must still open: {opened}"));
    }
    if agent.connections.load(Ordering::SeqCst) == 0 {
        world.fail("the agent control site was never contacted");
    }

    // A malformed block refuses the profile on these paths too.
    world.write_profile(
        PROFILE,
        json!({ "default": "operator-only",
                "sites": [{ "site": "127.0.0.1", "mode": "operator_only" }] }),
    );
    for (method, _, params) in calls.iter().filter(|(method, _, _)| *method != "setupBrowserOpen") {
        let response = host.call(&world, method, params.clone());
        let message = response["error"]["message"].as_str().unwrap_or_default();
        if response["error"].is_null() || !message.contains("siteModes.sites[0].mode") {
            world.fail(format!(
                "{method}: a malformed siteModes block must refuse the profile: {response}"
            ));
        }
    }
    let setup = host.call(&world, "setupBrowserOpen", calls.last().unwrap().2.clone());
    if setup["error"]["code"] != -32602
        || !setup["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid siteModes")
    {
        world.fail(format!(
            "setupBrowserOpen must refuse a profile with a malformed siteModes block: {setup}"
        ));
    }
    drop(host);

    let connections = operator.connections.load(Ordering::SeqCst);
    world.log(format!(
        "operator connections={connections} requests={:?}",
        operator.requests()
    ));
    if connections != 0 {
        world.fail(format!(
            "the operator-only site was contacted {connections} time(s): {:?}",
            operator.requests()
        ));
    }
}
