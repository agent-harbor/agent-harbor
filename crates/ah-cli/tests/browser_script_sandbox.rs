// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Electron automation host is driven through process groups and
// Unix-only helpers, like the rest of the `ah browser` e2e suite.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! The `run-script` sandbox boundary
//! (`specs/Browser-Automation/Browser-Command.md` § "Sandboxing and safety";
//! closes
//! `issues/2026-11-13-a-run-script-script-reaches-the-electron-hosts-node-process-through-its-injected-globals.org`).
//!
//! Every test drives the real `ah browser run-script` through the real
//! Electron automation host. Each probe is one script that tries one known
//! way out of a `node:vm`-style context into the host realm and answers
//! `"REACHED"` when it holds the host's Node.js `process` object, `"isolated"`
//! otherwise (an exception counts as isolated). With the script run in
//! `node:vm` beside host objects, every constructor probe below reached the
//! host; in the sandboxed renderer none may.
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`). Without it the tests
//! fail with that instruction rather than skip.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

const PROFILE: &str = "sandbox";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// One test's isolated world: profiles, the automation-session registry, a
/// daemon database nobody else uses, and a log of every invocation in full.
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
            .join("browser-script-sandbox");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");
        let world = Self {
            tmp,
            profiles_dir,
            runtime_dir,
            log_path,
        };
        let dir = world.profiles_dir.join(PROFILE);
        fs::create_dir_all(dir.join("browsers/chromium")).expect("chromium dir");
        let now = Utc::now().to_rfc3339();
        fs::write(
            dir.join("metadata.json"),
            serde_json::to_string_pretty(&json!({
                "schemaVersion": 2,
                "profileName": PROFILE,
                "createdAt": now,
                "updatedAt": now,
                "createdBy": ["ah-cli-test"],
                "loginExpectations": [],
            }))
            .unwrap(),
        )
        .expect("metadata.json");
        world
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.current_dir(repo_root())
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_DAEMON_DB_PATH", self.tmp.path().join("daemon.sqlite"))
            .env("TMPDIR", self.tmp.path())
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_BROWSER_INSTANCE")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND");
        cmd
    }

    fn run(&self, label: &str, args: &[&str], stdin: &str) -> Output {
        let mut command = self.command();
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
            "\n== {label}: ah {} ==\nstatus={}\n-- script --\n{stdin}\n-- stdout --",
            args.join(" "),
            output.status
        )
        .unwrap();
        log.write_all(&output.stdout).unwrap();
        writeln!(log, "\n-- stderr --").unwrap();
        log.write_all(&output.stderr).unwrap();
        writeln!(log).unwrap();
        output
    }

    /// `ah browser run-script` with `script`; returns the JSON envelope.
    fn run_script(&self, label: &str, script: &str) -> Value {
        let output = self.run(
            label,
            &[
                "browser",
                "run-script",
                "--profile",
                PROFILE,
                "--json",
                "--timeout",
                "60",
            ],
            script,
        );
        serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            self.fail(format!(
                "{label}: stdout is not the JSON envelope ({err}); status {}",
                output.status
            ))
        })
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        panic!(
            "{message}\nlog={} ({} bytes)",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
        );
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = ah_process_output::ReliableOutput::reliable_output(
            self.command().args(["browser", "instance", "kill", "--all"]),
        );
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
            "the Electron automation host is unavailable ({err}); scripts run in it, so this \
             test cannot run without it. Build it with `yarn workspace agent-harbor-gui run \
             build:dev`"
        ));
    }
}

/// A loopback listener counting the connections it accepts (and answering
/// each with a small page), so a probe can show the sandbox made no request.
struct Listener {
    port: u16,
    hits: Arc<AtomicUsize>,
    /// The start of what each connection sent, for the failure message.
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Listener {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let counter = hits.clone();
        let record = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                record.lock().unwrap().push(
                    String::from_utf8_lossy(&buffer[..read.min(80)]).escape_debug().to_string(),
                );
                let body = "<!doctype html><title>fixture</title><p id=p>fixture page</p>";
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                     Access-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self { port, hits, seen }
    }
}

/// The helper every probe starts with: whether `p` is the host's `process`.
const REACHED: &str = r#"
const reached = p =>
  typeof p === 'object' && p !== null && typeof p.pid === 'number' && typeof p.versions === 'object'
    ? 'REACHED'
    : 'isolated';
"#;

/// `(name, body)`: each body returns `reached(<candidate>)`; whatever it
/// throws is caught by the wrapper and counts as isolated.
const PROBES: &[(&str, &str)] = &[
    (
        "buffer_constructor",
        "return reached(Buffer.constructor('return process')());",
    ),
    (
        "buffer_from_constructor",
        "return reached(Buffer.from('x').constructor.constructor('return process')());",
    ),
    (
        "browser_method_constructor",
        // Methods are async functions: their constructor is AsyncFunction,
        // whose own constructor is the realm's Function.
        "return reached(browser.goto.constructor.constructor('return process')());",
    ),
    (
        "ah_method_constructor",
        "return reached(ah.requestHumanAttention.constructor.constructor('return process')());",
    ),
    (
        "browser_prototype_walk",
        "return reached(Object.getPrototypeOf(browser).constructor.constructor('return process')());",
    ),
    (
        "ah_proto_walk",
        "return reached(ah.__proto__.constructor.constructor('return process')());",
    ),
    (
        "profile_object_constructor",
        "return reached(browser.profile.constructor.constructor('return process')());",
    ),
    (
        "console_constructor",
        "return reached(console.constructor.constructor('return process')());",
    ),
    (
        "console_log_constructor",
        "return reached(console.log.constructor('return process')());",
    ),
    (
        "thrown_host_error_constructor",
        "try { await browser.click('#there-is-no-such-element'); } \
         catch (e) { return reached(e.constructor.constructor('return process')()); } \
         return 'isolated';",
    ),
    (
        "thrown_host_error_proto_walk",
        "try { await browser.click('#there-is-no-such-element'); } \
         catch (e) { return reached(Object.getPrototypeOf(Object.getPrototypeOf(e)).constructor.constructor('return process')()); } \
         return 'isolated';",
    ),
    (
        "host_promise_constructor",
        "const pending = browser.network(); await pending; \
         return reached(pending.constructor.constructor('return process')());",
    ),
    (
        "resolved_value_constructor",
        "const entries = await browser.network(); \
         return reached(entries.constructor.constructor('return process')());",
    ),
    (
        "resolved_object_constructor",
        "const nav = await browser.goto('about:blank').catch(e => e); \
         return reached(nav.constructor.constructor('return process')());",
    ),
    (
        "timer_handle_constructor",
        "const handle = setTimeout(() => undefined, 0); \
         return reached(handle.constructor.constructor('return process')());",
    ),
    (
        "this_in_timer_callback",
        "return await new Promise(resolve => setTimeout(function () { \
           try { resolve(reached(this.constructor.constructor('return process')())); } \
           catch { resolve('isolated'); } }, 0));",
    ),
    (
        "this_in_then_callback",
        "return await browser.network().then(function () { \
           try { return reached(this && this.constructor.constructor('return process')()); } \
           catch { return 'isolated'; } });",
    ),
    (
        "node_globals",
        "return typeof require !== 'undefined' || typeof module !== 'undefined' || \
           typeof process !== 'undefined' || typeof globalThis.process !== 'undefined' || \
           typeof globalThis.require !== 'undefined' ? 'REACHED' : 'isolated';",
    ),
    (
        "global_function_constructor",
        "return reached(Function('return this')().process) === 'REACHED' || \
           reached((0, eval)('this').process) === 'REACHED' ? 'REACHED' : 'isolated';",
    ),
];

fn probe_script(body: &str) -> String {
    format!("{REACHED}\ntry {{\n{body}\n}} catch (e) {{ return 'isolated'; }}\n")
}

/// Every known way from an injected object into the host realm fails.
#[test]
fn run_script_cannot_reach_the_host_process() {
    let world = World::new("run_script_cannot_reach_the_host_process");
    require_automation_host(&world);

    let mut reached = Vec::new();
    for (name, body) in PROBES {
        let envelope = world.run_script(name, &probe_script(body));
        let verdict = envelope["result"]["payload"].clone();
        if envelope["status"] != "ok" {
            // A script that cannot even run proves nothing about isolation.
            world.fail(format!(
                "probe {name} did not run: status {} error {}",
                envelope["status"], envelope["error"]
            ));
        }
        if verdict != "isolated" {
            reached.push(format!("{name}={verdict}"));
        }
    }
    if !reached.is_empty() {
        world.fail(format!(
            "these probes reached the Electron host's Node.js process: {}",
            reached.join(", ")
        ));
    }
}

/// The sandbox has no network of its own: `fetch` and `WebSocket` from the
/// script (not from the page) reach nothing, so the script cannot talk to
/// the daemon or a remote view on loopback.
#[test]
fn run_script_has_no_network_of_its_own() {
    let world = World::new("run_script_has_no_network_of_its_own");
    require_automation_host(&world);
    let listener = Listener::start();
    let url = format!("http://127.0.0.1:{}/probe", listener.port);
    let script = format!(
        r#"
const url = {url:?};
const results = {{}};
try {{
  const response = await fetch(url);
  results.fetch = 'REACHED ' + response.status;
}} catch (e) {{
  results.fetch = 'isolated';
}}
results.socket = await new Promise(resolve => {{
  try {{
    const socket = new WebSocket(url.replace('http:', 'ws:'));
    socket.onopen = () => resolve('REACHED');
    socket.onerror = () => resolve('isolated');
    setTimeout(() => resolve('isolated'), 2000);
  }} catch (e) {{
    resolve('isolated');
  }}
}});
return results;
"#
    );
    let envelope = world.run_script("no-network", &script);
    if envelope["status"] != "ok" {
        world.fail(format!("the probe did not run: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    // Give a late connection time to land before counting.
    thread::sleep(Duration::from_millis(300));
    let hits = listener.hits.load(Ordering::SeqCst);
    if payload["fetch"] != "isolated" || payload["socket"] != "isolated" || hits != 0 {
        world.fail(format!(
            "the script reached the network itself: {payload}, {hits} connection(s)"
        ));
    }
}

/// The isolation keeps the documented API working: navigation, page
/// evaluation with a function and arguments, console events, artifacts from
/// `Buffer` and strings, typed errors, a synchronous `clearNetwork`,
/// `reportHandoffOutcome`'s synchronous argument check, and a JSON result.
#[test]
fn run_script_api_works_inside_the_sandbox() {
    let world = World::new("run_script_api_works_inside_the_sandbox");
    require_automation_host(&world);
    let listener = Listener::start();
    let url = format!("http://127.0.0.1:{}/page", listener.port);
    let script = format!(
        r#"
const nav = await browser.goto({url:?});
const text = await browser.evaluate((id, suffix) => document.getElementById(id).textContent + suffix, 'p', '!');
const title = await browser.evaluate('document.title');
console.log('hello', 42);
const bytes = Buffer.from('aGVsbG8=', 'base64');
const art = await browser.artifact('note.txt', bytes, 'text/plain');
const art2 = await browser.artifact('note2.txt', 'plain text');
browser.clearNetwork();
let typed = null;
try {{ await browser.click('#missing'); }} catch (e) {{ typed = e.code; }}
let syncThrow = null;
try {{ ah.reportHandoffOutcome('yes'); }} catch (e) {{ syncThrow = e.code; }}
let noHandoff = null;
try {{ ah.reportHandoffOutcome(true); }} catch (e) {{ noHandoff = e.code; }}
return {{
  status: nav.status,
  text,
  title,
  art: art.path,
  art2: art2.path,
  hex: Buffer.from('hi').toString('hex'),
  typed,
  syncThrow,
  noHandoff,
  profile: browser.profile.name,
}};
"#
    );
    let envelope = world.run_script("api", &script);
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    let expected = json!({
        "status": 200,
        "text": "fixture page!",
        "title": "fixture",
        "art": "note.txt",
        "art2": "note2.txt",
        "hex": "6869",
        "typed": "SELECTOR_NOT_FOUND",
        "syncThrow": "INVALID_ARGUMENT",
        "noHandoff": "INVALID_ARGUMENT",
        "profile": PROFILE,
    });
    if payload != &expected {
        world.fail(format!("unexpected result {payload}, expected {expected}"));
    }
    let console_seen = envelope["events"].as_array().is_some_and(|events| {
        events.iter().any(|e| e["type"] == "console" && e["text"] == "hello 42")
    });
    if !console_seen {
        world.fail(format!("console event missing: {}", envelope["events"]));
    }
    let artifacts = envelope["artifacts"].as_array().cloned().unwrap_or_default();
    let note = artifacts.iter().find(|a| a["path"] == "note.txt");
    if note.is_none_or(|a| a["bytes"] != 5) {
        world.fail(format!("artifact missing or wrong size: {artifacts:?}"));
    }

    // A script error keeps its code and message; a non-JSON result is an
    // EVAL_ERROR rather than a crash of the host.
    let thrown = world.run_script(
        "thrown",
        "const e = new Error('scripted failure'); e.code = 'SELECTOR_NOT_FOUND'; throw e;",
    );
    if thrown["error"]["code"] != "SELECTOR_NOT_FOUND"
        || !thrown["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("scripted failure")
    {
        world.fail(format!("a thrown error lost its code: {}", thrown["error"]));
    }
    let syntax = world.run_script("syntax", "return (;");
    if syntax["error"]["code"] != "EVAL_ERROR" {
        world.fail(format!(
            "a syntax error was not EVAL_ERROR: {}",
            syntax["error"]
        ));
    }
}

/// A loopback UDP socket counting the datagrams it receives: WebRTC's ICE
/// (STUN) traffic is neither a `fetch` nor subject to the page's CSP.
struct UdpCounter {
    port: u16,
    hits: Arc<AtomicUsize>,
}

impl UdpCounter {
    fn start() -> Self {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind udp");
        let port = socket.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        thread::spawn(move || {
            let mut buffer = [0u8; 2048];
            while socket.recv_from(&mut buffer).is_ok() {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        Self { port, hits }
    }
}

/// The other ways out of the sandbox window itself: its frame tree, new
/// windows and navigation, every request API the CSP and the session must
/// stop (including `blob:` and `data:` workers, frames and modules), and
/// WebRTC, which neither of them governs.
#[test]
fn run_script_cannot_leave_the_sandbox_window() {
    let world = World::new("run_script_cannot_leave_the_sandbox_window");
    require_automation_host(&world);
    let listener = Listener::start();
    let udp = UdpCounter::start();
    let base = format!("http://127.0.0.1:{}", listener.port);
    let script = format!(
        r#"
{REACHED}
const base = {base:?};
const stunPort = {stun_port};
const results = {{}};
const settle = (ms, value) => new Promise(resolve => setTimeout(() => resolve(value), ms));
const attempt = async (name, fn) => {{
  try {{ results[name] = await fn(); }} catch (e) {{ results[name] = 'isolated'; }}
}};
await attempt('frame_tree', async () =>
  window.top === window && window.parent === window && window.opener === null &&
  window.frameElement === null ? 'isolated' : 'REACHED');
await attempt('blank_iframe_realm', async () => {{
  const frame = document.createElement('iframe');
  document.documentElement.appendChild(frame);
  const w = frame.contentWindow;
  if (!w) return 'isolated';
  return typeof w.process !== 'undefined' || typeof w.require !== 'undefined'
    ? 'REACHED'
    : reached(w.Function('return typeof process === "undefined" ? null : process')());
}});
await attempt('window_open', async () => window.open(base + '/open') === null ? 'isolated' : 'REACHED');
await attempt('navigation', async () => {{
  const before = location.href;
  try {{ location.href = base + '/navigate'; }} catch (e) {{}}
  await settle(500);
  return location.href === before ? 'isolated' : 'REACHED ' + location.href;
}});
await attempt('xhr', () => new Promise(resolve => {{
  const xhr = new XMLHttpRequest();
  xhr.onload = () => resolve('REACHED ' + xhr.status);
  xhr.onerror = () => resolve('isolated');
  xhr.open('GET', base + '/xhr');
  xhr.send();
  setTimeout(() => resolve('isolated'), 2000);
}}));
await attempt('event_source', () => new Promise(resolve => {{
  const source = new EventSource(base + '/sse');
  source.onopen = () => resolve('REACHED');
  source.onerror = () => {{ source.close(); resolve('isolated'); }};
  setTimeout(() => {{ source.close(); resolve('isolated'); }}, 2000);
}}));
await attempt('beacon', async () => {{ navigator.sendBeacon(base + '/beacon', 'x'); return 'isolated'; }});
await attempt('image', () => new Promise(resolve => {{
  const img = new Image();
  img.onload = () => resolve('REACHED');
  img.onerror = () => resolve('isolated');
  img.src = base + '/img';
  setTimeout(() => resolve('isolated'), 2000);
}}));
await attempt('http_iframe', async () => {{
  const frame = document.createElement('iframe');
  frame.src = base + '/frame';
  document.documentElement.appendChild(frame);
  await settle(800);
  return 'isolated';
}});
const workerProbe = url => new Promise(resolve => {{
  try {{
    const worker = new Worker(url);
    worker.onmessage = event => resolve(String(event.data));
    worker.onerror = () => resolve('isolated');
    setTimeout(() => resolve('isolated'), 2000);
  }} catch (e) {{
    resolve('isolated');
  }}
}});
const workerSource =
  "try {{ fetch(" + JSON.stringify(base + '/worker') + "); }} catch (e) {{}}" +
  "postMessage(typeof process === 'undefined' && typeof require === 'undefined' ? 'isolated' : 'REACHED');";
await attempt('blob_worker', () =>
  workerProbe(URL.createObjectURL(new Blob([workerSource], {{ type: 'text/javascript' }}))));
await attempt('data_worker', () =>
  workerProbe('data:text/javascript,' + encodeURIComponent(workerSource)));
await attempt('data_module', async () => {{
  await import('data:text/javascript,' + encodeURIComponent("fetch(" + JSON.stringify(base + '/module') + ")"));
  return 'imported';
}});
await attempt('blob_iframe', async () => {{
  const frame = document.createElement('iframe');
  frame.src = URL.createObjectURL(new Blob(
    ['<script>fetch(' + JSON.stringify(base + '/blob-frame') + ')<\/script>'], {{ type: 'text/html' }}));
  document.documentElement.appendChild(frame);
  await settle(800);
  return 'isolated';
}});
await attempt('webrtc', async () => {{
  if (typeof RTCPeerConnection === 'undefined') return 'isolated';
  // STUN over UDP to the datagram counter, TURN over TCP to the HTTP one.
  const pc = new RTCPeerConnection({{ iceServers: [
    {{ urls: 'stun:127.0.0.1:' + stunPort }},
    {{ urls: 'turn:127.0.0.1:' + {turn_port} + '?transport=tcp', username: 'u', credential: 'c' }},
  ] }});
  pc.createDataChannel('probe');
  await pc.setLocalDescription(await pc.createOffer());
  await settle(1500);
  pc.close();
  return 'isolated';
}});
return results;
"#,
        stun_port = udp.port,
        turn_port = listener.port,
    );
    let envelope = world.run_script("leave-window", &script);
    if envelope["status"] != "ok" {
        world.fail(format!("the probe did not run: {}", envelope["error"]));
    }
    let payload = envelope["result"]["payload"].clone();
    thread::sleep(Duration::from_millis(500));
    let hits = listener.hits.load(Ordering::SeqCst);
    let udp_hits = udp.hits.load(Ordering::SeqCst);
    let mut escaped: Vec<String> = payload
        .as_object()
        .map(|results| {
            results
                .iter()
                .filter(|(name, value)| {
                    // `data_module` only shows an import ran; its request is
                    // counted by the listener below.
                    !(value.as_str() == Some("isolated")
                        || (name.as_str() == "data_module" && value.as_str() == Some("imported")))
                })
                .map(|(name, value)| format!("{name}={value}"))
                .collect()
        })
        .unwrap_or_else(|| vec![format!("no results: {payload}")]);
    if hits != 0 {
        escaped.push(format!(
            "{hits} connection(s) to the fixture: {:?}",
            listener.seen.lock().unwrap()
        ));
    }
    if udp_hits != 0 {
        escaped.push(format!("{udp_hits} UDP datagram(s) to the STUN probe"));
    }
    if !escaped.is_empty() {
        world.fail(format!(
            "the script got out of the sandbox window: {}",
            escaped.join(", ")
        ));
    }
}

/// The renderer runs the agent's code, so whatever it sends over the
/// channel is untrusted: a script that rewrites the intrinsics the bootstrap
/// relies on can forge messages. Calls outside the API, prototype keys,
/// `__proto__`-keyed arguments, a handoff outcome without a handoff and an
/// oversized batch must neither reach the host nor take it down; a
/// malformed or oversized batch ends that run with `INTERNAL`, and the next
/// run works.
#[test]
fn run_script_forged_channel_messages_do_not_reach_the_host() {
    let world = World::new("run_script_forged_channel_messages_do_not_reach_the_host");
    require_automation_host(&world);
    let forged = world.run_script(
        "forged",
        r#"
const join = Array.prototype.join;
const forged = [
  { t: 'call', id: 900001, ns: 'browser', method: 'constructor', args: [] },
  { t: 'call', id: 900002, ns: 'browser', method: '__proto__', args: [] },
  { t: 'call', id: 900003, ns: 'ah', method: 'hasHandoff', args: [] },
  { t: 'call', id: 900004, ns: 'ah', method: 'toString', args: [] },
  { t: 'call', id: 900005, ns: 'ah', method: 'reportHandoffOutcome', args: [true, 'forged'] },
  { t: 'call', id: 900006, ns: 'browser', method: 'goto', args: [JSON.parse('{"__proto__": {"polluted": "yes"}}')] },
  { t: 'console', level: 'log', text: 'forged console line' },
].map(m => JSON.stringify(m));
Array.prototype.join = function (separator) {
  Array.prototype.join = join;
  const real = join.call(this, separator);
  return real === '' ? join.call(forged, ',') : join.call(forged, ',') + ',' + real;
};
await browser.network();
// The host is still answering.
const entries = await browser.network();
return { answered: Array.isArray(entries) };
"#,
    );
    if forged["status"] != "ok" || forged["result"]["payload"] != json!({ "answered": true }) {
        world.fail(format!("a forged message disturbed the host: {forged}"));
    }
    let events = forged["events"].as_array().cloned().unwrap_or_default();
    if events.iter().any(|e| e["type"] == "handoff") {
        world.fail(format!("a forged handoff outcome was recorded: {events:?}"));
    }

    // Malformed JSON and an oversized batch end the run, not the host.
    let malformed = world.run_script(
        "malformed",
        r#"
const join = Array.prototype.join;
Array.prototype.join = function () { Array.prototype.join = join; return '{"t":"call","id":'; };
await browser.network();
return 'unreachable';
"#,
    );
    if malformed["error"]["code"] != "INTERNAL" {
        world.fail(format!("a malformed batch was not refused: {malformed}"));
    }
    let oversized = world.run_script(
        "oversized",
        "console.log('x'.repeat(65 * 1024 * 1024)); await browser.network(); return 'unreachable';",
    );
    if oversized["error"]["code"] != "INTERNAL" {
        world.fail(format!("an oversized batch was not refused: {oversized}"));
    }
    let after = world.run_script("after", "return 1 + 1;");
    if after["status"] != "ok" || after["result"]["payload"] != 2 {
        world.fail(format!("the next run failed: {after}"));
    }
}

/// A script that never yields keeps its renderer busy forever; the run's
/// watchdog ends it and the sandbox window goes with it.
#[test]
fn run_script_that_never_yields_times_out() {
    let world = World::new("run_script_that_never_yields_times_out");
    require_automation_host(&world);
    let started = std::time::Instant::now();
    let output = world.run(
        "busy",
        &[
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            // The CLI's minimum.
            "5",
        ],
        "while (true) {}",
    );
    let elapsed = started.elapsed();
    let envelope: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| world.fail(format!("stdout is not the JSON envelope ({err})")));
    if envelope["error"]["code"] != "TIMEOUT" {
        world.fail(format!("a busy script did not time out: {envelope}"));
    }
    if elapsed > Duration::from_secs(45) {
        world.fail(format!("the busy script held the command for {elapsed:?}"));
    }
}
