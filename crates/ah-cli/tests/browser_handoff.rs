// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The Electron automation host and the lifecycle host are driven through
// process groups and Unix-only helpers, like the rest of the `ah browser`
// e2e suite.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! Handing the live page to a person and measuring the handoff (BRW-AREQ2 in
//! `specs/Browser-Automation/Browser-Command.md`; the API is
//! `ah.requestHumanAttention` of `specs/Browser-Automation/README.md`),
//! milestone AQ6 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org` and
//! the deferred M11 test of
//! `milestones/Browser-Automation/AH-Browser.milestones.org`.
//!
//! Every test drives the real `ah` binary (`ah browser run-script`) through
//! the real Electron automation host and its Chromium, headless, against
//! loopback fixture sites. A "person" thread plays the human: it finds the
//! handoff request in the notification store the run publishes into (the
//! inbox), opens the request's remote-view URL, watches the CDP screencast
//! frames and types and clicks through the view's WebSocket, exactly as the
//! control page in a browser does, then says it is done (through the view or
//! by answering the request, as `POST /api/v1/notifications/{id}/respond`
//! records it).
//!
//! # What is not real, and why
//!
//! - **The sites** are local fixtures (`*.localhost`, which Chromium resolves
//!   to loopback itself): tests must not load real sites.
//! - **The inbox** is the notification store in a temporary daemon database
//!   (`AH_DAEMON_DB_PATH`), the same store the daemon's REST API and WebUI
//!   read; no daemon runs, and the inbox answer is recorded with the same
//!   `record_person_answer` the REST handler calls once it has authenticated
//!   the person's UI credential (`ah_notification_routing::person_answer`;
//!   the credential check itself is tested in ah-rest-server's
//!   `notification_person_answer` suite).
//! - **The person** is the thread described above.
//! - **The console** of `real_site_suite_console_class_after_person_login`
//!   (the real-site suite's hosting-console class, `ah browser real-sites
//!   sign-in` then the suite) is a fixture behind a fixture login; no real
//!   console is signed in.
//! - **Inside a session** (the last two tests) a real daemon serves in the
//!   test process (`Server::with_state` over a real SQLite file) with the
//!   browser hosts `ah daemon` installs, so its helpers are this test's
//!   children; the person reaches the view only through the daemon's proxy
//!   with the desktop app's UI token. The macOS cell launches the agent with
//!   the production `ah claude` sandbox; its agent is a stand-in shell script.
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`). Without it the tests
//! fail with that instruction rather than skip.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ah_notification_routing::{
    NotificationKind, NotificationState, NotificationStore, ResponsePayload, SinkRegistry,
};
use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

const PROFILE: &str = "handoff";
/// The organization `ah browser` raises handoffs in when `AH_TENANT_ID` is unset.
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// One test's isolated world: profiles, automation-session registry, daemon
/// database (the inbox) and a log file capturing every invocation in full.
struct World {
    tmp: TempDir,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    database: PathBuf,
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
            .join("browser-handoff");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");
        let database = tmp.path().join("daemon.sqlite");
        let world = Self {
            tmp,
            profiles_dir,
            runtime_dir,
            database,
            log_path,
        };
        world.write_profile();
        world
    }

    /// A fresh profile: no cookies, so every fixture site starts signed out.
    fn write_profile(&self) {
        let dir = self.profiles_dir.join(PROFILE);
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
                // The fixture sites are on loopback. A daemon-hosted run's
                // browser reaches a local address only for a site the
                // profile's own site modes name (the session's sandbox
                // reaches none), so the profile names them.
                "siteModes": {
                    "sites": [
                        { "site": "shop.localhost", "mode": "agent" },
                        { "site": "login.localhost", "mode": "agent" },
                        { "site": "captcha.localhost", "mode": "agent" },
                    ]
                },
            }))
            .unwrap(),
        )
        .expect("metadata.json");
    }

    fn command(&self) -> Command {
        self.command_under(None)
    }

    /// `ah`, run under the Seatbelt profile `profile` (`sandbox-exec -p`)
    /// when one is given, with this world's environment.
    fn command_under(&self, profile: Option<&str>) -> Command {
        let ah = assert_cmd::cargo::cargo_bin("ah");
        let mut cmd = match profile {
            Some(profile) => {
                let mut cmd = Command::new("/usr/bin/sandbox-exec");
                cmd.arg("-p").arg(profile).arg(&ah);
                cmd
            }
            None => Command::new(&ah),
        };
        cmd.current_dir(repo_root())
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("TMPDIR", self.tmp.path())
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_SESSION_ID")
            // Outside a session unless a test makes this one: the runner's
            // own session must not turn a store test into a daemon one.
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_DAEMON_SESSION_URL")
            .env_remove("AH_BROWSER_INSTANCE")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND");
        cmd
    }

    fn run(&self, label: &str, args: &[&str], stdin: &str) -> Output {
        self.run_with_env(label, args, stdin, &[])
    }

    /// [`Self::run`] with extra environment variables.
    fn run_with_env(
        &self,
        label: &str,
        args: &[&str],
        stdin: &str,
        envs: &[(&str, &str)],
    ) -> Output {
        self.run_under(label, None, args, stdin, envs)
    }

    /// [`Self::run_with_env`] under the Seatbelt profile `profile`, if any.
    fn run_under(
        &self,
        label: &str,
        profile: Option<&str>,
        args: &[&str],
        stdin: &str,
        envs: &[(&str, &str)],
    ) -> Output {
        let mut command = self.command_under(profile);
        command.envs(envs.iter().copied());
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

    /// `ah browser run-script` with `script`; returns the JSON envelope.
    fn run_script(&self, label: &str, script: &str) -> Value {
        self.run_script_under(label, None, script, &[])
    }

    /// [`Self::run_script`] with `envs`, under the Seatbelt profile
    /// `profile` when one is given.
    fn run_script_under(
        &self,
        label: &str,
        profile: Option<&str>,
        script: &str,
        envs: &[(&str, &str)],
    ) -> Value {
        let output = self.run_under(
            label,
            profile,
            &[
                "browser",
                "run-script",
                "--profile",
                PROFILE,
                "--json",
                "--timeout",
                "240",
            ],
            script,
            envs,
        );
        let envelope: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            self.fail(format!(
                "stdout is not the JSON envelope ({err}); status {}",
                output.status
            ))
        });
        self.log(format!(
            "envelope={}",
            serde_json::to_string_pretty(&envelope).unwrap()
        ));
        envelope
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        panic!(
            "{message}\nlog={} ({} bytes)",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
        );
    }

    fn log(&self, line: impl std::fmt::Display) {
        if let Ok(mut log) = OpenOptions::new().append(true).open(&self.log_path) {
            let _ = writeln!(log, "{line}");
        }
    }
}

/// What the person thread needs: the inbox, the registry, the log.
#[derive(Clone)]
struct Person {
    database: PathBuf,
    runtime_dir: PathBuf,
    log_path: PathBuf,
}

impl Person {
    fn fail(&self, message: impl std::fmt::Display) -> ! {
        panic!(
            "person: {message}\nlog={} ({} bytes)",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
        );
    }

    fn log(&self, line: impl std::fmt::Display) {
        if let Ok(mut log) = OpenOptions::new().append(true).open(&self.log_path) {
            let _ = writeln!(log, "person: {line}");
        }
    }

    /// The idle-pause markers in the browser registry.
    fn idle_pause_markers(&self) -> usize {
        fs::read_dir(self.runtime_dir.join("browser-entities"))
            .map(|dir| {
                dir.flatten()
                    .filter(|e| e.file_name().to_string_lossy().contains(".idle-pause."))
                    .count()
            })
            .unwrap_or(0)
    }
}

impl World {
    fn person(&self) -> Person {
        Person {
            database: self.database.clone(),
            runtime_dir: self.runtime_dir.clone(),
            log_path: self.log_path.clone(),
        }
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
            "the Electron automation host is unavailable ({err}); the handoff runs in it, so \
             this test cannot run without it. Build it with `yarn workspace agent-harbor-gui \
             run build:dev`"
        ));
    }
}

/// Add to the test profile an `agent` site rule for `site` as enabling a
/// site pack writes it (SITE-AREQ4): carrying the pack as its `source`.
fn add_pack_written_site_rule(world: &World, site: &str) {
    let path = world.profiles_dir.join(PROFILE).join("metadata.json");
    let mut metadata: Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read metadata.json"))
            .expect("metadata.json is JSON");
    metadata["siteModes"]["sites"]
        .as_array_mut()
        .expect("the profile's site rules")
        .push(json!({
            "site": site,
            "mode": "agent",
            "source": "site-pack:example-extension/supplier",
        }));
    fs::write(&path, serde_json::to_string_pretty(&metadata).unwrap()).expect("metadata.json");
}

// ---------------------------------------------------------------------------
// Fixture sites
// ---------------------------------------------------------------------------

/// A request a fixture site received.
#[derive(Debug, Clone)]
struct SeenRequest {
    method: String,
    target: String,
    body: String,
}

type Page = (u16, Vec<(String, String)>, String);
type Pages = Arc<dyn Fn(&str, &str, &str, &str) -> Page + Send + Sync>;

/// A loopback HTTP/1.1 fixture site recording every request.
struct FixtureSite {
    port: u16,
    requests: Arc<Mutex<Vec<SeenRequest>>>,
}

impl FixtureSite {
    /// `pages(method, target, cookie header, body)`.
    fn start(pages: Pages) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (seen, pages) = (seen.clone(), pages.clone());
                thread::spawn(move || serve(stream, &seen, &pages));
            }
        });
        Self { port, requests }
    }

    fn saw(&self, method: &str, path: &str) -> bool {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.method == method && r.target.starts_with(path))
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
    let mut cookie = String::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("cookie") {
                cookie = value.trim().to_string();
            }
        }
    }
    let mut body = vec![0u8; content_length.min(1 << 20)];
    let _ = reader.read_exact(&mut body);
    let body = String::from_utf8_lossy(&body).to_string();
    seen.lock().unwrap().push(SeenRequest {
        method: method.clone(),
        target: target.clone(),
        body: body.clone(),
    });
    let (status, headers, page) = pages(&method, &target, &cookie, &body);
    let mut response = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nContent-Type: text/html; charset=utf-8\r\n",
        page.len()
    );
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(&page);
    let mut stream = stream;
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn html(body: &str) -> Page {
    (
        200,
        Vec::new(),
        format!(
            "<!doctype html><html><head><title>fixture</title>\
             <style>body{{margin:0;font:16px sans-serif}}</style></head><body>{body}</body></html>"
        ),
    )
}

/// Where the fixture pages put their controls, in CSS pixels, so the person
/// can click them through the remote view.
const USER_FIELD: (f64, f64) = (140.0, 115.0);
const PASS_FIELD: (f64, f64) = (140.0, 175.0);
const SUBMIT_BUTTON: (f64, f64) = (100.0, 240.0);
const VERIFY_BUTTON: (f64, f64) = (140.0, 120.0);

const FIXTURE_USER: &str = "fixture-user";
const FIXTURE_PASSWORD: &str = "correct-horse-fixture";

/// A login-walled account page: signed out until the login form posts the
/// fixture credentials, which set a session cookie.
fn login_site() -> FixtureSite {
    FixtureSite::start(Arc::new(|method, target, cookie, body| {
        if method == "POST" && target == "/login" {
            let ok = body.contains(&format!("user={FIXTURE_USER}"))
                && body.contains(&format!("pass={FIXTURE_PASSWORD}"));
            if !ok {
                return html("<h1 id=\"state\">Wrong credentials</h1>");
            }
            return (
                303,
                vec![
                    ("Set-Cookie".into(), "session=ok; Path=/; HttpOnly".into()),
                    ("Location".into(), "/account".into()),
                ],
                String::new(),
            );
        }
        if cookie.contains("session=ok") {
            return html(&format!(
                "<h1 id=\"state\">Signed in as {FIXTURE_USER}</h1>"
            ));
        }
        html(
            "<h1 id=\"state\">Signed out</h1>\
             <form id=\"login\" method=\"post\" action=\"/login\">\
               <input id=\"user\" name=\"user\" autocomplete=\"off\" \
                 style=\"position:absolute;left:40px;top:100px;width:200px;height:30px\">\
               <input id=\"pass\" name=\"pass\" type=\"password\" \
                 style=\"position:absolute;left:40px;top:160px;width:200px;height:30px\">\
               <button id=\"submit\" type=\"submit\" \
                 style=\"position:absolute;left:40px;top:220px;width:120px;height:40px\">Sign in</button>\
             </form>",
        )
    }))
}

/// A product page behind a bot check: the "I am human" button posts to
/// `/verify` and reveals the content in place, without a navigation.
fn challenge_site() -> FixtureSite {
    FixtureSite::start(Arc::new(|method, target, _cookie, _body| {
        if method == "POST" && target == "/verify" {
            return (200, Vec::new(), "verified".into());
        }
        html(
            "<div id=\"challenge\"><p>Checking that you are human</p>\
               <button id=\"verify\" type=\"button\" \
                 style=\"position:absolute;left:40px;top:100px;width:200px;height:40px\" \
                 onclick=\"fetch('/verify',{method:'POST'}).then(r=>r.text()).then(t=>{\
                   if(t==='verified'){document.getElementById('content').hidden=false;\
                   document.getElementById('challenge').remove();}})\">I am human</button></div>\
             <div id=\"content\" hidden><h1 id=\"lot\">LOT-7: 8x accelerator server</h1></div>",
        )
    }))
}

// ---------------------------------------------------------------------------
// The person: inbox, remote view, WebSocket
// ---------------------------------------------------------------------------

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// The handoff requests in the inbox, newest first.
fn handoff_requests(database: &Path) -> Vec<ah_notification_routing::Notification> {
    if !database.exists() {
        return Vec::new();
    }
    runtime().block_on(async {
        let Ok(store) =
            NotificationStore::open_at_url(&format!("sqlite:{}", database.display())).await
        else {
            return Vec::new();
        };
        store
            .list_notifications(
                ORG,
                &ah_notification_routing::NotificationRecipient::Role {
                    org_id: ORG.to_string(),
                    role: "operator".to_string(),
                },
                &ah_notification_routing::ListNotificationsFilters::default(),
            )
            .await
            .unwrap_or_default()
    })
}

/// Wait for the `n`th handoff request (1-based) to appear in the inbox.
fn wait_for_request(world: &Person, n: usize) -> ah_notification_routing::Notification {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let mut rows = handoff_requests(&world.database);
        // Every handoff request, finished or not (a finished one no longer
        // carries its view URL).
        rows.retain(|row| row.payload.extras.get("answer_by").is_some());
        if rows.len() >= n {
            rows.sort_by_key(|row| row.created_at);
            return rows.swap_remove(n - 1);
        }
        if Instant::now() > deadline {
            world.fail(format!("handoff request #{n} never reached the inbox"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Answer a request the way `POST /api/v1/notifications/{id}/respond` does
/// for the signed-in person (the REST layer authenticated their UI
/// credential).
fn answer_in_inbox(database: &Path, id: uuid::Uuid, choice: &str) {
    runtime().block_on(async {
        let store = NotificationStore::open_at_url(&format!("sqlite:{}", database.display()))
            .await
            .expect("store");
        ah_notification_routing::record_person_answer(
            &store,
            &SinkRegistry::new(),
            ORG,
            id,
            ResponsePayload::Selection {
                choice_id: choice.to_string(),
            },
            ah_notification_routing::PersonAnswerVia::Inbox,
            "ui:test-person",
        )
        .await
        .expect("record response")
        .expect("the request is open");
    });
}

/// A minimal RFC 6455 client: what the control page's `new WebSocket(...)`
/// does, over a plain socket.
struct ViewSocket {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl ViewSocket {
    /// The view's own WebSocket, as its control page opens it.
    fn open(view_url: &str) -> Self {
        let url = url::Url::parse(view_url).expect("view url");
        let authority = format!(
            "{}:{}",
            url.host_str().expect("host"),
            url.port().expect("port")
        );
        let origin = format!("http://{authority}");
        Self::try_open(
            &authority,
            &format!("{}/ws", url.path()),
            &[("Origin", &origin)],
        )
        .unwrap_or_else(|head| panic!("handshake refused: {head}"))
    }

    /// A WebSocket to `path` at `authority` (`host:port`) with `headers`;
    /// the refused handshake's head otherwise.
    fn try_open(authority: &str, path: &str, headers: &[(&str, &str)]) -> Result<Self, String> {
        let stream = TcpStream::connect(authority).expect("connect view");
        stream.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        use base64::Engine as _;
        let key = base64::engine::general_purpose::STANDARD.encode(rand_bytes::<16>());
        let mut stream_w = stream.try_clone().unwrap();
        let extra: String =
            headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
        write!(
            stream_w,
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: \
             Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{extra}\r\n"
        )
        .unwrap();
        let mut socket = Self {
            stream,
            buffer: Vec::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let end = loop {
            if let Some(end) = socket.buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break end;
            }
            if Instant::now() > deadline {
                return Err("no WebSocket handshake answer".to_string());
            }
            socket.fill();
        };
        let head = String::from_utf8_lossy(&socket.buffer[..end]).to_string();
        if !head.starts_with("HTTP/1.1 101") {
            return Err(head);
        }
        socket.buffer.drain(..end + 4);
        Ok(socket)
    }

    fn fill(&mut self) {
        let mut chunk = [0u8; 65536];
        match self.stream.read(&mut chunk) {
            Ok(0) => {}
            Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
            Err(_) => {}
        }
    }

    /// The next complete frame in the buffer: (opcode, payload).
    fn take_frame(&mut self) -> Option<(u8, Vec<u8>)> {
        if self.buffer.len() < 2 {
            return None;
        }
        let opcode = self.buffer[0] & 0x0f;
        let (len, start) = match self.buffer[1] & 0x7f {
            126 if self.buffer.len() >= 4 => (
                u16::from_be_bytes([self.buffer[2], self.buffer[3]]) as usize,
                4,
            ),
            127 if self.buffer.len() >= 10 => (
                u64::from_be_bytes(self.buffer[2..10].try_into().unwrap()) as usize,
                10,
            ),
            126 | 127 => return None,
            short => (short as usize, 2),
        };
        if self.buffer.len() < start + len {
            return None;
        }
        let payload = self.buffer[start..start + len].to_vec();
        self.buffer.drain(..start + len);
        Some((opcode, payload))
    }

    /// Next text message, if one arrives before `deadline`.
    fn next_text(&mut self, deadline: Instant) -> Option<String> {
        loop {
            while let Some((opcode, payload)) = self.take_frame() {
                match opcode {
                    0x1 => return Some(String::from_utf8_lossy(&payload).to_string()),
                    0x8 => return None,
                    _ => {}
                }
            }
            if Instant::now() > deadline {
                return None;
            }
            self.fill();
        }
    }

    fn send(&mut self, message: Value) {
        let payload = message.to_string().into_bytes();
        let mask = rand_bytes::<4>();
        let mut frame = vec![0x81u8];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&frame).expect("send to view");
    }

    /// Wait for a screencast frame of the live page; returns its viewport.
    fn wait_for_frame(&mut self, world: &Person) -> (f64, f64) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while let Some(text) = self.next_text(deadline) {
            let message: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if message["type"] == "frame" {
                let data = message["data"].as_str().unwrap_or_default();
                if data.len() < 100 {
                    world.fail(format!("a frame without an image: {message}"));
                }
                return (
                    message["viewportWidth"].as_f64().unwrap_or(0.0),
                    message["viewportHeight"].as_f64().unwrap_or(0.0),
                );
            }
        }
        world.fail("the remote view sent no screencast frame");
    }

    fn click(&mut self, (x, y): (f64, f64)) {
        for action in ["move", "down", "up"] {
            self.send(json!({ "type": "mouse", "action": action, "x": x, "y": y, "button": "left", "clickCount": 1 }));
            thread::sleep(Duration::from_millis(60));
        }
    }

    fn type_text(&mut self, text: &str) {
        self.send(json!({ "type": "text", "text": text }));
        thread::sleep(Duration::from_millis(100));
    }
}

fn rand_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let seed = Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64 ^ u64::from(std::process::id());
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = (seed.rotate_left(i as u32 * 7) >> (i % 8)) as u8 ^ (i as u8).wrapping_mul(31);
    }
    out
}

/// The control page is served at the request's URL.
fn fetch_control_page(world: &Person, view_url: &str) {
    let url = url::Url::parse(view_url).expect("view url");
    let mut stream =
        TcpStream::connect((url.host_str().unwrap(), url.port().unwrap())).expect("connect");
    write!(
        stream,
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        url.path(),
        url.host_str().unwrap(),
        url.port().unwrap()
    )
    .unwrap();
    let mut body = String::new();
    let _ = stream.read_to_string(&mut body);
    if !body.starts_with("HTTP/1.1 200") || !body.contains("<canvas") {
        world.fail(format!(
            "the remote view's control page did not load: {:.200}",
            body
        ));
    }
}

fn timestamp(record: &Value, key: &str) -> chrono::DateTime<Utc> {
    chrono::DateTime::parse_from_rfc3339(record[key].as_str().unwrap_or_default())
        .unwrap_or_else(|err| panic!("{key} is not a timestamp ({err}): {record}"))
        .with_timezone(&Utc)
}

fn handoff_events(envelope: &Value) -> Vec<Value> {
    envelope["events"]
        .as_array()
        .map(|events| events.iter().filter(|e| e["type"] == "handoff").cloned().collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// AH-Browser M11's deferred test: cookies cleared (a fresh profile), the
/// script navigates to a fixture login page and calls
/// `requestHumanAttention(kind=login_expired)`; the person opens the
/// screencast URL, types the credentials through the remote view, and the
/// script resumes and observes the logged-in state.
#[test]
fn e2e_login_handoff_via_cdp_screencast() {
    let world = World::new("e2e_login_handoff_via_cdp_screencast");
    require_automation_host(&world);
    let site = login_site();
    let base = format!("http://login.localhost:{}", site.port);

    let script = format!(
        r#"
const BASE = {base:?};
await browser.goto(BASE + '/account');
const before = await browser.evaluate('document.getElementById("state").textContent');
await ah.requestHumanAttention({{
  kind: 'login_expired',
  title: 'Sign in to the fixture site',
  body: 'The session expired; please sign in.',
  expect_response: false,
  urgency: 'high',
  expires_in_secs: 180,
}});
const after = await browser.evaluate('document.getElementById("state").textContent');
ah.reportHandoffOutcome(after.startsWith('Signed in'), after);
return {{ before, after, path: await browser.evaluate('location.pathname') }};
"#
    );

    let person = {
        let world = world.person();
        let site_requests = site.requests.clone();
        thread::spawn(move || {
            let request = wait_for_request(&world, 1);
            let paused = world.idle_pause_markers();
            let view_url = request.payload.extras["visual_handoff_url"]
                .as_str()
                .expect("visual_handoff_url")
                .to_string();
            world.log(format!("person: request {} view {view_url}", request.id));
            fetch_control_page(&world, &view_url);
            let mut view = ViewSocket::open(&view_url);
            let viewport = view.wait_for_frame(&world);
            view.click(USER_FIELD);
            view.type_text(FIXTURE_USER);
            view.click(PASS_FIELD);
            view.type_text(FIXTURE_PASSWORD);
            view.click(SUBMIT_BUTTON);
            let deadline = Instant::now() + Duration::from_secs(20);
            while !site_requests.lock().unwrap().iter().any(|r| r.method == "POST") {
                if Instant::now() > deadline {
                    world.fail("the person's sign-in never reached the site");
                }
                thread::sleep(Duration::from_millis(100));
            }
            // Let the redirect land before handing back.
            thread::sleep(Duration::from_millis(1500));
            view.send(json!({ "type": "done" }));
            (request, paused, viewport)
        })
    };

    let envelope = world.run_script("login-handoff", &script);
    let (request, paused_during_wait, viewport) =
        person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    if payload["before"] != "Signed out" {
        world.fail(format!("cookies were not cleared: {payload}"));
    }
    if payload["after"] != format!("Signed in as {FIXTURE_USER}") || payload["path"] != "/account" {
        world.fail(format!(
            "the script did not observe the logged-in state: {payload}"
        ));
    }
    let login = site
        .requests()
        .into_iter()
        .find(|r| r.method == "POST" && r.target == "/login")
        .unwrap_or_else(|| world.fail("no POST /login"));
    if !login.body.contains(FIXTURE_USER) || !login.body.contains(FIXTURE_PASSWORD) {
        world.fail(format!(
            "the credentials typed in the view were not submitted: {}",
            login.body
        ));
    }
    if viewport.0 < 100.0 || viewport.1 < 100.0 {
        world.fail(format!("the screencast reported no viewport: {viewport:?}"));
    }

    // The request in the inbox: the login_expired kind, the screencast URL,
    // answered (Completed), with its measurements.
    if request.kind != NotificationKind::AutomationLoginExpired {
        world.fail(format!("wrong notification kind: {:?}", request.kind));
    }
    if paused_during_wait == 0 {
        world.fail("the instance's idle reaper was not paused while the person worked");
    }
    if world.person().idle_pause_markers() != 0 {
        world.fail("the idle reaper stayed paused after the handoff");
    }
    let stored = handoff_requests(&world.database)
        .into_iter()
        .find(|row| row.id == request.id)
        .unwrap_or_else(|| world.fail("the request vanished"));
    if stored.state != NotificationState::Completed {
        world.fail(format!(
            "the request should be completed: {:?}",
            stored.state
        ));
    }
    let record = &stored.payload.extras["handoff"];
    world.log(format!("stored handoff={record}"));
    if record["outcome"] != "done"
        || record["kind"] != "login_expired"
        || record["site"] != "login.localhost"
        || record["takeover_via"] != "remote_view"
        || record["completed"] != true
        || record["completion_source"] != "script"
    {
        world.fail(format!("unexpected handoff record: {record}"));
    }
    let (raised, taken, finished) = (
        timestamp(record, "challenge_raised_at"),
        timestamp(record, "taken_over_at"),
        timestamp(record, "finished_at"),
    );
    if !(raised <= taken && taken <= finished) {
        world.fail(format!("timings out of order: {record}"));
    }
    let events = handoff_events(&envelope);
    if events.len() != 1 || events[0]["notification_id"] != request.id.to_string() {
        world.fail(format!(
            "the run's events should carry the handoff: {events:?}"
        ));
    }
}

/// On a fixture challenge page the handoff request opens, a scripted person
/// completes the challenge in the live view and answers the request in the
/// inbox, the agent resumes on the same page (no reload: its own marker on
/// the page survives), and the three timings are recorded and exported.
#[test]
fn browser_challenge_handoff_records_timings() {
    let world = World::new("browser_challenge_handoff_records_timings");
    require_automation_host(&world);
    let site = challenge_site();
    let base = format!("http://shop.localhost:{}", site.port);

    let script = format!(
        r#"
const BASE = {base:?};
await browser.goto(BASE + '/item');
const challenged = await browser.evaluate('!!document.getElementById("challenge")');
await browser.evaluate('(window.__agentMarker = "agent-was-here", true)');
await ah.requestHumanAttention({{
  kind: 'captcha',
  title: 'Bot check on the dealer shop',
  expect_response: false,
  expires_in_secs: 180,
}});
const marker = await browser.evaluate('window.__agentMarker || null');
const lot = await browser.evaluate('document.getElementById("lot") && !document.getElementById("content").hidden ? document.getElementById("lot").textContent : null');
ah.reportHandoffOutcome(lot !== null, 'lot visible');
return {{ challenged, marker, lot }};
"#
    );

    const TAKEOVER_DELAY: Duration = Duration::from_millis(1500);
    const PERSON_WORK: Duration = Duration::from_millis(1200);
    let person = {
        let world = world.person();
        let site_requests = site.requests.clone();
        thread::spawn(move || {
            let request = wait_for_request(&world, 1);
            // The person notices the request a little later.
            thread::sleep(TAKEOVER_DELAY);
            let view_url =
                request.payload.extras["visual_handoff_url"].as_str().unwrap().to_string();
            let mut view = ViewSocket::open(&view_url);
            view.wait_for_frame(&world);
            thread::sleep(PERSON_WORK);
            view.click(VERIFY_BUTTON);
            let deadline = Instant::now() + Duration::from_secs(20);
            while !site_requests.lock().unwrap().iter().any(|r| r.method == "POST") {
                if Instant::now() > deadline {
                    world.fail("the person's click never reached the site");
                }
                thread::sleep(Duration::from_millis(100));
            }
            thread::sleep(Duration::from_millis(500));
            // Done, answered from the inbox rather than the view.
            answer_in_inbox(&world.database, request.id, "done");
            drop(view);
            request
        })
    };

    let envelope = world.run_script("challenge-handoff", &script);
    let request = person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    if payload["challenged"] != true
        || payload["marker"] != "agent-was-here"
        || payload["lot"] != "LOT-7: 8x accelerator server"
    {
        world.fail(format!(
            "the agent did not resume on the same, cleared page: {payload}"
        ));
    }
    if !site.saw("POST", "/verify") {
        world.fail("the challenge was not solved on the site");
    }
    if request.kind != NotificationKind::AutomationCaptcha {
        world.fail(format!("wrong notification kind: {:?}", request.kind));
    }

    // The three timings, in the request itself.
    let stored = handoff_requests(&world.database)
        .into_iter()
        .find(|row| row.id == request.id)
        .unwrap_or_else(|| world.fail("the request vanished"));
    let record = &stored.payload.extras["handoff"];
    world.log(format!("stored handoff={record}"));
    let takeover = record["challenge_to_takeover_secs"].as_f64().unwrap_or(-1.0);
    let person_secs = record["person_secs"].as_f64().unwrap_or(-1.0);
    if takeover < TAKEOVER_DELAY.as_secs_f64() - 0.05 || takeover > 60.0 {
        world.fail(format!(
            "challenge-to-takeover not recorded as measured: {record}"
        ));
    }
    if person_secs < PERSON_WORK.as_secs_f64() || person_secs > 60.0 {
        world.fail(format!(
            "the person's time not recorded as measured: {record}"
        ));
    }
    if (record["person_minutes"].as_f64().unwrap_or(-1.0) - person_secs / 60.0).abs() > 1e-6 {
        world.fail(format!(
            "person_minutes does not match person_secs: {record}"
        ));
    }
    if record["completed"] != true
        || record["outcome"] != "done"
        || record["takeover_via"] != "remote_view"
        || record["site"] != "shop.localhost"
        || record["kind"] != "captcha"
    {
        world.fail(format!("unexpected handoff record: {record}"));
    }

    // Exportable: CSV and JSON through `ah browser handoffs export`.
    let csv = world.run(
        "export-csv",
        &[
            "browser",
            "handoffs",
            "export",
            "--format",
            "csv",
            "--site",
            "shop.localhost",
        ],
        "",
    );
    let csv_text = String::from_utf8_lossy(&csv.stdout).to_string();
    let mut lines = csv_text.lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    let rows: Vec<Vec<&str>> = lines.map(|line| line.split(',').collect()).collect();
    if !csv.status.success() || rows.len() != 1 {
        world.fail(format!("the CSV export should have one row: {csv_text}"));
    }
    let column = |name: &str| {
        let index = header
            .iter()
            .position(|h| *h == name)
            .unwrap_or_else(|| world.fail(format!("CSV has no {name} column: {header:?}")));
        rows[0][index].to_string()
    };
    if column("site") != "shop.localhost"
        || column("completed") != "true"
        || column("notification_id") != request.id.to_string()
        || column("challenge_to_takeover_secs").parse::<f64>().unwrap_or(-1.0) < 1.0
        || column("person_minutes").parse::<f64>().unwrap_or(-1.0) <= 0.0
    {
        world.fail(format!(
            "the CSV row does not carry the measurements: {csv_text}"
        ));
    }
    let json_out = world.run(
        "export-json",
        &["browser", "handoffs", "export", "--format", "json"],
        "",
    );
    let exported: Value = serde_json::from_slice(&json_out.stdout)
        .unwrap_or_else(|err| world.fail(format!("JSON export is not JSON: {err}")));
    if exported["handoffs"].as_array().map(Vec::len) != Some(1)
        || exported["sites"][0]["site"] != "shop.localhost"
        || exported["sites"][0]["completed"] != 1
    {
        world.fail(format!("unexpected JSON export: {exported}"));
    }
}

/// Only the person completes a handoff (`specs/Browser-Automation/Browser-Command.md`
/// § "Who can answer"). While the script waits, an agent-side process tries
/// every way it has: an ordinary answer through the notification library
/// (what the daemon's `/respond` does without a person's credential, and any
/// `ah` command would do) is refused and the request stays open; the remote
/// view refuses a wrong token; the script itself has no answer call. The
/// person's Done in the view then completes it. The run is traced at
/// `trace` level, and neither the trace log nor the run's output carries the
/// view's token, which leaves the store when the handoff ends.
#[test]
fn browser_handoff_is_answered_only_by_the_person() {
    let world = World::new("browser_handoff_is_answered_only_by_the_person");
    require_automation_host(&world);
    let site = challenge_site();
    let base = format!("http://shop.localhost:{}", site.port);
    let script = format!(
        r#"
const BASE = {base:?};
await browser.goto(BASE + '/item');
const answerCalls = Object.keys(ah).sort();
await ah.requestHumanAttention({{ kind: 'captcha', title: 'Only the person', expires_in_secs: 180 }});
return {{ answerCalls, url: await browser.evaluate('location.pathname') }};
"#
    );

    let person = {
        let world = world.person();
        thread::spawn(move || {
            let request = wait_for_request(&world, 1);
            let view_url =
                request.payload.extras["visual_handoff_url"].as_str().unwrap().to_string();
            // An agent-side answer through the library is refused.
            let refused = runtime().block_on(async {
                let store =
                    NotificationStore::open_at_url(&format!("sqlite:{}", world.database.display()))
                        .await
                        .expect("store");
                ah_notification_routing::record_response(
                    &store,
                    &SinkRegistry::new(),
                    ORG,
                    request.id,
                    ResponsePayload::Selection {
                        choice_id: "done".to_string(),
                    },
                    None,
                )
                .await
            });
            if !matches!(
                refused,
                Err(ah_notification_routing::RouterError::PersonAnswerRequired(
                    _
                ))
            ) {
                world.fail(format!("an agent-side answer was not refused: {refused:?}"));
            }
            // The view refuses a URL without its token.
            let url = url::Url::parse(&view_url).unwrap();
            let mut stream =
                TcpStream::connect((url.host_str().unwrap(), url.port().unwrap())).unwrap();
            write!(
                stream,
                "GET /handoff/{} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
                "0".repeat(64),
                url.host_str().unwrap(),
                url.port().unwrap()
            )
            .unwrap();
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer);
            if answer.starts_with("HTTP/1.1 200") {
                world.fail("the remote view served a request without its token");
            }
            thread::sleep(Duration::from_millis(800));
            let open = handoff_requests(&world.database)
                .into_iter()
                .find(|row| row.id == request.id)
                .unwrap_or_else(|| world.fail("the request vanished"));
            if open.state == NotificationState::Completed {
                world.fail("the refused answer completed the request");
            }
            // The person: Done in the view.
            let mut view = ViewSocket::open(&view_url);
            view.wait_for_frame(&world);
            view.send(json!({ "type": "done" }));
            thread::sleep(Duration::from_millis(300));
            (request, view_url)
        })
    };

    let trace_dir = world.tmp.path().join("trace");
    fs::create_dir_all(&trace_dir).unwrap();
    // `RUST_LOG` wins over `--log-level` (`ah_logging::init_to_file`), and
    // the test environment may set it lower.
    let output = world.run_with_env(
        "person-only",
        &[
            "--log-level",
            "trace",
            "--log-dir",
            trace_dir.to_str().unwrap(),
            "--log-file",
            "ah-trace.log",
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "240",
        ],
        &script,
        &[("RUST_LOG", "trace")],
    );
    let (request, view_url) =
        person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let envelope: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| world.fail(format!("stdout is not the JSON envelope ({err})")));
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    // `solveCaptcha` asks the host for a solver or hands off; it answers
    // nothing either.
    if payload["answerCalls"]
        != json!([
            "reportHandoffOutcome",
            "requestHumanAttention",
            "solveCaptcha"
        ])
        || payload["url"] != "/item"
    {
        world.fail(format!("unexpected payload: {payload}"));
    }
    let stored = handoff_requests(&world.database)
        .into_iter()
        .find(|row| row.id == request.id)
        .unwrap_or_else(|| world.fail("the request vanished"));
    let extras = &stored.payload.extras;
    world.log(format!("stored extras={extras}"));
    if extras["handoff"]["outcome"] != "done"
        || extras["person_answer"]["via"] != "remote_view"
        || extras.get("visual_handoff_url").is_some()
    {
        world.fail(format!(
            "the person's answer was not recorded as theirs, or the view URL outlived the \
             handoff: {extras}"
        ));
    }

    // The token is nowhere in the trace log or the run's output.
    let token = view_url.rsplit('/').next().unwrap().to_string();
    if token.len() != 64 {
        world.fail(format!("unexpected view URL shape: {view_url}"));
    }
    let mut traced = String::new();
    for entry in walk_files(&trace_dir) {
        traced.push_str(&fs::read_to_string(&entry).unwrap_or_default());
    }
    world.log(format!("trace log bytes={}", traced.len()));
    if !traced.contains("Received from Electron") {
        world.fail("the run was not traced at trace level; the redaction is untested");
    }
    if !traced.contains("/handoff/<redacted>") {
        world.fail("the traced host request does not show the redacted view URL");
    }
    for (what, text) in [
        ("the trace log", traced.as_str()),
        ("stdout", &String::from_utf8_lossy(&output.stdout)),
        ("stderr", &String::from_utf8_lossy(&output.stderr)),
    ] {
        if text.contains(&token) {
            world.fail(format!("{what} carries the view's token"));
        }
    }
}

/// Every regular file under `dir`.
fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk_files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The ways a handoff ends without the person finishing it: it expires with
/// nobody taking it, and the person declines it in the view. The script's
/// promise rejects with a typed code each time, the agent stays on its page,
/// and each handoff is recorded as not completed.
#[test]
fn browser_handoff_timeout_and_decline_are_recorded() {
    let world = World::new("browser_handoff_timeout_and_decline_are_recorded");
    require_automation_host(&world);
    let site = challenge_site();
    let base = format!("http://shop.localhost:{}", site.port);

    let script = format!(
        r#"
const BASE = {base:?};
await browser.goto(BASE + '/item');
const outcomes = [];
for (const expires of [2, 120]) {{
  try {{
    await ah.requestHumanAttention({{ kind: 'captcha', title: 'Bot check ' + expires, expires_in_secs: expires }});
    outcomes.push('resolved');
  }} catch (e) {{
    outcomes.push(e.code);
  }}
}}
return {{ outcomes, url: await browser.evaluate('location.pathname') }};
"#
    );

    let person = {
        let world = world.person();
        thread::spawn(move || {
            // Nobody takes the first one; the second is declined in the view.
            let second = wait_for_request(&world, 2);
            let mut view =
                ViewSocket::open(second.payload.extras["visual_handoff_url"].as_str().unwrap());
            view.wait_for_frame(&world);
            view.send(json!({ "type": "decline" }));
            thread::sleep(Duration::from_millis(500));
        })
    };

    let envelope = world.run_script("timeout-and-decline", &script);
    person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    if payload["outcomes"] != json!(["HANDOFF_TIMEOUT", "HANDOFF_DECLINED"])
        || payload["url"] != "/item"
    {
        world.fail(format!("unexpected outcomes: {payload}"));
    }
    let mut records: Vec<Value> = handoff_requests(&world.database)
        .into_iter()
        .map(|row| {
            let mut record = row.payload.extras["handoff"].clone();
            record["state"] = json!(format!("{:?}", row.state));
            record
        })
        .collect();
    records.sort_by_key(|r| r["challenge_raised_at"].as_str().unwrap_or_default().to_string());
    world.log(format!("records={records:?}"));
    if records.len() != 2
        || records[0]["outcome"] != "timeout"
        || records[0]["state"] != "Expired"
        || records[0]["completed"] != false
        || records[0].get("taken_over_at").is_some()
        || records[1]["outcome"] != "declined"
        || records[1]["completed"] != false
        || records[1]["takeover_via"] != "remote_view"
    {
        world.fail(format!("unexpected records: {records:?}"));
    }
}

/// `browser_challenge_handoff_records_timings` on a **durable** instance
/// (`ah browser instance new`, then `run-script --instance`): the script runs
/// in the instance's long-lived host, which forwards the Electron host's
/// `requestHumanAttention` to the `ah` that sent the script
/// (`crates/ah-cli/src/browser_host.rs`, "Handoffs through the host"). The
/// request reaches the inbox, the person solves the check through the remote
/// view, the script resumes on the same page, the timings are recorded, the
/// reaper is paused while the person works (longer than the instance's idle
/// timeout), and the instance is still alive and on that page afterwards.
#[test]
fn browser_durable_instance_handoff_records_timings() {
    let world = World::new("browser_durable_instance_handoff_records_timings");
    require_automation_host(&world);
    let site = challenge_site();
    let base = format!("http://shop.localhost:{}", site.port);

    // Short on purpose: the person below takes longer than this, and the
    // instance must survive it because the reaper is paused.
    const IDLE_TIMEOUT_SECS: u64 = 5;
    let created = world.run(
        "instance-new",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            PROFILE,
            "--name",
            "durable-handoff",
            "--idle-timeout",
            &IDLE_TIMEOUT_SECS.to_string(),
        ],
        "",
    );
    if !created.status.success() {
        world.fail("`ah browser instance new` failed");
    }

    let script = format!(
        r#"
const BASE = {base:?};
await browser.goto(BASE + '/item');
const challenged = await browser.evaluate('!!document.getElementById("challenge")');
await browser.evaluate('(window.__agentMarker = "agent-was-here", true)');
await ah.requestHumanAttention({{
  kind: 'captcha',
  title: 'Bot check on the dealer shop (durable)',
  expect_response: false,
  expires_in_secs: 180,
}});
const marker = await browser.evaluate('window.__agentMarker || null');
const lot = await browser.evaluate('document.getElementById("lot") && !document.getElementById("content").hidden ? document.getElementById("lot").textContent : null');
ah.reportHandoffOutcome(lot !== null, 'lot visible');
return {{ challenged, marker, lot }};
"#
    );

    const TAKEOVER_DELAY: Duration = Duration::from_millis(1500);
    // With the takeover delay, past the idle timeout.
    const PERSON_WORK: Duration = Duration::from_millis(IDLE_TIMEOUT_SECS * 1000 + 1500);
    let person = {
        let world = world.person();
        let site_requests = site.requests.clone();
        thread::spawn(move || {
            let request = wait_for_request(&world, 1);
            thread::sleep(TAKEOVER_DELAY);
            let paused_at_takeover = world.idle_pause_markers();
            let view_url =
                request.payload.extras["visual_handoff_url"].as_str().unwrap().to_string();
            let mut view = ViewSocket::open(&view_url);
            view.wait_for_frame(&world);
            thread::sleep(PERSON_WORK);
            let paused_while_working = world.idle_pause_markers();
            view.click(VERIFY_BUTTON);
            let deadline = Instant::now() + Duration::from_secs(20);
            while !site_requests.lock().unwrap().iter().any(|r| r.method == "POST") {
                if Instant::now() > deadline {
                    world.fail("the person's click never reached the site");
                }
                thread::sleep(Duration::from_millis(100));
            }
            thread::sleep(Duration::from_millis(500));
            // Done, through the view this time.
            view.send(json!({ "type": "done" }));
            thread::sleep(Duration::from_millis(300));
            drop(view);
            (request, paused_at_takeover, paused_while_working)
        })
    };

    let output = world.run(
        "durable-challenge-handoff",
        &[
            "browser",
            "run-script",
            "--instance",
            "durable-handoff",
            "--json",
            "--timeout",
            "240",
        ],
        &script,
    );
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        world.fail(format!(
            "stdout is not the JSON envelope ({err}); status {}",
            output.status
        ))
    });
    world.log(format!("envelope={envelope}"));
    let (request, paused_at_takeover, paused_while_working) =
        person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    if payload["challenged"] != true
        || payload["marker"] != "agent-was-here"
        || payload["lot"] != "LOT-7: 8x accelerator server"
    {
        world.fail(format!(
            "the agent did not resume on the same, cleared page: {payload}"
        ));
    }
    if paused_at_takeover == 0 || paused_while_working == 0 {
        world.fail(format!(
            "the idle reaper was not paused during the handoff \
             ({paused_at_takeover} markers at takeover, {paused_while_working} while working)"
        ));
    }
    if world.person().idle_pause_markers() != 0 {
        world.fail("the idle reaper is still paused after the handoff");
    }
    if request.kind != NotificationKind::AutomationCaptcha {
        world.fail(format!("wrong notification kind: {:?}", request.kind));
    }
    let events = handoff_events(&envelope);
    if events.len() != 1 || events[0]["outcome"] != "done" {
        world.fail(format!("the run's envelope lacks the handoff: {events:?}"));
    }

    let stored = handoff_requests(&world.database)
        .into_iter()
        .find(|row| row.id == request.id)
        .unwrap_or_else(|| world.fail("the request vanished"));
    let record = &stored.payload.extras["handoff"];
    world.log(format!("stored handoff={record}"));
    let takeover = record["challenge_to_takeover_secs"].as_f64().unwrap_or(-1.0);
    let person_secs = record["person_secs"].as_f64().unwrap_or(-1.0);
    if takeover < TAKEOVER_DELAY.as_secs_f64() - 0.05 || takeover > 60.0 {
        world.fail(format!(
            "challenge-to-takeover not recorded as measured: {record}"
        ));
    }
    if person_secs < PERSON_WORK.as_secs_f64() || person_secs > 90.0 {
        world.fail(format!(
            "the person's time not recorded as measured: {record}"
        ));
    }
    if record["completed"] != true
        || record["completion_source"] != "script"
        || record["outcome"] != "done"
        || record["takeover_via"] != "remote_view"
        || record["site"] != "shop.localhost"
        || record["instance_id"].as_str().unwrap_or_default().is_empty()
    {
        world.fail(format!("unexpected handoff record: {record}"));
    }

    // The instance outlived a handoff longer than its idle timeout and still
    // holds the page the person cleared.
    let after = world.run(
        "eval-after",
        &[
            "browser",
            "eval",
            "--instance",
            "durable-handoff",
            "--json",
            "--js",
            "document.getElementById('lot') ? document.getElementById('lot').textContent : null",
        ],
        "",
    );
    let after: Value = serde_json::from_slice(&after.stdout)
        .unwrap_or_else(|err| world.fail(format!("eval after the handoff is not JSON: {err}")));
    if after["status"] != "ok"
        || after["result"]["payload"]["value"] != "LOT-7: 8x accelerator server"
    {
        world.fail(format!(
            "the durable instance did not keep its page after the handoff: {after}"
        ));
    }
}

// ---------------------------------------------------------------------------
// Inside an agent session: the daemon runs the browser
// ---------------------------------------------------------------------------

/// A real daemon (`Server::with_state` over `DefaultServerDependencies` and a
/// real SQLite file) on loopback, with its token-only session listener, as an
/// agent session reaches it (`AH_SESSION_TOKEN`, `AH_DAEMON_SESSION_URL`),
/// and the browser hosts `ah daemon` installs
/// (`ah_cli::browser_session::DaemonBrowserHosts`): each session run starts
/// the real `ah browser internal-run` helper outside every sandbox, with this
/// world's profiles and registry. The configuration offers the profile to
/// agents (`browser-profile:handoff`); a session's launch grant decides
/// whether it may drive it.
struct Daemon {
    base: String,
    /// `AH_DAEMON_SESSION_URL`, as `SessionCapabilities` writes it.
    session_url: String,
    /// The main listener's port. Only the macOS Seatbelt test reads it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    main_port: u16,
    state: ah_rest_server::state::AppState,
    runtime: tokio::runtime::Runtime,
}

impl Daemon {
    /// A daemon of `world` whose database is `database`.
    fn start(world: &World, database: &Path) -> Self {
        Self::start_with_env(world, database, &[])
    }

    /// [`Self::start`], with `helper_env` set for every browser helper the
    /// daemon starts (as `ah daemon` passes its own environment on).
    fn start_with_env(world: &World, database: &Path, helper_env: &[(&str, &str)]) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        if let Some(parent) = database.parent() {
            fs::create_dir_all(parent).expect("daemon dir");
        }
        // The daemon's user is the one whose home the helpers run with: its
        // configuration names the captcha solver and the user's own cap,
        // which the daemon, holding the ledger, reads
        // (`ah_rest_server::captcha_ledger::resolve_provider`).
        let user_config_path = helper_env
            .iter()
            .find(|(key, _)| *key == "AH_HOME")
            .map(|(_, home)| Path::new(home).join("config.toml"));
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: database.to_string_lossy().to_string(),
            recordings_dir: Some(database.with_file_name("recordings")),
            user_config_path,
            ..ah_rest_server::ServerConfig::default()
        };
        let user = json!({ "data-sources": { format!("browser-profile:{PROFILE}"): { "agent-access": "granted" } } });
        let policy = ah_config_types::data_sources::DataAccessPolicy::from_layers([(
            "user",
            ah_config_types::policy_floor::ConfigScopeTier::Configured,
            &user,
        )])
        .expect("policy");
        let ah = assert_cmd::cargo::cargo_bin("ah");
        let (base, session_url, main_port, state) = runtime.block_on(async {
            let deps = ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(
                config.clone(),
            )
            .await
            .expect("deps");
            let (mut state, _aborts) = deps.into_state_with_abort_handles();
            state.data_access =
                Arc::new(ah_rest_server::data_access::DataAccess::with_policy(policy));
            let store = state.notification_routes.clone().expect("store");
            // Both listeners are bound first, as `ah daemon` binds them, so
            // the hosts can name the daemon's ports to their browsers.
            let main_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("main");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
            let main_port = main_listener.local_addr().expect("main addr").port();
            let session_port = listener.local_addr().expect("listener addr").port();
            // The environment `ah daemon` would have: this world's profiles,
            // registry and temporary directory. Nothing turns Chromium's
            // sandbox off (the hosts remove ELECTRON_DISABLE_SANDBOX anyway).
            let hosts =
                ah_cli::browser_session::DaemonBrowserHosts::new(ah, database.to_path_buf())
                    .with_env(
                        "AGENT_BROWSER_PROFILES_DIR",
                        world.profiles_dir.to_string_lossy(),
                    )
                    .with_env(
                        "AH_AUTOMATION_SESSIONS_DIR",
                        world.runtime_dir.to_string_lossy(),
                    )
                    .with_env("TMPDIR", world.tmp.path().to_string_lossy())
                    .with_current_dir(repo_root())
                    .with_store(store)
                    .with_daemon_ports([main_port, session_port])
                    .with_ledger_url(format!("http://127.0.0.1:{main_port}"))
                    .with_handoff_hosts(Arc::clone(&state.handoff_hosts))
                    .with_ledger(database.with_file_name("browser-session-instances.json"));
            let hosts = helper_env
                .iter()
                .fold(hosts, |hosts, (key, value)| hosts.with_env(*key, *value));
            state.browser_hosts = Some(Arc::new(hosts));
            // As `ah daemon` does: an ended session's kept instances stop.
            let _ = ah_rest_server::browser_hosts::spawn_session_reaper(state.clone());
            let cloned = state.clone();
            let mut config = config.clone();
            config.bind_addr = main_listener.local_addr().expect("main addr");
            let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
            let bound = server.bind_with_listener(main_listener).await.expect("bind");
            let base = format!("http://{}", bound.local_addr());
            let session_url = ah_rest_server::data_auth::session_listener_url(
                listener.local_addr().expect("addr"),
            );
            let bound = bound.with_session_listener(listener);
            tokio::spawn(async move {
                let _ = bound.serve().await;
            });
            let http = reqwest::Client::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while !http
                .get(format!("{base}/api/v1/healthz"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the daemon did not start"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            (base, session_url, main_port, cloned)
        });
        Self {
            base,
            session_url,
            main_port,
            state,
            runtime,
        }
    }

    /// A live session's id and capability token, its launch granting
    /// `sources`.
    fn session(&self, sources: &[&str]) -> (String, String) {
        let id = self.runtime.block_on(async {
            self.state
                .session_store
                .create_session(&task_request())
                .await
                .expect("session")
                .pop()
                .expect("id")
        });
        let sources: Vec<String> = sources.iter().map(|source| source.to_string()).collect();
        let token = self
            .state
            .sdk_tokens
            .mint_session_capability_token(&id, &sources)
            .expect("token");
        (id, token)
    }

    /// End session `id`, as its launch's end records it.
    fn end_session(&self, id: &str) {
        self.runtime.block_on(async {
            let store = &self.state.session_store;
            let mut session = store.get_session(id).await.expect("get").expect("session");
            session.session.status = ah_rest_api_contract::SessionStatus::Completed;
            store.update_session(id, &session).await.expect("update");
        });
    }

    /// The person's UI credential (what the desktop app holds).
    fn gui_token(&self) -> String {
        self.state
            .ui_auth
            .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
            .expect("mint")
    }

    /// Every handoff request in the daemon's inbox.
    fn handoff_requests(&self) -> Vec<ah_notification_routing::Notification> {
        let store = self.state.notification_routes.clone().expect("store");
        self.runtime.block_on(async move {
            store
                .list_notifications(
                    ORG,
                    &ah_notification_routing::NotificationRecipient::Role {
                        org_id: ORG.to_string(),
                        role: "operator".to_string(),
                    },
                    &ah_notification_routing::ListNotificationsFilters::default(),
                )
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|row| row.payload.extras.get("answer_by").is_some())
                .collect()
        })
    }
}

/// The source that grants the fixture profile.
fn profile_grant() -> String {
    format!("browser-profile:{PROFILE}")
}

fn task_request() -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType};
    ah_rest_api_contract::CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "browser handoff fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("handoff-fixture".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The `n`th handoff request in the daemon's inbox (1-based, by creation).
fn wait_for_daemon_request(daemon: &Daemon, person: &Person, n: usize) -> uuid::Uuid {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let mut rows = daemon.handoff_requests();
        if rows.len() >= n {
            rows.sort_by_key(|row| row.created_at);
            return rows[n - 1].id;
        }
        if Instant::now() > deadline {
            person.fail(format!(
                "handoff request #{n} never reached the daemon's inbox"
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The person answers in the signed-in inbox: `/respond` with their UI token.
fn respond_in_daemon_inbox(daemon: &Daemon, gui_token: &str, id: uuid::Uuid, choice: &str) {
    let status = daemon.runtime.block_on(async {
        reqwest::Client::new()
            .post(format!("{}/api/v1/notifications/{id}/respond", daemon.base))
            .header("authorization", format!("AhUiToken {gui_token}"))
            .json(&json!({ "kind": "selection", "choice_id": choice }))
            .send()
            .await
            .expect("respond")
            .status()
    });
    assert!(
        status.is_success(),
        "the person's inbox answer was refused: {status}"
    );
}

/// One GET of the daemon's proxy of handoff `id`'s live page, with `headers`.
fn proxied_page(
    daemon: &Daemon,
    id: uuid::Uuid,
    headers: &[(&str, &str)],
) -> (u16, String, String) {
    daemon.runtime.block_on(async {
        let mut request = reqwest::Client::new().get(format!(
            "{}/api/v1/notifications/{id}/remote-view",
            daemon.base
        ));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.expect("proxied page");
        let status = response.status().as_u16();
        let csp = response
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        (status, csp, response.text().await.unwrap_or_default())
    })
}

/// The one-time socket ticket the daemon put in a proxied page.
fn view_ticket(page: &str) -> Option<String> {
    let start = page.find(r#"<meta name="ah-view-ticket" content=""#)?
        + r#"<meta name="ah-view-ticket" content=""#.len();
    let rest = &page[start..];
    let ticket = &rest[..rest.find('"')?];
    ticket.bytes().all(|b| b.is_ascii_hexdigit()).then(|| ticket.to_string())
}

/// The live page's processes: every Electron process below this test
/// process (the daemon's helpers run as its children here, as they run as
/// `ah daemon`'s), each with its ancestors' command lines.
fn electron_processes() -> Vec<(String, Vec<String>)> {
    let listing = Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=,ppid=,command="])
        .output()
        .expect("ps");
    let mut parents = std::collections::HashMap::new();
    let mut commands = std::collections::HashMap::new();
    for line in String::from_utf8_lossy(&listing.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Ok(pid), Ok(ppid)) = (pid.parse::<u32>(), ppid.parse::<u32>()) else {
            continue;
        };
        parents.insert(pid, ppid);
        commands.insert(pid, fields.collect::<Vec<_>>().join(" "));
    }
    let me = std::process::id();
    let mut found = Vec::new();
    for (pid, command) in &commands {
        if !command.contains("--type=") {
            continue;
        }
        let mut ancestors = Vec::new();
        let mut cursor = *pid;
        let mut ours = false;
        while let Some(parent) = parents.get(&cursor).copied() {
            if parent == me {
                ours = true;
                break;
            }
            if parent <= 1 || ancestors.len() > 32 {
                break;
            }
            ancestors.push(commands.get(&parent).cloned().unwrap_or_default());
            cursor = parent;
        }
        if ours {
            found.push((command.clone(), ancestors));
        }
    }
    found
}

/// Whether a process command line is the agent's side of the launch: `ah
/// claude` (a `claude` argument) or the stand-in agent program
/// (`browser-agent`, `prober`, run by path). Whole arguments are compared,
/// by file name, so a checkout or target directory whose path merely
/// contains one of these names (say `.../acq-browser-agent-harbor/...`) is
/// not taken for the agent.
fn is_agent_launch(command: &str) -> bool {
    command.split_whitespace().any(|arg| {
        let name = arg.rsplit('/').next().unwrap_or(arg);
        arg == "claude" || name == "browser-agent" || name == "prober"
    })
}

/// [`is_agent_launch`] matches whole arguments only.
#[test]
fn an_agent_launch_is_told_by_its_arguments_not_by_paths_containing_the_names() {
    assert!(is_agent_launch("/x/target/debug/ah claude --no-sandbox"));
    assert!(is_agent_launch("/bin/sh /tmp/run/browser-agent --flag"));
    assert!(is_agent_launch("/tmp/run/prober"));
    assert!(!is_agent_launch(
        "/tmp/acq-browser-agent-harbor/target/debug/ah browser internal-run"
    ));
    assert!(!is_agent_launch(
        "/tmp/claude-1/target/debug/ah browser internal-host"
    ));
    assert!(!is_agent_launch("/tmp/proberx/ah browser internal-run"));
}

/// The handoff's Chromium runs with its sandbox on, in the daemon's helper,
/// not in the agent's launch: some renderer is sandboxed (on macOS a
/// Seatbelt client), none has `--no-sandbox`, and every Electron process
/// descends from an `ah browser` helper of the daemon, none from `ah
/// claude`.
fn check_chromium_sandbox(person: &Person) {
    let processes = electron_processes();
    person.log(format!(
        "electron processes: {}",
        serde_json::to_string_pretty(&processes).unwrap_or_default()
    ));
    let renderers: Vec<&String> = processes
        .iter()
        .map(|(command, _)| command)
        .filter(|command| command.contains("--type=renderer"))
        .collect();
    if renderers.is_empty() {
        person.fail("no Electron renderer of the live page was found below the daemon's helper");
    }
    if processes.iter().any(|(command, _)| command.contains("--no-sandbox")) {
        person.fail("an Electron process of the daemon-hosted run has Chromium's sandbox off");
    }
    #[cfg(target_os = "macos")]
    if !renderers.iter().any(|command| command.contains("--seatbelt-client")) {
        person.fail("no renderer of the daemon-hosted run is a Seatbelt client");
    }
    for (command, ancestors) in &processes {
        let from_helper = ancestors
            .iter()
            .any(|a| a.contains("browser internal-run") || a.contains("browser internal-host"));
        let from_agent = ancestors.iter().any(|a| is_agent_launch(a));
        if !from_helper || from_agent {
            person.fail(format!(
                "an Electron process does not run in the daemon's helper: {command} <- {ancestors:?}"
            ));
        }
    }
}

/// The person of [`session_handoff_script`], at another device: everything
/// goes through the daemon, signed in with the desktop app's token. They
/// open the first request's live page through the daemon's proxy (which
/// refuses them without the credential, and refuses a foreign `Origin`),
/// solve the check there and press Done; then decline the second request in
/// the inbox. While the page is open they check that its Chromium runs with
/// its sandbox on, outside the agent's sandbox.
fn proxied_person(
    daemon: Arc<Daemon>,
    person: Person,
    gui_token: String,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let id = wait_for_daemon_request(&daemon, &person, 1);
        let authorization = format!("AhUiToken {gui_token}");
        let (status, _, body) = proxied_page(&daemon, id, &[]);
        if status != 401 || body.contains("canvas") {
            person.fail(format!(
                "the live page without the person's credential: {status} {body:.200}"
            ));
        }
        // The view may still be binding when the request appears.
        let deadline = Instant::now() + Duration::from_secs(20);
        let (status, csp, body) = loop {
            let answer = proxied_page(&daemon, id, &[("authorization", authorization.as_str())]);
            if answer.0 == 200 || Instant::now() > deadline {
                break answer;
            }
            thread::sleep(Duration::from_millis(200));
        };
        if status != 200
            || !body.contains("<canvas")
            || !csp.contains("connect-src 'self'")
            || !csp.starts_with("sandbox allow-scripts;")
            || csp.contains("allow-same-origin")
        {
            person.fail(format!(
                "the person's live page through the daemon: {status} {csp} {body:.200}"
            ));
        }
        // The page runs in an opaque origin (CSP `sandbox`), so its socket
        // presents `Origin: null` and the one-time ticket the page carries.
        let ticket = view_ticket(&body)
            .unwrap_or_else(|| person.fail(format!("the page carries no ticket: {body:.300}")));
        let host = format!("127.0.0.1:{}", daemon.main_port);
        let path = format!("/api/v1/notifications/{id}/remote-view/ws");
        let ticketed = format!("{path}?ticket={ticket}");
        if ViewSocket::try_open(&host, &ticketed, &[("Origin", "http://evil.example")]).is_ok() {
            person.fail("the proxy accepted a ticket from a foreign Origin");
        }
        let ticket = {
            // Each page load is issued a ticket of its own.
            let (_, _, body) =
                proxied_page(&daemon, id, &[("authorization", authorization.as_str())]);
            view_ticket(&body).unwrap_or_else(|| person.fail("no fresh ticket"))
        };
        let ticketed = format!("{path}?ticket={ticket}");
        let page_socket = ViewSocket::try_open(&host, &ticketed, &[("Origin", "null")])
            .unwrap_or_else(|head| {
                person.fail(format!("the page's own socket was refused: {head}"))
            });
        drop(page_socket);
        if ViewSocket::try_open(&host, &ticketed, &[("Origin", "null")]).is_ok() {
            person.fail("a view ticket opened a second socket");
        }
        if ViewSocket::try_open(&host, &path, &[("Origin", "null")]).is_ok() {
            person.fail("the proxy opened a socket without a ticket or credential");
        }
        if ViewSocket::try_open(
            &host,
            &path,
            &[
                ("Authorization", &authorization),
                ("Origin", "http://evil.example"),
            ],
        )
        .is_ok()
        {
            person.fail("the proxy accepted a foreign Origin");
        }
        let own_origin = format!("http://{host}");
        let mut view = ViewSocket::try_open(
            &host,
            &path,
            &[("Authorization", &authorization), ("Origin", &own_origin)],
        )
        .unwrap_or_else(|head| person.fail(format!("the person's socket was refused: {head}")));
        view.wait_for_frame(&person);
        check_chromium_sandbox(&person);
        view.click(VERIFY_BUTTON);
        thread::sleep(Duration::from_millis(800));
        view.send(json!({ "type": "done" }));
        let second = wait_for_daemon_request(&daemon, &person, 2);
        respond_in_daemon_inbox(&daemon, &gui_token, second, "decline");
    })
}

/// The script both session tests run: the bot check is solved in the view
/// (Done), the second handoff is declined from the inbox.
fn session_handoff_script(base: &str) -> String {
    format!(
        r#"
const BASE = {base:?};
await browser.goto(BASE + '/item');
const first = await ah.requestHumanAttention({{ kind: 'captcha', title: 'Bot check', expires_in_secs: 180 }});
let second;
try {{
  await ah.requestHumanAttention({{ kind: 'attention', title: 'One more look', expires_in_secs: 180 }});
  second = 'resolved';
}} catch (e) {{
  second = e.code;
}}
return {{ first: first ?? null, second, lot: await browser.evaluate('document.getElementById("lot") ? document.getElementById("lot").textContent : null') }};
"#
    )
}

/// What both session tests check after the run: the script resumed on the
/// person's word each time, the requests were raised in the daemon for the
/// session, were answered by the person (view, then inbox), carry their
/// measurements, and no longer hold the view URL.
fn check_session_handoffs(world: &World, daemon: &Daemon, session_id: &str, envelope: &Value) {
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    if payload["second"] != "HANDOFF_DECLINED" || payload["lot"] != "LOT-7: 8x accelerator server" {
        world.fail(format!(
            "the script did not resume on the person's word: {payload}"
        ));
    }
    let mut rows = daemon.handoff_requests();
    rows.sort_by_key(|row| row.created_at);
    world.log(format!(
        "daemon rows={}",
        serde_json::to_string_pretty(&rows).unwrap_or_default()
    ));
    if rows.len() != 2 {
        world.fail(format!(
            "expected two handoff requests in the daemon, got {}",
            rows.len()
        ));
    }
    for (row, (outcome, via, takeover)) in rows.iter().zip([
        ("done", "remote_view", "remote_view"),
        ("declined", "inbox", "response"),
    ]) {
        let extras = &row.payload.extras;
        if row.state != ah_notification_routing::NotificationState::Completed
            || extras["raised_by_session"] != session_id
            || extras["handoff"]["agent_session_id"] != session_id
            || extras["person_answer"]["via"] != via
            || extras["handoff"]["outcome"] != outcome
            || extras["handoff"]["takeover_via"] != takeover
            || extras.get("visual_handoff_url").is_some()
        {
            world.fail(format!(
                "unexpected daemon request: {}",
                serde_json::to_string(row).unwrap()
            ));
        }
    }
    let events = handoff_events(envelope);
    if events.len() != 2 || events[0]["outcome"] != "done" || events[1]["outcome"] != "declined" {
        world.fail(format!("unexpected handoff events: {events:?}"));
    }
}

/// Inside an agent session (`AH_SESSION_TOKEN`, `AH_DAEMON_SESSION_URL`)
/// `ah browser` starts no Electron and opens no notification store: the
/// daemon runs the script in its own browser host, which raises the
/// handoffs with its real remote view. Here the session is not sandboxed
/// (the cell below is), so what this shows is the protocol on every
/// platform: the session's `AH_DAEMON_DB_PATH` names a path that cannot be
/// a database and its profiles directory is empty, and the run still works,
/// because neither is the session's to use. The person answers through the
/// daemon's proxy of the view (Done) and from the inbox (decline). A session
/// whose launch did not grant the profile is refused before any browser
/// starts, and `ah browser handoffs list` inside the session reads the
/// session's handoffs from the daemon.
#[test]
fn browser_handoff_inside_a_session_goes_through_the_daemon() {
    let world = World::new("browser_handoff_inside_a_session_goes_through_the_daemon");
    require_automation_host(&world);
    let site = challenge_site();
    let base = format!("http://shop.localhost:{}", site.port);
    let daemon = Arc::new(Daemon::start(
        &world,
        &world.tmp.path().join("daemon/daemon.sqlite"),
    ));
    let gui_token = daemon.gui_token();
    let blocker = world.tmp.path().join("not-a-directory");
    fs::write(&blocker, "a file, so nothing can be created beneath it").expect("blocker");
    let unopenable = blocker.join("daemon.sqlite").to_string_lossy().to_string();
    let empty_profiles = world.tmp.path().join("session-profiles");
    fs::create_dir_all(&empty_profiles).expect("session profiles");
    let empty_profiles = empty_profiles.to_string_lossy().to_string();

    // Not granted: refused before any browser starts, nothing published.
    let (ungranted_id, ungranted) = daemon.session(&[]);
    let refused = world.run_script_under(
        "session-ungranted",
        None,
        "return 1;",
        &[
            ("AH_SESSION_TOKEN", ungranted.as_str()),
            ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
            ("AH_SESSION_ID", ungranted_id.as_str()),
            ("AH_DAEMON_DB_PATH", unopenable.as_str()),
            ("AGENT_BROWSER_PROFILES_DIR", empty_profiles.as_str()),
        ],
    );
    if refused["status"] == "ok" || refused["error"]["code"] != "PROFILE_NOT_GRANTED" {
        world.fail(format!("an ungranted profile must be refused: {refused}"));
    }
    if !electron_processes().is_empty()
        || fs::read_dir(world.runtime_dir.join("browser-entities"))
            .map(|dir| dir.flatten().count())
            .unwrap_or(0)
            != 0
    {
        world.fail("a refused run started a browser or registered an instance");
    }

    let (session_id, token) = daemon.session(&[&profile_grant()]);
    let envs = [
        ("AH_SESSION_TOKEN", token.as_str()),
        ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
        ("AH_SESSION_ID", session_id.as_str()),
        ("AH_DAEMON_DB_PATH", unopenable.as_str()),
        ("AGENT_BROWSER_PROFILES_DIR", empty_profiles.as_str()),
    ];
    let person = proxied_person(daemon.clone(), world.person(), gui_token);
    let envelope = world.run_script_under(
        "session-handoff",
        None,
        &session_handoff_script(&base),
        &envs,
    );
    person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    check_session_handoffs(&world, &daemon, &session_id, &envelope);
    if !site.saw("POST", "/verify") {
        world.fail("the person's click through the view never reached the site");
    }
    if daemon
        .handoff_requests()
        .iter()
        .any(|row| row.payload.extras["raised_by_session"] == ungranted_id)
    {
        world.fail("the refused session raised something");
    }

    // `ah browser handoffs list` inside the session: the daemon's records.
    let listed = world.run_with_env(
        "handoffs-list-in-session",
        &["browser", "handoffs", "list", "--json"],
        "",
        &envs,
    );
    let listed: Value = serde_json::from_slice(&listed.stdout)
        .unwrap_or_else(|err| world.fail(format!("handoffs list is not JSON: {err}")));
    if listed.as_array().map(Vec::len) != Some(2) {
        world.fail(format!(
            "the session should list its two handoffs: {listed}"
        ));
    }
    // A token without a listener is not a reason to run the browser locally.
    let refused = world.run_with_env(
        "handoffs-list-token-only",
        &["browser", "handoffs", "list", "--json"],
        "",
        &[
            ("AH_SESSION_TOKEN", token.as_str()),
            ("AH_DAEMON_SESSION_URL", ""),
        ],
    );
    if refused.status.success() {
        world.fail("a session token without a listener must not fall back to the store");
    }
    if Path::new(&unopenable).exists() || !blocker.is_file() {
        world.fail("ah browser touched the notification store inside the session");
    }
}

/// The daemon's browser host runs outside the session's sandbox, so a page
/// the session's script loads could reach what the sandbox keeps from the
/// agent: the daemon's main REST port, which takes the unauthenticated
/// single-user path on loopback (a page there drives the whole daemon), and
/// its session listener. The host refuses every request to the daemon's own
/// ports on a local address, whatever names it (an IP literal, `localhost`
/// or a subdomain of it, a navigation or the page's `fetch`), and still
/// reaches the session's site.
#[test]
fn a_session_browser_never_reaches_the_daemons_own_ports() {
    let world = World::new("a_session_browser_never_reaches_the_daemons_own_ports");
    require_automation_host(&world);
    let site = challenge_site();
    let daemon = Daemon::start(&world, &world.tmp.path().join("daemon/daemon.sqlite"));
    let session_port = url::Url::parse(&daemon.session_url)
        .ok()
        .and_then(|url| url.port())
        .expect("session listener port");
    let (session_id, token) = daemon.session(&[&profile_grant()]);
    let targets: Vec<String> = [
        format!("http://127.0.0.1:{}/api/v1/sessions", daemon.main_port),
        format!("http://localhost:{}/api/v1/sessions", daemon.main_port),
        format!(
            "http://daemon.localhost:{}/api/v1/sessions",
            daemon.main_port
        ),
        format!("http://0.0.0.0:{}/api/v1/sessions", daemon.main_port),
        format!("http://127.0.0.1:{session_port}/api/v1/healthz"),
    ]
    .into();
    let script = format!(
        r#"
const TARGETS = {targets};
const SITE = {site:?};
const reached = [];
for (const url of TARGETS) {{
  try {{
    await browser.goto(url);
    const text = await browser.evaluate('document.body ? document.body.innerText : ""');
    reached.push({{ how: 'goto', url, text: String(text).slice(0, 200) }});
  }} catch (e) {{}}
}}
await browser.goto(SITE + '/item');
const lot = await browser.evaluate('document.getElementById("lot") ? document.getElementById("lot").textContent : null');
for (const url of TARGETS) {{
  try {{
    const answer = await browser.fetch(url);
    reached.push({{ how: 'fetch', url, status: answer.status ?? null }});
  }} catch (e) {{}}
}}
return {{ reached, lot }};
"#,
        targets = serde_json::to_string(&targets).expect("targets"),
        site = format!("http://shop.localhost:{}", site.port),
    );
    let envelope = world.run_script_under(
        "daemon-ports",
        None,
        &script,
        &[
            ("AH_SESSION_TOKEN", token.as_str()),
            ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
            ("AH_SESSION_ID", session_id.as_str()),
        ],
    );
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    if payload["lot"] != "LOT-7: 8x accelerator server" {
        world.fail(format!(
            "the session's own site must stay reachable: {payload}"
        ));
    }
    if payload["reached"].as_array().is_none_or(|reached| !reached.is_empty()) {
        world.fail(format!(
            "the daemon-hosted browser reached the daemon's own ports: {}",
            payload["reached"]
        ));
    }
}

/// Every process below this test process (the daemon's helpers run as its
/// children here, as they run as `ah daemon`'s), by command line.
fn own_descendants() -> Vec<String> {
    let listing = Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=,ppid=,command="])
        .output()
        .expect("ps");
    let mut parents = std::collections::HashMap::new();
    let mut commands = std::collections::HashMap::new();
    for line in String::from_utf8_lossy(&listing.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(Ok(pid)), Some(Ok(ppid))) = (
            fields.next().map(str::parse::<u32>),
            fields.next().map(str::parse::<u32>),
        ) else {
            continue;
        };
        parents.insert(pid, ppid);
        commands.insert(pid, fields.collect::<Vec<_>>().join(" "));
    }
    let me = std::process::id();
    commands
        .iter()
        .filter(|(pid, _)| {
            let mut cursor = **pid;
            for _ in 0..64 {
                match parents.get(&cursor).copied() {
                    Some(parent) if parent == me => return true,
                    Some(parent) if parent > 1 => cursor = parent,
                    _ => return false,
                }
            }
            false
        })
        .map(|(_, command)| command.clone())
        .collect()
}

/// The daemon's helpers and their browsers still running for this test.
fn running_browser_processes() -> Vec<String> {
    own_descendants()
        .into_iter()
        .filter(|command| {
            command.contains("browser internal-run")
                || command.contains("browser internal-host")
                || command.contains("--type=")
                || command.to_ascii_lowercase().contains("electron")
        })
        .collect()
}

/// A session's run whose session goes away (here: its `ah browser` is
/// killed while a person is being asked) is stopped by the daemon: the
/// helper and its Electron exit, the open request is withdrawn and loses its
/// view URL, and the instance the run created for itself is removed.
#[test]
fn a_session_run_whose_session_goes_away_is_stopped() {
    let world = World::new("a_session_run_whose_session_goes_away_is_stopped");
    require_automation_host(&world);
    let site = challenge_site();
    let daemon = Daemon::start(&world, &world.tmp.path().join("daemon/daemon.sqlite"));
    let (session_id, token) = daemon.session(&[&profile_grant()]);
    let script = format!(
        r#"
await browser.goto({base:?} + '/item');
await ah.requestHumanAttention({{ kind: 'captcha', title: 'Bot check', expires_in_secs: 180 }});
return 'answered';
"#,
        base = format!("http://shop.localhost:{}", site.port)
    );
    let mut command = world.command();
    command
        .envs([
            ("AH_SESSION_TOKEN", token.as_str()),
            ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
            ("AH_SESSION_ID", session_id.as_str()),
        ])
        .args([
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "240",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(OpenOptions::new().append(true).open(&world.log_path).expect("the test log"));
    let mut client = command.spawn().expect("spawn ah browser");
    client
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("script");
    let person = world.person();
    let id = wait_for_daemon_request(&daemon, &person, 1);
    let before = running_browser_processes();
    world.log(format!("while the person is asked: {before:#?}"));
    if !before.iter().any(|c| c.contains("browser internal-run"))
        || !before.iter().any(|c| c.contains("--type="))
    {
        world.fail(format!(
            "expected the helper and its Electron to run: {before:#?}"
        ));
    }
    // The session goes away: its `ah browser` (this test's own child) dies.
    client.kill().expect("kill the session's ah browser");
    let _ = client.wait();

    let store = daemon.state.notification_routes.clone().expect("store");
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let row = daemon
            .runtime
            .block_on(store.get_notification(ORG, id))
            .expect("read the request")
            .expect("the request");
        let left = running_browser_processes();
        let entities = fs::read_dir(world.runtime_dir.join("browser-entities"))
            .map(|dir| dir.flatten().count())
            .unwrap_or(0);
        if row.state.is_terminal()
            && row.payload.extras.get("visual_handoff_url").is_none()
            && left.is_empty()
            && entities == 0
        {
            world.log(format!("stopped: {}", serde_json::to_string(&row).unwrap()));
            break;
        }
        if Instant::now() > deadline {
            world.fail(format!(
                "the run outlived its session: state={:?} extras={} processes={left:#?} \
                 entities={entities}",
                row.state, row.payload.extras
            ));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// `ah browser instance new|list|kill` inside a session manage the
/// session's own instance of a profile in the daemon's browser host: a run
/// uses it and keeps it, another session can neither use the profile nor
/// kill the instance, a session not granted the profile is refused, and
/// `kill` removes it.
#[test]
fn a_sessions_instances_are_its_own() {
    let world = World::new("a_sessions_instances_are_its_own");
    require_automation_host(&world);
    let site = challenge_site();
    let daemon = Daemon::start(&world, &world.tmp.path().join("daemon/daemon.sqlite"));
    let session = |sources: &[&str]| {
        let (id, token) = daemon.session(sources);
        vec![
            ("AH_SESSION_TOKEN".to_string(), token),
            (
                "AH_DAEMON_SESSION_URL".to_string(),
                daemon.session_url.clone(),
            ),
            ("AH_SESSION_ID".to_string(), id),
        ]
    };
    let grant = profile_grant();
    let mine = session(&[&grant]);
    let other = session(&[&grant]);
    let ungranted = session(&[]);
    let envs = |pairs: &Vec<(String, String)>| -> Vec<(String, String)> { pairs.clone() };
    let run = |label: &str, args: &[&str], pairs: &Vec<(String, String)>, stdin: &str| {
        let owned = envs(pairs);
        let borrowed: Vec<(&str, &str)> =
            owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        world.run_with_env(label, args, stdin, &borrowed)
    };
    let json_of = |output: &Output, what: &str| -> Value {
        serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            world.fail(format!(
                "{what} is not JSON ({err}): status {}",
                output.status
            ))
        })
    };

    let refused = run(
        "instance-new-ungranted",
        &["browser", "instance", "new", "--profile", PROFILE, "--json"],
        &ungranted,
        "",
    );
    if refused.status.success()
        || !String::from_utf8_lossy(&refused.stderr).contains("PROFILE_NOT_GRANTED")
    {
        world.fail("an ungranted session must not start an instance");
    }

    let created = run(
        "instance-new",
        &["browser", "instance", "new", "--profile", PROFILE, "--json"],
        &mine,
        "",
    );
    let created = json_of(&created, "instance new");
    let instance_id = created["id"].as_str().unwrap_or_default().to_string();
    if instance_id.is_empty() || created["profile"] != PROFILE {
        world.fail(format!("instance new: {created}"));
    }
    let listed = json_of(
        &run(
            "instance-list",
            &["browser", "instance", "list", "--json"],
            &mine,
            "",
        ),
        "instance list",
    );
    if listed["instances"].as_array().map(Vec::len) != Some(1)
        || listed["instances"][0]["id"] != instance_id.as_str()
    {
        world.fail(format!("the session must list its instance: {listed}"));
    }
    let others = json_of(
        &run(
            "instance-list-other",
            &["browser", "instance", "list", "--json"],
            &other,
            "",
        ),
        "instance list (other)",
    );
    if others["instances"].as_array().map(Vec::len) != Some(0) {
        world.fail(format!(
            "another session must not see the instance: {others}"
        ));
    }

    // A run on the session's instance keeps it and its page.
    let script = format!(
        "await browser.goto({base:?} + '/item'); return await browser.evaluate('location.href');",
        base = format!("http://shop.localhost:{}", site.port)
    );
    let output = run(
        "run-on-instance",
        &[
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "120",
        ],
        &mine,
        &script,
    );
    let envelope = json_of(&output, "run-script");
    if envelope["status"] != "ok" || envelope["instance_id"] != instance_id.as_str() {
        world.fail(format!(
            "the run must use the session's instance: {envelope}"
        ));
    }
    // Another session: the profile is busy, and the instance is not its own.
    let output = run(
        "run-other",
        &[
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "120",
        ],
        &other,
        "return 1;",
    );
    let envelope = json_of(&output, "run-script (other)");
    if envelope["status"] == "ok" || envelope["error"]["code"] != "PROFILE_BUSY" {
        world.fail(format!(
            "another session must find the profile busy: {envelope}"
        ));
    }
    let output = run(
        "kill-other",
        &["--json", "browser", "instance", "kill", PROFILE],
        &other,
        "",
    );
    let killed = json_of(&output, "instance kill (other)");
    if killed["killed"].as_array().map(Vec::len) != Some(0) {
        world.fail(format!("another session killed the instance: {killed}"));
    }
    let listed = json_of(
        &run(
            "instance-list-2",
            &["browser", "instance", "list", "--json"],
            &mine,
            "",
        ),
        "instance list",
    );
    if listed["instances"].as_array().map(Vec::len) != Some(1) {
        world.fail(format!(
            "the instance must survive the other session: {listed}"
        ));
    }

    let output = run(
        "kill",
        &["--json", "browser", "instance", "kill", PROFILE],
        &mine,
        "",
    );
    let killed = json_of(&output, "instance kill");
    if killed["killed"] != json!([PROFILE]) {
        world.fail(format!("instance kill: {killed}"));
    }
    let listed = json_of(
        &run(
            "instance-list-3",
            &["browser", "instance", "list", "--json"],
            &mine,
            "",
        ),
        "instance list",
    );
    if listed["instances"].as_array().map(Vec::len) != Some(0) {
        world.fail(format!("the killed instance is still listed: {listed}"));
    }
}

/// AQ6: inside a session the daemon's browser host reads files with the
/// daemon's rights, outside the session's sandbox, so a script's
/// `browser.setInputFiles` of a host path is refused (`FILE_INPUT_REFUSED`),
/// on a per-run page and on the session's durable instance alike, and the
/// file never reaches the page; `ah browser instance info|attach|shell`,
/// which read the host's instance registry and would hand out a host shell,
/// are refused before they read anything.
#[test]
fn a_session_cannot_upload_host_files_or_inspect_the_hosts_instances() {
    let world = World::new("a_session_cannot_upload_host_files_or_inspect_the_hosts_instances");
    require_automation_host(&world);
    let site = challenge_site();
    let daemon = Daemon::start(&world, &world.tmp.path().join("daemon/daemon.sqlite"));
    let (session_id, token) = daemon.session(&[&profile_grant()]);
    let envs = [
        ("AH_SESSION_TOKEN", token.as_str()),
        ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
        ("AH_SESSION_ID", session_id.as_str()),
    ];
    let host_file = world.tmp.path().join("host-only-secret.txt");
    fs::write(&host_file, "HOST-ONLY-SECRET").expect("host file");
    let script = format!(
        r#"
await browser.goto({base:?} + '/item');
await browser.evaluate(`(() => {{
  const input = document.createElement('input');
  input.type = 'file';
  input.id = 'upload';
  document.body.appendChild(input);
  return true;
}})()`);
let code = null;
let message = null;
try {{
  await browser.setInputFiles('#upload', [{path:?}]);
}} catch (e) {{
  code = e.code ?? null;
  message = String(e.message);
}}
const files = await browser.evaluate('document.getElementById("upload").files.length');
return {{ code, message, files }};
"#,
        base = format!("http://shop.localhost:{}", site.port),
        path = host_file.to_string_lossy(),
    );
    let check_refused = |label: &str, envelope: &Value| {
        if envelope["status"] != "ok" {
            world.fail(format!("{label}: run-script failed: {}", envelope["error"]));
        }
        let payload = &envelope["result"]["payload"];
        if payload["code"] != "FILE_INPUT_REFUSED"
            || payload["files"] != 0
            || payload["message"].as_str().is_none_or(|m| !m.contains("sandbox"))
        {
            world.fail(format!(
                "{label}: a session's setInputFiles of a host path must be refused: {payload}"
            ));
        }
        if envelope.to_string().contains("HOST-ONLY-SECRET") {
            world.fail(format!("{label}: the host file's content reached the run"));
        }
    };
    let envelope = world.run_script_under("upload-per-run", None, &script, &envs);
    check_refused("per-run", &envelope);

    let created = world.run_with_env(
        "instance-new",
        &["browser", "instance", "new", "--profile", PROFILE, "--json"],
        "",
        &envs,
    );
    let created: Value = serde_json::from_slice(&created.stdout)
        .unwrap_or_else(|err| world.fail(format!("instance new is not JSON: {err}")));
    let instance_id = created["id"].as_str().unwrap_or_default().to_string();
    if instance_id.is_empty() {
        world.fail(format!("instance new: {created}"));
    }
    let envelope = world.run_script_under("upload-durable", None, &script, &envs);
    if envelope["instance_id"] != instance_id.as_str() {
        world.fail(format!(
            "the run must use the session's instance: {envelope}"
        ));
    }
    check_refused("durable instance", &envelope);

    for (label, args) in [
        (
            "info",
            vec![
                "browser",
                "instance",
                "info",
                instance_id.as_str(),
                "--json",
            ],
        ),
        ("info-profile", vec!["browser", "instance", "info", PROFILE]),
        (
            "attach",
            vec!["browser", "instance", "attach", instance_id.as_str()],
        ),
        (
            "shell",
            vec!["browser", "instance", "shell", instance_id.as_str()],
        ),
    ] {
        let output = world.run_with_env(&format!("instance-{label}"), &args, "", &envs);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !stderr.contains("inside an agent session the daemon runs the session's browser")
        {
            world.fail(format!(
                "`ah browser instance {label}` must be refused inside a session: status {}, {stderr}",
                output.status
            ));
        }
        if !output.stdout.is_empty() {
            world.fail(format!(
                "`ah browser instance {label}` printed something inside a session: {}",
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    let killed = world.run_with_env(
        "instance-kill",
        &["--json", "browser", "instance", "kill", PROFILE],
        "",
        &envs,
    );
    if !killed.status.success() {
        world.fail("the session's instance must stop");
    }
}

/// The `python3`-free stand-in agent of the real-sandbox cell: a shell
/// script that, as the agent, runs `ah browser run-script` (and `ah browser
/// handoffs list`) with the session's credentials, and records what it saw
/// in the workspace, the one directory the launch lets it write.
#[cfg(target_os = "macos")]
fn write_browser_agent(
    dir: &Path,
    ah: &Path,
    envs: &[(&str, &str)],
    script: &Path,
    out: &Path,
    database: &Path,
) -> PathBuf {
    let q = |text: &str| shell_words::quote(text).into_owned();
    let exports: String =
        envs.iter().map(|(key, value)| format!("export {key}={}\n", q(value))).collect();
    let agent = dir.join("browser-agent");
    let body = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi
{exports}
OUT={out}
mkdir -p "$OUT"
if /bin/cat {database} >/dev/null 2>&1; then echo ok > "$OUT/database"; else echo denied > "$OUT/database"; fi
{ah} browser run-script --profile {profile} --json --timeout 240 < {script} > "$OUT/envelope.json" 2> "$OUT/run.stderr"
echo $? > "$OUT/run.status"
{ah} browser handoffs list --json > "$OUT/handoffs.json" 2> "$OUT/handoffs.stderr"
exit 0
"#,
        out = q(&out.to_string_lossy()),
        database = q(&database.to_string_lossy()),
        ah = q(&ah.to_string_lossy()),
        profile = PROFILE,
        script = q(&script.to_string_lossy()),
    );
    fs::write(&agent, body).expect("write the stand-in agent");
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("chmod");
    agent
}

/// R2, BRW-AREQ2 inside the real macOS agent sandbox: a default sandboxed
/// `ah claude` (the production launcher and its Seatbelt profile, with
/// process-info hardening and Agent Harbor's state hidden, the network
/// allowed so the session listener is reachable) whose agent runs `ah
/// browser run-script` with a handoff. Before, the run failed at once
/// (`browser lifecycle host exited before registration`) and Chromium's
/// sandbox could not start under Seatbelt; now the session's `ah browser`
/// starts nothing, the daemon's helper runs the script outside the sandbox
/// with Chromium's sandbox on, and the person, through the daemon's proxy of
/// the view, solves the check and presses Done, then declines the second
/// request in the inbox.
///
/// The agent is a stand-in shell script (`AH_CLAUDE_BINARY`): no LLM, no
/// credentials. The launcher, the profile, `ah browser`, the daemon routes,
/// the helper, the Electron host and Chromium are the production ones.
#[cfg(target_os = "macos")]
#[test]
fn browser_handoff_inside_the_real_macos_agent_sandbox() {
    let world = World::new("browser_handoff_inside_the_real_macos_agent_sandbox");
    require_automation_host(&world);
    let site = challenge_site();
    let base = format!("http://shop.localhost:{}", site.port);
    let root = world.tmp.path().canonicalize().expect("canonical tmp");
    let home = root.join("home");
    let ah_home = root.join("ah-home");
    let repo = root.join("repo");
    for dir in [&home, &ah_home, &repo] {
        fs::create_dir_all(dir).expect("dir");
    }
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "user.name=T",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = Command::new("git").args(args).current_dir(&repo).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
    fs::write(ah_home.join("config.toml"), "").expect("config");
    // The daemon's database lives in AH_HOME, which the profile hides.
    let database = ah_home.join("daemon.sqlite");
    let daemon = Arc::new(Daemon::start(&world, &database));
    let (session_id, token) = daemon.session(&[&profile_grant()]);
    let gui_token = daemon.gui_token();

    let script = root.join("handoff.js");
    fs::write(&script, session_handoff_script(&base)).expect("script");
    let out = repo.join("observed");
    let ah = assert_cmd::cargo::cargo_bin("ah");
    let agent = write_browser_agent(
        &root,
        &ah,
        &[
            ("AH_SESSION_TOKEN", token.as_str()),
            ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
            ("AH_SESSION_ID", session_id.as_str()),
        ],
        &script,
        &out,
        &database,
    );

    let person = proxied_person(daemon.clone(), world.person(), gui_token);
    let mut command = Command::new(&ah);
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_", "ELECTRON_"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if ambient && !["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"].contains(&name) {
            command.env_remove(name);
        }
    }
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
    ] {
        command.env_remove(name);
    }
    command
        .args([
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--allow-network",
            "true",
        ])
        .arg("--cwd")
        .arg(&repo)
        .arg("check a listing behind a bot check")
        .current_dir(&repo)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", &ah_home)
        .env("AH_CACHE_HOME", ah_home.join("cache"))
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("AH_REQUEST_CAPTURE", "0")
        .env("AH_LOG_LEVEL", "error")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let launched =
        ah_process_output::ReliableOutput::reliable_output(&mut command).expect("ah claude");
    world.log(format!(
        "ah claude: {}\nstdout={}\nstderr={}",
        launched.status,
        String::from_utf8_lossy(&launched.stdout),
        String::from_utf8_lossy(&launched.stderr)
    ));
    person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let read = |name: &str| fs::read_to_string(out.join(name)).unwrap_or_default();
    world.log(format!(
        "run.status={} run.stderr={}\nhandoffs={}\nhandoffs.stderr={}",
        read("run.status"),
        read("run.stderr"),
        read("handoffs.json"),
        read("handoffs.stderr")
    ));
    if !launched.status.success() || read("run.status").trim().is_empty() {
        world.fail("the sandboxed agent never ran `ah browser`");
    }
    // The sandbox is the real one: the agent cannot read the daemon's
    // database, which exists.
    if read("database").trim() != "denied" || !database.exists() {
        world.fail(format!(
            "the profile must hide the daemon's database: {}",
            read("database")
        ));
    }
    let envelope: Value = serde_json::from_str(&read("envelope.json")).unwrap_or_else(|err| {
        world.fail(format!("the sandboxed run's envelope is not JSON: {err}"))
    });
    world.log(format!(
        "envelope={}",
        serde_json::to_string_pretty(&envelope).unwrap()
    ));
    check_session_handoffs(&world, &daemon, &session_id, &envelope);
    if !site.saw("POST", "/verify") {
        world.fail("the person's click through the view never reached the site");
    }
    let listed: Value = serde_json::from_str(&read("handoffs.json")).unwrap_or(Value::Null);
    if listed.as_array().map(Vec::len) != Some(2) {
        world.fail(format!(
            "the sandboxed session should list its two handoffs: {listed}"
        ));
    }
}

/// Issue 2026-11-14 (local network): a session's daemon-hosted browser
/// reaches no local service its profile's site modes do not name. A second
/// loopback service (as a development server or a container engine's API
/// would be) is refused by IP literal, by `localhost` and by another
/// `*.localhost` name, by `goto` and by `fetch`, and so is the named site's
/// own port under a name the profile does not name; every refusal is a
/// `network_refused` event. The site the profile names stays reachable.
///
/// A site mode is not network authority (milestone AQ6; Browser-Command.md
/// § "From inside a sandbox"): a subdomain of the operator's
/// `shop.localhost` entry keeps that entry's mode but is refused on
/// loopback, and so are an entry a site pack wrote (`source`) and its
/// subdomain, although all of them are of mode `agent`; only
/// `shop.localhost` itself reaches the loopback site.
#[test]
fn a_session_browser_reaches_no_local_service_its_profile_does_not_name() {
    let world = World::new("a_session_browser_reaches_no_local_service_its_profile_does_not_name");
    require_automation_host(&world);
    add_pack_written_site_rule(&world, "supplier.localhost");
    let site = challenge_site();
    let other = challenge_site();
    let daemon = Daemon::start(&world, &world.tmp.path().join("daemon/daemon.sqlite"));
    let (session_id, token) = daemon.session(&[&profile_grant()]);
    let targets: Vec<String> = vec![
        format!("http://127.0.0.1:{}/item", other.port),
        format!("http://localhost:{}/item", other.port),
        format!("http://dev.localhost:{}/item", other.port),
        format!("http://127.0.0.1:{}/item", site.port),
        format!("http://[::1]:{}/item", other.port),
        // A subdomain of the operator's entry, on another loopback service
        // and on the named site's own port.
        format!("http://a.shop.localhost:{}/item", other.port),
        format!("http://a.shop.localhost:{}/item?via=subdomain", site.port),
        // The pack-written entry itself and its subdomain.
        format!("http://supplier.localhost:{}/item", other.port),
        format!("http://a.supplier.localhost:{}/item", other.port),
    ];
    let script = format!(
        r#"
const TARGETS = {targets};
const SITE = {site:?};
const reached = [];
const codes = [];
for (const url of TARGETS) {{
  try {{
    await browser.goto(url);
    const text = await browser.evaluate('document.body ? document.body.innerText : ""');
    reached.push({{ how: 'goto', url, text: String(text).slice(0, 200) }});
  }} catch (e) {{ codes.push(e.code ?? String(e)); }}
}}
await browser.goto(SITE + '/item');
const lot = await browser.evaluate('document.getElementById("lot") ? document.getElementById("lot").textContent : null');
for (const url of TARGETS) {{
  try {{
    const answer = await browser.fetch(url);
    reached.push({{ how: 'fetch', url, status: answer.status ?? null }});
  }} catch (e) {{ codes.push(e.code ?? String(e)); }}
}}
return {{ reached, lot, codes }};
"#,
        targets = serde_json::to_string(&targets).expect("targets"),
        site = format!("http://shop.localhost:{}", site.port),
    );
    let envelope = world.run_script_under(
        "local-network",
        None,
        &script,
        &[
            ("AH_SESSION_TOKEN", token.as_str()),
            ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
            ("AH_SESSION_ID", session_id.as_str()),
        ],
    );
    if envelope["status"] != "ok" {
        world.fail(format!("run-script failed: {}", envelope["error"]));
    }
    let payload = &envelope["result"]["payload"];
    if payload["lot"] != "LOT-7: 8x accelerator server" {
        world.fail(format!(
            "the profile's own site must stay reachable: {payload}"
        ));
    }
    if payload["reached"].as_array().is_none_or(|reached| !reached.is_empty()) {
        world.fail(format!(
            "the daemon-hosted browser reached a local service its profile does not name: {}",
            payload["reached"]
        ));
    }
    if other.saw("GET", "/item") {
        world.fail("a refused request reached the other loopback service");
    }
    if site.saw("GET", "/item?via=subdomain") {
        world.fail("a subdomain of the profile's entry reached the named site on loopback");
    }
    let codes = payload["codes"].as_array().cloned().unwrap_or_default();
    if codes.len() != 2 * targets.len() || codes.iter().any(|code| code != "NETWORK_REFUSED") {
        world.fail(format!("every refusal is NETWORK_REFUSED: {codes:?}"));
    }
    let refused = envelope["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|event| event["type"] == "network_refused")
        .count();
    if refused == 0 {
        world.fail(format!("no network_refused event: {}", envelope["events"]));
    }
}

/// Issue 2026-11-14 (instances outlive the session): the instance a session
/// keeps (`ah browser instance new`) is stopped when the session ends, and a
/// run of the session whose session ends while its `ah browser` keeps the
/// connection open is stopped promptly, its open request withdrawn.
#[test]
fn an_ended_sessions_instances_and_runs_are_stopped() {
    let world = World::new("an_ended_sessions_instances_and_runs_are_stopped");
    require_automation_host(&world);
    let site = challenge_site();
    let daemon = Daemon::start(&world, &world.tmp.path().join("daemon/daemon.sqlite"));
    let entities = || {
        fs::read_dir(world.runtime_dir.join("browser-entities"))
            .map(|dir| dir.flatten().count())
            .unwrap_or(0)
    };

    // A kept instance.
    let (kept_id, kept_token) = daemon.session(&[&profile_grant()]);
    let session_env = |id: &str, token: &str| {
        vec![
            ("AH_SESSION_TOKEN".to_string(), token.to_string()),
            (
                "AH_DAEMON_SESSION_URL".to_string(),
                daemon.session_url.clone(),
            ),
            ("AH_SESSION_ID".to_string(), id.to_string()),
        ]
    };
    let env = session_env(&kept_id, &kept_token);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let output = world.run_with_env(
        "instance-new",
        &["browser", "instance", "new", "--profile", PROFILE, "--json"],
        "",
        &env,
    );
    if !output.status.success() || entities() == 0 {
        world.fail(format!(
            "instance new: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let ended_at = Instant::now();
    daemon.end_session(&kept_id);
    while entities() != 0 || !running_browser_processes().is_empty() {
        if ended_at.elapsed() > Duration::from_secs(60) {
            world.fail(format!(
                "the ended session's instance is still running: entities={} processes={:#?}",
                entities(),
                running_browser_processes()
            ));
        }
        thread::sleep(Duration::from_millis(250));
    }
    world.log(format!(
        "kept instance stopped {:?} after its session ended",
        ended_at.elapsed()
    ));

    // A run whose session ends while its connection stays open.
    let (run_id, run_token) = daemon.session(&[&profile_grant()]);
    let script = format!(
        r#"
await browser.goto({base:?} + '/item');
await ah.requestHumanAttention({{ kind: 'captcha', title: 'Bot check', expires_in_secs: 180 }});
return 'answered';
"#,
        base = format!("http://shop.localhost:{}", site.port)
    );
    let mut command = world.command();
    command
        .envs(session_env(&run_id, &run_token))
        .args([
            "browser",
            "run-script",
            "--profile",
            PROFILE,
            "--json",
            "--timeout",
            "240",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(OpenOptions::new().append(true).open(&world.log_path).expect("the test log"));
    let mut client = command.spawn().expect("spawn ah browser");
    client
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("script");
    let person = world.person();
    let id = wait_for_daemon_request(&daemon, &person, 1);
    let ended_at = Instant::now();
    daemon.end_session(&run_id);
    let store = daemon.state.notification_routes.clone().expect("store");
    loop {
        let row = daemon
            .runtime
            .block_on(store.get_notification(ORG, id))
            .expect("read the request")
            .expect("the request");
        let left = running_browser_processes()
            .into_iter()
            .filter(|command| !command.contains("browser run-script"))
            .collect::<Vec<_>>();
        if row.state.is_terminal() && left.is_empty() && entities() == 0 {
            break;
        }
        if ended_at.elapsed() > Duration::from_secs(60) {
            world.fail(format!(
                "the run outlived its session with its connection open: state={:?} \
                 processes={left:#?}",
                row.state
            ));
        }
        thread::sleep(Duration::from_millis(250));
    }
    world.log(format!(
        "run stopped {:?} after its session ended",
        ended_at.elapsed()
    ));
    // The session's `ah browser`, still connected, hears that the run stopped.
    let output = ah_process_output::ReliableWaitWithOutput::reliable_wait_with_output(client)
        .expect("ah browser");
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    world.log(format!("the session's envelope: {envelope}"));
    if envelope["status"] == "ok" {
        world.fail(format!(
            "a run whose session ended must not succeed: {envelope}"
        ));
    }
}

/// Issue 2026-11-14 (direct launches), end to end on macOS: a REAL `ah
/// daemon serve` in an isolated `AH_HOME` whose configuration offers the
/// profile to agents, and a directly launched, default-sandboxed `ah claude
/// --data-source browser-profile:<name> --allow-network true` whose stand-in
/// agent runs `ah browser run-script`. Nothing in the test mints a token: the
/// launcher asks the daemon over its control socket, the agent finds
/// `AH_SESSION_TOKEN`, `AH_DAEMON_SESSION_URL` and `AH_SESSION_ID` in its
/// environment, and the run is served by the real daemon's helper (the agent's
/// sandbox cannot run Electron itself). Once the launch ends, the session it
/// had is over: its token is refused.
#[cfg(target_os = "macos")]
#[test]
fn a_directly_launched_sandboxed_agent_browses_through_the_real_daemon() {
    let world = World::new("a_directly_launched_sandboxed_agent_browses_through_the_real_daemon");
    require_automation_host(&world);
    let site = challenge_site();
    let root = world.tmp.path().canonicalize().expect("canonical tmp");
    let home = root.join("home");
    let ah_home = root.join("ah-home");
    let repo = root.join("repo");
    for dir in [&home, &ah_home, &repo] {
        fs::create_dir_all(dir).expect("dir");
    }
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "user.name=T",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = Command::new("git").args(args).current_dir(&repo).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
    fs::write(
        ah_home.join("config.toml"),
        format!("[data-sources.\"browser-profile:{PROFILE}\"]\nagent-access = \"granted\"\n"),
    )
    .expect("config");
    let ah = assert_cmd::cargo::cargo_bin("ah");
    // The isolated environment both the daemon and the launch run in.
    let isolate = |command: &mut Command| {
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_", "ELECTRON_"]
                .iter()
                .any(|prefix| name.starts_with(prefix));
            if ambient && !["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"].contains(&name) {
                command.env_remove(name);
            }
        }
        for name in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
        ] {
            command.env_remove(name);
        }
        command
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AH_HOME", &ah_home)
            .env("AH_CACHE_HOME", ah_home.join("cache"))
            .env("AGENT_BROWSER_PROFILES_DIR", &world.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &world.runtime_dir)
            .env("TMPDIR", &root)
            .env("AH_LOG_LEVEL", "info");
    };

    // The real daemon, as `ah daemon serve` (its helpers find the Electron
    // host relative to the checkout it runs in).
    let daemon_log = world.log_path.with_extension("daemon.log");
    let mut serve = Command::new(&ah);
    isolate(&mut serve);
    serve
        .args(["daemon", "serve", "--idle-timeout", "0"])
        .current_dir(repo_root())
        .stdin(Stdio::null())
        .stdout(OpenOptions::new().create(true).append(true).open(&daemon_log).expect("log"))
        .stderr(OpenOptions::new().create(true).append(true).open(&daemon_log).expect("log"));
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let daemon = KillOnDrop(serve.spawn().expect("ah daemon serve"));
    let socket = ah_home.join("daemon.sock");
    let deadline = Instant::now() + Duration::from_secs(120);
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        if Instant::now() > deadline {
            world.fail(format!(
                "ah daemon serve never listened on {} (log: {})",
                socket.display(),
                daemon_log.display()
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
    world.log(format!("daemon pid {} listening", daemon.0.id()));

    let script = root.join("browse.js");
    fs::write(
        &script,
        format!(
            "await browser.goto({base:?} + '/item');\n\
             return {{ lot: await browser.evaluate('document.getElementById(\"lot\") ? \
             document.getElementById(\"lot\").textContent : null') }};\n",
            base = format!("http://shop.localhost:{}", site.port)
        ),
    )
    .expect("script");
    let out = repo.join("observed");
    let q = |text: &Path| shell_words::quote(&text.to_string_lossy()).into_owned();
    let agent = root.join("browser-agent");
    fs::write(
        &agent,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi
OUT={out}
mkdir -p "$OUT"
printf '%s' "$AH_SESSION_TOKEN" > "$OUT/token"
printf '%s' "$AH_DAEMON_SESSION_URL" > "$OUT/url"
printf '%s' "$AH_SESSION_ID" > "$OUT/session"
{ah} browser run-script --profile {profile} --json --timeout 240 < {script} > "$OUT/envelope.json" 2> "$OUT/run.stderr"
echo $? > "$OUT/run.status"
exit 0
"#,
            out = q(&out),
            ah = q(&ah),
            profile = PROFILE,
            script = q(&script),
        ),
    )
    .expect("agent");
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut command = Command::new(&ah);
    isolate(&mut command);
    command
        .args([
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--allow-network",
            "true",
            "--data-source",
        ])
        .arg(format!("browser-profile:{PROFILE}"))
        .arg("--cwd")
        .arg(&repo)
        .arg("read a listing")
        .current_dir(&repo)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("AH_REQUEST_CAPTURE", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let launched =
        ah_process_output::ReliableOutput::reliable_output(&mut command).expect("ah claude");
    let read = |name: &str| fs::read_to_string(out.join(name)).unwrap_or_default();
    world.log(format!(
        "ah claude: {}\nstdout={}\nstderr={}\nrun.status={} run.stderr={}\nenvelope={}\ndaemon log: {}",
        launched.status,
        String::from_utf8_lossy(&launched.stdout),
        String::from_utf8_lossy(&launched.stderr),
        read("run.status"),
        read("run.stderr"),
        read("envelope.json"),
        daemon_log.display(),
    ));
    let (token, url, session) = (read("token"), read("url"), read("session"));
    if token.is_empty() || url.is_empty() || session.is_empty() {
        world.fail(format!(
            "the sandboxed agent got no session from the daemon: token={} url={url:?} \
             session={session:?}",
            !token.is_empty()
        ));
    }
    let envelope: Value = serde_json::from_str(&read("envelope.json"))
        .unwrap_or_else(|err| world.fail(format!("the agent's envelope is not JSON: {err}")));
    if envelope["status"] != "ok"
        || envelope["result"]["payload"]["lot"] != "LOT-7: 8x accelerator server"
    {
        world.fail(format!(
            "the agent's run through the real daemon: {envelope}"
        ));
    }
    // The launch is over, so is its session: the daemon refuses its token.
    let root_url = ah_rest_server::data_auth::session_listener_root(&url).expect("url");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("rt");
    let status_now = || {
        runtime.block_on(async {
            reqwest::Client::new()
                .get(format!("{root_url}api/v1/browser-instances"))
                .header("authorization", format!("AhSessionToken {token}"))
                .send()
                .await
                .map(|response| response.status().as_u16())
                .unwrap_or(0)
        })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut status = status_now();
    while status != 401 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(200));
        status = status_now();
    }
    if status != 401 {
        world.fail(format!(
            "the ended launch's session token is still accepted: {status}"
        ));
    }
    drop(daemon);
}

// ---------------------------------------------------------------------------
// Solving a captcha (BRW-AREQ3)
// ---------------------------------------------------------------------------

/// The token the fixture solver answers and the fixture site accepts.
const FIXTURE_SOLUTION: &str = "fixture-solution-token";
/// The site key the fixture captcha widget names.
const FIXTURE_SITE_KEY: &str = "fixture-site-key";
/// The solver's secret, sealed in the helpers' vault.
const SOLVER_SECRET: &str = "fixture-solver-secret-6b1d";
const VAULT_PASSPHRASE: &str = "fixture-vault-passphrase";
/// What the fixture solver charges per solve, the most one solve may cost,
/// and the monthly cap: one solve fits, a second does not (150 + 200 > 300).
const SOLVE_COST_MINOR: u64 = 150;
const MAX_COST_PER_SOLVE_MINOR: u64 = 200;
const MONTHLY_CAP_MINOR: u64 = 300;

/// A page behind a captcha widget: the solver's token (posted by the
/// script) or the person's click (through the view) verifies it.
fn captcha_site() -> FixtureSite {
    FixtureSite::start(Arc::new(|method, target, _cookie, body| {
        if method == "POST" && target == "/verify" {
            let ok = body == format!("token={FIXTURE_SOLUTION}") || body == "person";
            return (
                200,
                Vec::new(),
                if ok { "verified" } else { "wrong" }.into(),
            );
        }
        html(&format!(
            "<div id=\"challenge\" data-site-key=\"{FIXTURE_SITE_KEY}\"><p>Prove you are human</p>\
               <button id=\"verify\" type=\"button\" \
                 style=\"position:absolute;left:40px;top:100px;width:200px;height:40px\" \
                 onclick=\"fetch('/verify',{{method:'POST',body:'person'}}).then(r=>r.text()).then(t=>{{\
                   if(t==='verified'){{document.getElementById('content').hidden=false;}}}})\">I am human</button></div>\
             <div id=\"content\" hidden><h1 id=\"lot\">LOT-9: 4x accelerator server</h1></div>"
        ))
    }))
}

/// One request the fixture solver received.
#[derive(Debug, Clone)]
struct SolverCall {
    authorization: String,
    body: Value,
}

/// A loopback stand-in for a captcha-solver provider speaking the generic
/// HTTP wire format: it answers the fixture token and its cost to a caller
/// presenting the secret, and `401` to anyone else. It never contacts
/// anything.
struct FixtureSolver {
    port: u16,
    calls: Arc<Mutex<Vec<SolverCall>>>,
}

impl FixtureSolver {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind solver");
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let seen = seen.clone();
                thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let (mut length, mut authorization) = (0usize, String::new());
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                            break;
                        }
                        if let Some((name, value)) = header.split_once(':') {
                            if name.eq_ignore_ascii_case("content-length") {
                                length = value.trim().parse().unwrap_or(0);
                            }
                            if name.eq_ignore_ascii_case("authorization") {
                                authorization = value.trim().to_string();
                            }
                        }
                    }
                    let mut body = vec![0u8; length.min(1 << 20)];
                    let _ = reader.read_exact(&mut body);
                    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let authorized = authorization == format!("Bearer {SOLVER_SECRET}");
                    seen.lock().unwrap().push(SolverCall {
                        authorization,
                        body,
                    });
                    let (status, answer) = if authorized {
                        (
                            "200 OK",
                            json!({ "solution": FIXTURE_SOLUTION, "cost_minor": SOLVE_COST_MINOR }),
                        )
                    } else {
                        ("401 Unauthorized", json!({ "error": "bad key" }))
                    };
                    let answer = answer.to_string();
                    let mut stream = stream;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                });
            }
        });
        Self { port, calls }
    }

    fn calls(&self) -> Vec<SolverCall> {
        self.calls.lock().unwrap().clone()
    }
}

/// The helpers' Agent Harbor home: a user configuration naming the fixture
/// solver, and a vault holding its secret.
fn solver_home(world: &World, solver: &FixtureSolver) -> PathBuf {
    let home = world.tmp.path().join("ah-home");
    let vault_dir = home.join("credentials");
    fs::create_dir_all(&vault_dir).expect("vault dir");
    let mut vault = ah_vault::Vault::open(&vault_dir);
    vault.create(VAULT_PASSPHRASE).expect("create the fixture vault");
    let payload = json!({
        "name": "fixture-captcha-solver",
        "service": "captcha-solver",
        "kind": "api_key",
        "secret": SOLVER_SECRET,
    });
    vault
        .seal_service_credential(
            "fixture-captcha-solver",
            "captcha-solver",
            &serde_json::to_vec(&payload).expect("json"),
        )
        .expect("seal");
    vault.lock();
    fs::write(
        home.join("config.toml"),
        format!(
            "[captcha-solver]\n\
             provider = \"fixture-solver\"\n\
             adapter = \"http\"\n\
             url = \"http://127.0.0.1:{}/solve\"\n\
             credential = \"vault:fixture-captcha-solver\"\n\
             currency = \"USD\"\n\
             monthly-cap-minor = {MONTHLY_CAP_MINOR}\n\
             max-cost-per-solve-minor = {MAX_COST_PER_SOLVE_MINOR}\n\
             timeout-secs = 30\n",
            solver.port
        ),
    )
    .expect("config.toml");
    home
}

/// Grant session `session_id` the captcha capability for the fixture site,
/// with no cancel window, as a person's grant record holds it
/// (`POST /api/v1/capability-grants` writes the same row; its policy checks
/// are tested in ah-rest-server's `approval_requests`).
fn grant_captcha_capability(daemon: &Daemon, session_id: &str) -> String {
    use ah_rest_api_contract::{Capability, CapabilityGrantDocument, CapabilityLimits, GrantSpec};
    let document = CapabilityGrantDocument {
        spec: GrantSpec {
            capability: Capability::SolveCaptcha,
            limits: CapabilityLimits {
                sites: vec!["captcha.localhost".to_string()],
                ..CapabilityLimits::default()
            },
            cancel_window_seconds: Some(0),
            expires_at: None,
            duration_seconds: None,
            deny: false,
        },
        granted_by: "fixture-person".to_string(),
        source: None,
        uses: Vec::new(),
        audit: Vec::new(),
    };
    daemon.runtime.block_on(async {
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::LoginRequestStore::new(daemon.state.db.as_ref(), &tenant);
        store
            .create_approval(&ah_local_db::CreateApprovalRequestParams {
                kind: ah_local_db::RequestKind::CapabilityGrant,
                task_id: None,
                session_id: Some(session_id.to_string()),
                owner: Some("fixture-person".to_string()),
                approval: serde_json::to_value(&document).expect("grant"),
                expires_at: None,
            })
            .await
            .expect("grant row")
            .id
            .0
            .to_string()
    })
}

/// The stored document of grant `grant_id`.
fn grant_record(daemon: &Daemon, grant_id: &str) -> Value {
    daemon.runtime.block_on(async {
        let tenant = ah_local_db::TenantContext::default();
        let store = ah_local_db::LoginRequestStore::new(daemon.state.db.as_ref(), &tenant);
        store
            .list(&ah_local_db::LoginRequestFilter {
                kind: Some(ah_local_db::RequestKind::CapabilityGrant),
                ..Default::default()
            })
            .await
            .expect("grants")
            .into_iter()
            .find(|row| row.id.0.to_string() == grant_id)
            .and_then(|row| row.approval)
            .unwrap_or(Value::Null)
    })
}

/// The script both captcha runs use: solve the page's captcha, post the
/// solver's token if there is one (the person's click in the view verifies
/// it otherwise), then, when asked, try a second solve.
fn captcha_script(base: &str, second: bool) -> String {
    format!(
        r#"
const BASE = {base:?};
await browser.goto(BASE + '/item');
const siteKey = await browser.evaluate('document.getElementById("challenge").dataset.siteKey');
const solve = async () => {{
  // The page's URL is the host's to give: a script naming another one is
  // not believed.
  const answer = await ah.solveCaptcha({{ type: 'token', site_key: siteKey, title: 'Captcha', expires_in_secs: 180,
    pageUrl: 'http://elsewhere.localhost/', page_url: 'http://elsewhere.localhost/' }});
  let verified = null;
  if (answer.via === 'solver') {{
    verified = await browser.evaluate(`fetch('/verify', {{ method: 'POST', body: 'token=' + ${{JSON.stringify(answer.solution)}} }}).then(r => r.text())`);
  }}
  return {{ via: answer.via, reason: answer.reason ?? null, verified, solution: answer.solution ?? null }};
}};
const first = await solve();
const second = {second} ? await solve() : null;
return {{ first, second }};
"#
    )
}

/// The person answers handoff request `n` from the signed-in inbox (done).
fn person_answers_handoff(
    daemon: Arc<Daemon>,
    person: Person,
    gui_token: String,
    n: usize,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let id = wait_for_daemon_request(&daemon, &person, n);
        respond_in_daemon_inbox(&daemon, &gui_token, id, "done");
    })
}

/// AQ6: a captcha goes to a solver provider only when the session holds the
/// captcha capability (BRW-AREQ3), through the real daemon, its real
/// `ah browser internal-run` helpers and the real Electron host, with a
/// loopback stand-in for the provider. A session without the capability
/// hands the page to the person; a session holding it gets the provider's
/// token, called once, with the vault's secret, and its cost counted against
/// the monthly cap; the next solve, past the cap, hands off. The grant's
/// audit trail records each attempt, the spend ledger the cost, and no
/// envelope, request or ledger holds the secret.
#[test]
fn captcha_solver_used_only_with_capability() {
    let world = World::new("captcha_solver_used_only_with_capability");
    require_automation_host(&world);
    let site = captcha_site();
    let base = format!("http://captcha.localhost:{}", site.port);
    let solver = FixtureSolver::start();
    let home = solver_home(&world, &solver);
    let home = home.to_string_lossy().to_string();
    let database = world.tmp.path().join("daemon/daemon.sqlite");
    let daemon = Arc::new(Daemon::start_with_env(
        &world,
        &database,
        &[
            ("AH_HOME", home.as_str()),
            ("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE),
        ],
    ));
    let gui_token = daemon.gui_token();
    let run = |label: &str, session_id: &str, token: &str, script: &str| {
        world.run_script_under(
            label,
            None,
            script,
            &[
                ("AH_SESSION_TOKEN", token),
                ("AH_DAEMON_SESSION_URL", daemon.session_url.as_str()),
                ("AH_SESSION_ID", session_id),
            ],
        )
    };

    // Without the capability: the person solves it; the solver is not asked.
    let (plain_id, plain) = daemon.session(&[&profile_grant()]);
    let person = person_answers_handoff(daemon.clone(), world.person(), gui_token.clone(), 1);
    let envelope = run(
        "no-capability",
        &plain_id,
        &plain,
        &captcha_script(&base, false),
    );
    person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let first = &envelope["result"]["payload"]["first"];
    if envelope["status"] != "ok" || first["via"] != "person" || first["reason"] != "no_capability"
    {
        world.fail(format!(
            "without the capability the person must solve it: {envelope}"
        ));
    }
    if !solver.calls().is_empty() {
        world.fail("the solver was called for a session without the capability");
    }

    let (granted_id, granted) = daemon.session(&[&profile_grant()]);
    let grant_id = grant_captcha_capability(&daemon, &granted_id);

    // A person's `ah browser` at the terminal is not the daemon's browser
    // host, whatever session id its environment names (here the granted
    // one, over the daemon's own database, home and vault): the person
    // solves it, and the solver is not asked.
    let database_text = database.to_string_lossy().to_string();
    let person = person_answers_handoff(daemon.clone(), world.person(), gui_token.clone(), 2);
    let terminal_env = [
        ("AH_SESSION_ID", granted_id.as_str()),
        ("AH_TENANT_ID", ORG),
        ("AH_DAEMON_DB_PATH", database_text.as_str()),
        ("AH_HOME", home.as_str()),
        ("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE),
    ];
    let envelope = world.run_script_under(
        "terminal-run-naming-the-granted-session",
        None,
        &captcha_script(&base, false),
        &terminal_env,
    );
    person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let first = &envelope["result"]["payload"]["first"];
    if envelope["status"] != "ok" || first["via"] != "person" || first["reason"] != "no_session" {
        world.fail(format!(
            "a terminal run must hand the captcha to the person: {envelope}"
        ));
    }
    if !solver.calls().is_empty() {
        world.fail("the solver was called for a run that is not the daemon's browser host");
    }
    // The terminal run keeps its instance of the profile; the session's runs
    // below need the profile free.
    let killed = world.run_with_env(
        "kill-terminal-instance",
        &["--json", "browser", "instance", "kill", "--all"],
        "",
        &terminal_env,
    );
    let killed: Value = serde_json::from_slice(&killed.stdout).unwrap_or(Value::Null);
    if killed["killed"].as_array().is_none_or(Vec::is_empty) {
        world.fail(format!(
            "could not stop the terminal run's instance: {killed}"
        ));
    }

    // With it: the solver once, then past the cap, the person.
    let person = person_answers_handoff(daemon.clone(), world.person(), gui_token, 3);
    let envelope = run(
        "with-capability",
        &granted_id,
        &granted,
        &captcha_script(&base, true),
    );
    person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let payload = &envelope["result"]["payload"];
    if envelope["status"] != "ok"
        || payload["first"]["via"] != "solver"
        || payload["first"]["verified"] != "verified"
        || payload["second"]["via"] != "person"
        || payload["second"]["reason"] != "cap_reached"
    {
        world.fail(format!(
            "the solver once, then the person past the cap: {envelope}"
        ));
    }
    let calls = solver.calls();
    world.log(format!("solver calls={calls:?}"));
    if calls.len() != 1
        || calls[0].authorization != format!("Bearer {SOLVER_SECRET}")
        || calls[0].body["type"] != "token"
        || calls[0].body["site"] != "captcha.localhost"
        || calls[0].body["site_key"] != FIXTURE_SITE_KEY
        || calls[0].body["page_url"] != format!("{base}/item")
    {
        world.fail(format!(
            "the solver must be called exactly once, with the secret: {calls:?}"
        ));
    }
    if !site
        .requests()
        .iter()
        .any(|r| r.method == "POST" && r.body == format!("token={FIXTURE_SOLUTION}"))
    {
        world.fail("the script never posted the solver's token to the site");
    }

    // The cost counted against the cap, in the daemon's ledger.
    let month = Utc::now().format("%Y-%m").to_string();
    let spend = daemon.runtime.block_on(async {
        ah_local_db::CaptchaLedgerStore::new(daemon.state.db.pool())
            .spend(ORG, "fixture-solver", "USD", &month, None)
            .await
            .expect("the ledger")
    });
    world.log(format!("ledger spend={spend:?}"));
    if spend.spent_minor != SOLVE_COST_MINOR || spend.attempts != 1 {
        world.fail(format!(
            "the ledger must count the reported cost once: {spend:?}"
        ));
    }

    // Each attempt is audited on the grant: the solve, and the cap.
    let grant = grant_record(&daemon, &grant_id);
    world.log(format!("grant={grant}"));
    let audit: Vec<String> = grant["audit"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| e["detail"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if grant["uses"].as_array().map(Vec::len) != Some(2)
        || !audit.iter().any(|d| d.contains("solved by fixture-solver for 150"))
        || !audit.iter().any(|d| d.contains("the monthly cap is spent"))
    {
        world.fail(format!("the grant must record both attempts: {grant}"));
    }

    // The three hand-offs are captcha requests the person answered; nothing the
    // run left holds the secret.
    let rows = daemon.handoff_requests();
    if rows.len() != 3
        || rows.iter().any(|row| {
            row.kind != NotificationKind::AutomationCaptcha
                || row.state != NotificationState::Completed
        })
    {
        world.fail(format!(
            "expected three answered captcha handoffs: {}",
            serde_json::to_string(&rows).unwrap_or_default()
        ));
    }
    let everything = format!(
        "{envelope}{spend:?}{grant}{}",
        serde_json::to_string(&rows).unwrap_or_default()
    );
    if everything.contains(SOLVER_SECRET) {
        world.fail("the solver's secret leaked into the run's outputs");
    }
}

// ---------------------------------------------------------------------------
// The real-site suite's console class: the person signs in once, the suite
// then only reads (BRW-AREQ1; Browser-Command.md § The real-site suite)
// ---------------------------------------------------------------------------

/// The price every console server page shows; only the private capture may
/// hold it.
const CONSOLE_PRICE: &str = "1234.56";

/// Holds the response to the first GET of a fixture's sign-in page until the
/// test opens it, so a test can act while `ah browser real-sites sign-in` is
/// between starting its browser and handing the page to the person.
#[derive(Default)]
struct Gate {
    /// (the first request has arrived and waits, the gate is open)
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl Gate {
    /// The fixture's side: the first caller waits (at most `MAX_HOLD`)
    /// until the gate opens; every later one passes at once.
    fn pass(&self) {
        const MAX_HOLD: Duration = Duration::from_secs(40);
        let mut state = self.state.lock().unwrap();
        if state.0 {
            return;
        }
        state.0 = true;
        self.changed.notify_all();
        let deadline = Instant::now() + MAX_HOLD;
        while !state.1 && Instant::now() < deadline {
            state = self.changed.wait_timeout(state, Duration::from_millis(100)).unwrap().0;
        }
    }

    /// Whether the first request is waiting (or has waited) at the gate.
    fn held(&self) -> bool {
        self.state.lock().unwrap().0
    }

    fn open(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

/// A hosting console: every page but the sign-in page redirects to it until
/// the sign-in form posts the fixture credentials, which set a persistent
/// session cookie. Signed in, it has a server list (`/console/servers`) and a
/// page per server with its price and state, and a POST-only cancel form the
/// suite must never use. The sign-in page posts a beacon (`/beacon`) as it
/// loads, as consoles' telemetry does: a request the person did not make,
/// which no mode the page loads under lets through.
fn console_site() -> FixtureSite {
    console_site_with(None)
}

/// [`console_site`] whose first GET of the sign-in page waits at `gate`.
fn console_site_with(gate: Option<Arc<Gate>>) -> FixtureSite {
    console_fixture(gate, false, None)
}

/// The path of [`console_site_behind_an_interstitial`]'s bot check: an
/// account page whose path is no sign-in path.
const INTERSTITIAL_PATH: &str = "/_check/pow";

/// [`console_site`] whose sign-in page is behind a bot-check interstitial,
/// as a provider's account host puts one in front of its sign-in: until the
/// interstitial's own script has set its cookie, a GET of the sign-in page
/// is redirected to [`INTERSTITIAL_PATH`]. A person who presses Done there
/// has not signed in.
fn console_site_behind_an_interstitial() -> FixtureSite {
    console_fixture(None, true, None)
}

/// The host [`console_site_that_moves_host`]'s start page sends a signed-in
/// person to: an account host of the same site.
const ACCOUNT_HOST: &str = "account.console.localhost";

/// [`console_site`] whose start page, once signed in, redirects to a page of
/// another host ([`ACCOUNT_HOST`]'s `/home`), as a provider whose
/// `start_url` names its marketing or account host rather than its console.
fn console_site_that_moves_host() -> FixtureSite {
    let port = Arc::new(std::sync::OnceLock::new());
    let site = console_fixture(None, false, Some(port.clone()));
    port.set(site.port).expect("the fixture's port is set once");
    site
}

/// The console fixture: [`console_site_with`] `gate`, behind the
/// interstitial of [`console_site_behind_an_interstitial`] when
/// `interstitial`, its signed-in start page moving to [`ACCOUNT_HOST`] on
/// the port `moves_host` holds when given
/// ([`console_site_that_moves_host`]).
fn console_fixture(
    gate: Option<Arc<Gate>>,
    interstitial: bool,
    moves_host: Option<Arc<std::sync::OnceLock<u16>>>,
) -> FixtureSite {
    FixtureSite::start(Arc::new(move |method, target, cookie, body| {
        if method == "POST" && target == "/login" {
            if !(body.contains(&format!("user={FIXTURE_USER}"))
                && body.contains(&format!("pass={FIXTURE_PASSWORD}")))
            {
                return html("<h1 id=\"state\">Wrong credentials</h1>");
            }
            return (
                303,
                vec![
                    (
                        "Set-Cookie".into(),
                        "console=ok; Path=/; Max-Age=3600; HttpOnly".into(),
                    ),
                    ("Location".into(), "/console".into()),
                ],
                String::new(),
            );
        }
        if method != "GET" {
            return html("<h1>CHANGED</h1>");
        }
        if moves_host.is_some() && target == "/home" {
            return html("<h1 id=\"state\">Your account</h1>");
        }
        let moved_to = moves_host.as_deref().and_then(|port| port.get());
        if let (Some(port), "/console", true) = (moved_to, target, cookie.contains("console=ok")) {
            return (
                302,
                vec![(
                    "Location".into(),
                    format!("http://{ACCOUNT_HOST}:{port}/home"),
                )],
                String::new(),
            );
        }
        if interstitial && target.starts_with(INTERSTITIAL_PATH) {
            return html(
                "<title>Just a moment...</title>\
                 <script>document.cookie = 'checked=ok; Path=/; Max-Age=3600';</script>\
                 <h1 id=\"state\">Checking your browser</h1>\
                 <a href=\"/login\">Continue</a>",
            );
        }
        if interstitial && target.starts_with("/login") && !cookie.contains("checked=ok") {
            return (
                302,
                vec![("Location".into(), INTERSTITIAL_PATH.into())],
                String::new(),
            );
        }
        if target.starts_with("/login") {
            if let Some(gate) = gate.as_deref() {
                gate.pass();
            }
            return html(
                "<script>navigator.sendBeacon('/beacon', 'loaded')</script>\
                 <h1 id=\"state\">Sign in to the console</h1>\
                 <form id=\"login\" method=\"post\" action=\"/login\">\
                   <input id=\"user\" name=\"user\" autocomplete=\"off\" \
                     style=\"position:absolute;left:40px;top:100px;width:200px;height:30px\">\
                   <input id=\"pass\" name=\"pass\" type=\"password\" \
                     style=\"position:absolute;left:40px;top:160px;width:200px;height:30px\">\
                   <button id=\"submit\" type=\"submit\" \
                     style=\"position:absolute;left:40px;top:220px;width:120px;height:40px\">Sign in</button>\
                 </form>",
            );
        }
        if !cookie.contains("console=ok") {
            return (
                302,
                vec![("Location".into(), "/login?next=/console".into())],
                String::new(),
            );
        }
        if target.starts_with("/console/servers") {
            let mut list = String::from("<nav><a href=\"/logout\">Sign out</a></nav><main>");
            for n in 1..=3 {
                list.push_str(&format!("<a href=\"/console/server/{n}\">server {n}</a> "));
            }
            list.push_str("</main>");
            return html(&list);
        }
        if let Some(n) = target.strip_prefix("/console/server/") {
            return html(&format!(
                "<h1 class=\"srv-head\">Server {n}</h1>\
                 <p class=\"srv-price\">{CONSOLE_PRICE} EUR / month</p>\
                 <p class=\"srv-state\">Available</p>\
                 <form method=\"post\" action=\"/console/server/{n}/cancel\"><button>Cancel</button></form>"
            ));
        }
        html("<h1 id=\"state\">Console</h1>")
    }))
}

/// `ah browser real-sites ARGS` in this world, with the suite file under
/// `ah_home`.
fn real_sites(world: &World, ah_home: &Path, label: &str, args: &[&str]) -> Output {
    real_sites_with_env(world, ah_home, label, args, &[])
}

/// [`real_sites`] with extra environment variables.
fn real_sites_with_env(
    world: &World,
    ah_home: &Path,
    label: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Output {
    let mut command = world.command();
    command
        .envs(envs.iter().copied())
        // Only a daemon of this world's AH_HOME is found.
        .env_remove("AH_DAEMON_PID_FILE")
        .env_remove("AH_DAEMON_CONTROL_SOCK")
        .env("AH_HOME", ah_home)
        .env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("AH_USER_CONFIG_LOCATION")
        .args(["browser", "real-sites"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = ah_process_output::ReliableOutput::reliable_output(&mut command)
        .unwrap_or_else(|err| world.fail(format!("spawn ah: {err}")));
    world.log(format!(
        "\n== {label}: ah browser real-sites {} ==\nstatus={}\n-- stdout --\n{}\n-- stderr --\n{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    output
}

/// The suite profile of the fixture console, `real-sites-console`.
const CONSOLE_PROFILE: &str = "real-sites-console";

/// Whether the console profile's `metadata.json`, as it is on disk now,
/// holds the console to its configured `read-only` mode with no sign-in
/// record (a missing or half-written file is not a widened one).
fn console_read_only_on_disk(world: &World) -> Result<(), Value> {
    let path = world.profiles_dir.join(CONSOLE_PROFILE).join("metadata.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let Ok(metadata) = serde_json::from_str::<Value>(&text) else {
        return Ok(());
    };
    let widened = metadata["siteModes"]["default"] != "read-only"
        || metadata["siteModes"]["sites"]
            .as_array()
            .is_none_or(|sites| sites.iter().any(|s| s["mode"] != "read-only"))
        || metadata.get("realSitesSignInPending").is_some();
    if widened { Err(metadata) } else { Ok(()) }
}

/// An agent script on the console profile that loads the sign-in page and
/// posts the sign-in form's fields with `fetch`, reporting the outcome.
fn agent_post_script(site: &FixtureSite) -> String {
    format!(
        "await browser.goto('http://console.localhost:{port}/login', {{ waitUntil: 'domcontentloaded' }});\n\
         const status = await browser.evaluate(\"fetch('/login', {{ method: 'POST', headers: {{ 'content-type': 'application/x-www-form-urlencoded' }}, body: 'user={FIXTURE_USER}&pass={FIXTURE_PASSWORD}' }}).then(r => r.status, e => 'refused: ' + e)\");\n\
         return {{ status }};",
        port = site.port
    )
}

/// `ah browser real-sites sign-in --site console` as a child of the test,
/// with nobody answering it yet; its output goes to its own log file.
fn spawn_console_sign_in(world: &World, ah_home: &Path, label: &str) -> std::process::Child {
    let sign_in_log = world.log_path.with_extension(format!("{label}.log"));
    let log_file = || OpenOptions::new().create(true).append(true).open(&sign_in_log).unwrap();
    world.log(format!("{label}: sign-in log {}", sign_in_log.display()));
    world
        .command()
        .env("AH_HOME", ah_home)
        .env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("AH_USER_CONFIG_LOCATION")
        .args([
            "browser",
            "real-sites",
            "sign-in",
            "--site",
            "console",
            "--timeout",
            "120",
        ])
        .stdin(Stdio::null())
        .stdout(log_file())
        .stderr(log_file())
        .spawn()
        .unwrap_or_else(|err| world.fail(format!("spawn the sign-in: {err}")))
}

/// `AH_HOME` of a world with a suite file of one site, the fixture console
/// `site` (read-only, `retries = 2`).
fn write_console_suite(world: &World, site: &FixtureSite) -> PathBuf {
    let base = format!("http://console.localhost:{}", site.port);
    let ah_home = world.tmp.path().join("ah-home");
    fs::create_dir_all(&ah_home).unwrap();
    fs::write(
        ah_home.join("browser-real-sites.toml"),
        format!(
            "[defaults]\nquery = \"server\"\nresults = 2\n\
             [pacing]\nmin_delay_ms = 50\nmax_delay_ms = 150\nretry_delay_ms = 100\nsettle_ms = 200\n\
             [[sites]]\nid = \"console\"\nclass = \"hosting-console\"\nstart_url = \"{base}/console\"\n\
             mode = \"read-only\"\nsearch_url = \"{base}/console/servers?q={{query}}\"\n\
             sign_in_url = \"{base}/login\"\nlisting_selector = \".srv-head\"\n\
             price_selector = \".srv-price\"\navailability_selector = \".srv-state\"\n\
             timeout_secs = 120\nretries = 2\n"
        ),
    )
    .unwrap();
    ah_home
}

/// The person's turn at a console sign-in `request`: open its remote view,
/// type the fixture credentials into the sign-in form and submit it, wait
/// until the form's POST reached the console (whose requests are
/// `site_requests`), then press Done.
fn sign_in_through_the_view(
    person: &Person,
    request: &ah_notification_routing::Notification,
    site_requests: &Mutex<Vec<SeenRequest>>,
) {
    let mut view = open_the_view(person, request);
    view.click(USER_FIELD);
    view.type_text(FIXTURE_USER);
    view.click(PASS_FIELD);
    view.type_text(FIXTURE_PASSWORD);
    view.click(SUBMIT_BUTTON);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !site_requests.lock().unwrap().iter().any(|r| r.method == "POST") {
        if Instant::now() > deadline {
            person.fail("the person's sign-in never reached the console");
        }
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_millis(1500));
    view.send(json!({ "type": "done" }));
}

/// Open `request`'s remote view as the person and wait for its first frame.
fn open_the_view(person: &Person, request: &ah_notification_routing::Notification) -> ViewSocket {
    let view_url = request.payload.extras["visual_handoff_url"]
        .as_str()
        .expect("visual_handoff_url")
        .to_string();
    fetch_control_page(person, &view_url);
    let mut view = ViewSocket::open(&view_url);
    view.wait_for_frame(person);
    view
}

/// The hosting-console class of the real-site suite, end to end on a
/// fixture console: before anyone signs in, the suite reports
/// `sign_in_required` (it never signs in); `ah browser real-sites sign-in`
/// hands the console's sign-in page to the person, who signs in through the
/// remote view; the suite then reads the signed-in console on the persisted
/// profile with GETs only, and captures a server page whose price and
/// availability are readable. No real console is touched.
#[test]
fn real_site_suite_console_class_after_person_login() {
    let world = World::new("real_site_suite_console_class_after_person_login");
    require_automation_host(&world);
    let site = console_site();
    let ah_home = write_console_suite(&world, &site);
    let report_of = |label: &str, expect_exit: i32| -> Value {
        let dir = world.tmp.path().join(format!("report-{label}"));
        let output = real_sites(
            &world,
            &ah_home,
            label,
            &["--output-dir", dir.to_str().unwrap()],
        );
        if output.status.code() != Some(expect_exit) {
            world.fail(format!(
                "{label}: expected exit {expect_exit}, got {}",
                output.status
            ));
        }
        let text = fs::read_to_string(dir.join("report.json"))
            .unwrap_or_else(|err| world.fail(format!("{label}: no report: {err}")));
        world.log(format!("{label} report.json:\n{text}"));
        serde_json::from_str(&text).unwrap()
    };
    let posts =
        |site: &FixtureSite| site.requests().into_iter().filter(|r| r.method != "GET").count();

    // Signed out: the suite reports it, does not retry it, and never signs in.
    let report = report_of("signed-out", 3);
    let entry = &report["sites"][0];
    if entry["class"] != "hosting-console"
        || entry["outcome"] != "error"
        || entry["reason"] != "sign_in_required"
        || entry["attempts"].as_array().map(Vec::len) != Some(1)
    {
        world.fail(format!(
            "a signed-out console should be sign_in_required, once: {entry}"
        ));
    }
    if posts(&site) != 0 {
        world.fail(format!(
            "the suite posted to the console: {:?}",
            site.requests()
        ));
    }

    // The person signs in once, through the handoff's remote view.
    let metadata_path = world.profiles_dir.join("real-sites-console/metadata.json");
    let person = {
        let world = world.person();
        let site_requests = site.requests.clone();
        let metadata_path = metadata_path.clone();
        thread::spawn(move || {
            let request = wait_for_request(&world, 1);
            // Once the page waits on the person, the profile on disk is back
            // to the configured mode (only the open page keeps the widened
            // one), and the person's form must still post through it.
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let metadata = fs::read_to_string(&metadata_path).unwrap_or_default();
                let metadata: Value = serde_json::from_str(&metadata).unwrap_or(Value::Null);
                if metadata["siteModes"]["sites"][0]["mode"] == "read-only"
                    && metadata.get("realSitesSignInPending").is_none()
                {
                    break;
                }
                if Instant::now() > deadline {
                    world.fail(format!(
                        "the profile stayed widened while the person signed in: {metadata}"
                    ));
                }
                thread::sleep(Duration::from_millis(100));
            }
            sign_in_through_the_view(&world, &request, &site_requests);
            request
        })
    };
    let output = real_sites(
        &world,
        &ah_home,
        "sign-in",
        &["sign-in", "--site", "console", "--timeout", "300", "--json"],
    );
    let request = person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    if !output.status.success() || answer["signed_in"] != true {
        world.fail(format!(
            "the sign-in did not succeed: {} {answer}",
            output.status
        ));
    }
    if request.kind != NotificationKind::AutomationLoginExpired {
        world.fail(format!(
            "the sign-in raised {:?}, not a login handoff",
            request.kind
        ));
    }
    // Only the person's form posted: the sign-in page's own beacon, sent as
    // it loaded and before the handoff, was refused (the page loads under
    // the configured read-only mode; only the handoff widens it).
    if !site.saw("POST", "/login") || posts(&site) != 1 || site.saw("POST", "/beacon") {
        world.fail(format!(
            "expected the person's one sign-in POST: {:?}",
            site.requests()
        ));
    }
    // The site's configured mode is back on the profile.
    let metadata: Value =
        serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    if metadata["siteModes"]["sites"][0]["mode"] != "read-only"
        || metadata.get("realSitesSignInPending").is_some()
    {
        world.fail(format!("the sign-in left the console writable: {metadata}"));
    }

    // Signed in on the persisted profile: the suite reads, captures, passes.
    let before = site.requests().len();
    let report = report_of("signed-in", 0);
    let during: Vec<SeenRequest> = site.requests().split_off(before);
    let entry = &report["sites"][0];
    let listings = entry["attempts"][0]["listings"].as_array().cloned().unwrap_or_default();
    if entry["outcome"] != "pass"
        || listings.len() != 2
        || listings.iter().any(|l| {
            l["detected_by"] != "selector"
                || l["price_readable"] != true
                || l["availability_readable"] != true
                || l["availability"] != "in_stock"
                || l["captured"] != true
        })
    {
        world.fail(format!(
            "the signed-in console was not read and captured: {entry}"
        ));
    }
    if during.is_empty()
        || during.iter().any(|r| {
            r.method != "GET" || r.target.starts_with("/logout") || r.target.starts_with("/login")
        })
    {
        world.fail(format!(
            "the suite wrote to, signed out of or was sent to the sign-in of the console: {during:?}"
        ));
    }
    let captures = ah_home.join("browser-real-sites/captures");
    let run = fs::read_dir(&captures)
        .unwrap_or_else(|err| world.fail(format!("no captures: {err}")))
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join("console/attempt-1/listing-0.json").is_file())
        .unwrap_or_else(|| world.fail("no capture of the console's server page"));
    let snapshot = fs::read_to_string(run.join("console/attempt-1/listing-0.json")).unwrap();
    if !snapshot.contains(CONSOLE_PRICE) || !run.join("console/attempt-1/listing-0.png").is_file() {
        world.fail(format!("the capture lacks the server page: {snapshot}"));
    }
    let report_text = report.to_string();
    if report_text.contains(CONSOLE_PRICE) || report_text.contains("/console/server") {
        world.fail("the shareable report holds console content");
    }
}

/// A killed sign-in leaves nothing widened. `ah browser real-sites sign-in`
/// is killed (SIGKILL) while its browser is loading the sign-in page,
/// before the person has it; the profile on disk never held anything but
/// the configured mode, and an agent script that then tries to post the
/// console's sign-in form on that profile never reaches the console. The
/// sign-in's widening lived only in its own browser's memory, so there is
/// nothing to put back; the profile is read-only with no record left.
#[test]
fn real_site_sign_in_killed_mid_window_leaves_the_site_read_only() {
    let world = World::new("real_site_sign_in_killed_mid_window_leaves_the_site_read_only");
    require_automation_host(&world);
    let gate = Arc::new(Gate::default());
    let site = console_site_with(Some(gate.clone()));
    let ah_home = write_console_suite(&world, &site);

    // The sign-in, as its own process, with nobody to answer it. Its page
    // load waits at the gate: the sign-in is between starting its browser
    // and the handoff, the window a widened profile would be open in.
    let mut sign_in = spawn_console_sign_in(&world, &ah_home, "sign-in");
    let deadline = Instant::now() + Duration::from_secs(90);
    while !gate.held() {
        if let Err(metadata) = console_read_only_on_disk(&world) {
            let _ = sign_in.kill();
            world.fail(format!(
                "the sign-in widened the profile on disk: {metadata}"
            ));
        }
        if Instant::now() > deadline {
            let _ = sign_in.kill();
            world.fail("the sign-in never loaded the sign-in page");
        }
        thread::sleep(Duration::from_millis(20));
    }
    // Killed outright (our own child, by handle): nothing of it runs on.
    sign_in.kill().unwrap();
    let status = sign_in.wait().unwrap();
    gate.open();
    world.log(format!("sign-in killed: {status}"));
    if let Err(metadata) = console_read_only_on_disk(&world) {
        world.fail(format!(
            "the killed sign-in left the profile widened: {metadata}"
        ));
    }

    // An agent script on the profile now tries to post the sign-in form.
    let output = world.run(
        "agent-after-kill",
        &[
            "browser",
            "run-script",
            "--profile",
            CONSOLE_PROFILE,
            "--json",
            "--timeout",
            "120",
        ],
        &agent_post_script(&site),
    );
    world.log(format!("agent script: {}", output.status));
    if site.requests().iter().any(|r| r.method != "GET") {
        world.fail(format!(
            "an agent script posted to the console after the sign-in was killed: {:?}",
            site.requests()
        ));
    }
    if let Err(after) = console_read_only_on_disk(&world) {
        world.fail(format!(
            "the profile was not left in its configured mode: {after}"
        ));
    }
    let after: Value = serde_json::from_str(
        &fs::read_to_string(world.profiles_dir.join(CONSOLE_PROFILE).join("metadata.json"))
            .unwrap(),
    )
    .unwrap();
    if after["siteModes"]["sites"][0]["mode"] != "read-only"
        || after.get("realSitesSignInPending").is_some()
    {
        world.fail(format!(
            "the profile was not put back to its configured mode: {after}"
        ));
    }
}

/// Whether an agent script's envelope shows its post refused by the site
/// modes: the script's own `fetch` failed, or the run ended with
/// `SITE_MODE_REFUSED`.
fn post_was_refused(envelope: &Value) -> bool {
    envelope["error"]["code"] == "SITE_MODE_REFUSED"
        || envelope["result"]["payload"]["status"]
            .as_str()
            .is_some_and(|status| status.starts_with("refused"))
}

/// The window the sign-in of commit 1737e24c94 left open: between starting
/// its browser and handing the page to the person, its profile on disk
/// said `agent`, so another `ah browser` command on the profile could post.
/// Here the sign-in's page load waits at a gate (so the window lasts as
/// long as the test needs), and an agent script runs on the same profile
/// in it: the profile on disk stays read-only throughout, the script's post
/// is refused by the site modes and never reaches the console, though its
/// GET of the same page does. The sign-in then goes on to its handoff
/// (proving it was alive in the window) and the person declines it.
#[test]
fn real_site_sign_in_window_holds_agent_scripts_to_the_configured_mode() {
    let world = World::new("real_site_sign_in_window_holds_agent_scripts_to_the_configured_mode");
    require_automation_host(&world);
    let gate = Arc::new(Gate::default());
    let site = console_site_with(Some(gate.clone()));
    let ah_home = write_console_suite(&world, &site);
    let mut sign_in = spawn_console_sign_in(&world, &ah_home, "sign-in");
    let stop = |sign_in: &mut std::process::Child, message: String| -> ! {
        let _ = sign_in.kill();
        let _ = sign_in.wait();
        gate.open();
        world.fail(message)
    };
    let deadline = Instant::now() + Duration::from_secs(90);
    while !gate.held() {
        if let Err(metadata) = console_read_only_on_disk(&world) {
            stop(
                &mut sign_in,
                format!("the sign-in widened the profile on disk: {metadata}"),
            );
        }
        if Instant::now() > deadline {
            stop(
                &mut sign_in,
                "the sign-in never loaded the sign-in page".into(),
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
    if let Err(metadata) = console_read_only_on_disk(&world) {
        stop(
            &mut sign_in,
            format!("the profile is widened in the window: {metadata}"),
        );
    }

    // In the window: an agent script on the sign-in's profile.
    let output = world.run(
        "agent-in-window",
        &[
            "browser",
            "run-script",
            "--profile",
            CONSOLE_PROFILE,
            "--json",
            "--timeout",
            "120",
        ],
        &agent_post_script(&site),
    );
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    if !matches!(sign_in.try_wait(), Ok(None)) {
        stop(
            &mut sign_in,
            "the sign-in ended before the agent script did".into(),
        );
    }
    if let Err(metadata) = console_read_only_on_disk(&world) {
        stop(
            &mut sign_in,
            format!("the profile is widened in the window: {metadata}"),
        );
    }
    let login_gets = site
        .requests()
        .iter()
        .filter(|r| r.method == "GET" && r.target.starts_with("/login"))
        .count();
    if site.requests().iter().any(|r| r.method != "GET") {
        stop(
            &mut sign_in,
            format!(
                "an agent script posted in the sign-in's window: {:?}",
                site.requests()
            ),
        );
    }
    if login_gets < 2 || !post_was_refused(&envelope) {
        stop(
            &mut sign_in,
            format!(
                "the agent script should have loaded the page and been refused its post \
                 ({login_gets} GETs of the sign-in page): {envelope}"
            ),
        );
    }

    // The sign-in goes on: its page loads, it reaches the person, who
    // declines.
    gate.open();
    let person = world.person();
    let request = wait_for_request(&person, 1);
    answer_in_inbox(&world.database, request.id, "decline");
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = sign_in.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            stop(&mut sign_in, "the declined sign-in never ended".into());
        }
        thread::sleep(Duration::from_millis(100));
    };
    world.log(format!("declined sign-in: {status}"));
    if status.success() {
        world.fail("a declined sign-in reported success");
    }
    if site.requests().iter().any(|r| r.method != "GET") {
        world.fail(format!(
            "something posted to the console: {:?}",
            site.requests()
        ));
    }
    if let Err(metadata) = console_read_only_on_disk(&world) {
        world.fail(format!("the sign-in left the profile widened: {metadata}"));
    }
}

/// The console's suite profile as the suite writes it: the console's own
/// entry and the default `read-only`.
const CONSOLE_SITE_MODES: &str = r#"{ "default": "read-only", "sites": [{ "site": "console.localhost", "mode": "read-only" }] }"#;

/// Write the console's suite profile (no cookies, [`CONSOLE_SITE_MODES`]).
fn write_read_only_console_profile(world: &World) {
    let profile_dir = world.profiles_dir.join(CONSOLE_PROFILE);
    fs::create_dir_all(profile_dir.join("browsers/chromium")).unwrap();
    let now = Utc::now().to_rfc3339();
    let modes: Value = serde_json::from_str(CONSOLE_SITE_MODES).unwrap();
    fs::write(
        profile_dir.join("metadata.json"),
        serde_json::to_string_pretty(&json!({
            "schemaVersion": 2,
            "profileName": CONSOLE_PROFILE,
            "createdAt": now,
            "updatedAt": now,
            "createdBy": ["ah-cli-test"],
            "loginExpectations": [],
            "siteModes": modes,
        }))
        .unwrap(),
    )
    .unwrap();
}

/// A durable instance's host never passes the sign-in widening on. Any
/// process that reads the instance's host file (its port and token) can
/// send it an eval, so the widening (`personSignIn`) travels only over the
/// stdio link of the Electron host the sign-in starts itself. Here an eval
/// that asks for it, sent straight to the host with the instance's token
/// and every other field right (the profile's own site modes, a caller that
/// answers handoffs), is refused with `INVALID_ARGUMENT` before anything
/// runs; the same eval without it runs.
#[test]
fn a_durable_instance_host_refuses_the_sign_in_widening() {
    let world = World::new("a_durable_instance_host_refuses_the_sign_in_widening");
    require_automation_host(&world);
    write_read_only_console_profile(&world);
    let created = world.run(
        "instance-new",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            CONSOLE_PROFILE,
            "--json",
        ],
        "",
    );
    let created: Value = serde_json::from_slice(&created.stdout).unwrap_or(Value::Null);
    let id = created["id"].as_str().unwrap_or_default().to_string();
    if id.is_empty() {
        world.fail(format!("instance new: {created}"));
    }
    let host_file = world.runtime_dir.join("browser-entities").join(format!("{id}.host"));
    let state: Value =
        serde_json::from_str(&fs::read_to_string(&host_file).unwrap_or_else(|err| {
            world.fail(format!("no host file {}: {err}", host_file.display()))
        }))
        .unwrap();
    if state["state"]["status"] != "ready" {
        world.fail(format!("the instance's host is not ready: {state}"));
    }
    let port = state["state"]["port"].as_u64().unwrap() as u16;
    let token = state["state"]["token"].as_str().unwrap().to_string();
    let eval = |options: Value| -> Value {
        let request = json!({
            "schema": state["schema"],
            "token": token,
            "request": {
                "method": "eval",
                "script": "return 'ran';",
                "profile": { "name": CONSOLE_PROFILE },
                "options": options,
                "site_modes": serde_json::from_str::<Value>(CONSOLE_SITE_MODES).unwrap(),
                "timeout_ms": 20000,
                "host_calls": true,
            },
        });
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        writeln!(stream, "{request}").unwrap();
        // The final answer is the line with `ok`; a forwarded call (none is
        // expected) would come before it.
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                world.fail("the host closed the connection without answering");
            }
            let value: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
            if value.get("ok").is_some() {
                world.log(format!("host answer: {value}"));
                return value;
            }
        }
    };
    let asked =
        eval(json!({ "timeoutMs": 20000, "personSignIn": { "site": "console.localhost" } }));
    if asked["ok"] != false
        || asked["error"]["code"] != "INVALID_ARGUMENT"
        || !asked["error"]["message"].as_str().unwrap_or_default().contains("personSignIn")
    {
        world.fail(format!("the host passed the sign-in widening on: {asked}"));
    }
    let plain = eval(json!({ "timeoutMs": 20000 }));
    if plain["ok"] != true || plain["value"]["result"] != "ran" {
        world.fail(format!("a plain eval should run on the instance: {plain}"));
    }
}

/// An agent script cannot ask for the sign-in's widening. On the console
/// profile (the console `read-only`), a script hands the sign-in page to
/// the person with every option a sign-in widening could be named by
/// (`personSignIn`, `siteModes`, `driver`); the person signs in through
/// the remote view, and the form's post is refused by the site modes and
/// never reaches the console. Only `ah browser real-sites sign-in` widens,
/// through its own browser
/// (`real_site_suite_console_class_after_person_login`).
#[test]
fn an_agent_handoff_cannot_ask_for_the_sign_in_widening() {
    let world = World::new("an_agent_handoff_cannot_ask_for_the_sign_in_widening");
    require_automation_host(&world);
    let site = console_site();
    write_read_only_console_profile(&world);

    let person = {
        let world = world.person();
        let site_requests = site.requests.clone();
        thread::spawn(move || {
            let request = wait_for_request(&world, 1);
            let view_url = request.payload.extras["visual_handoff_url"]
                .as_str()
                .expect("visual_handoff_url")
                .to_string();
            fetch_control_page(&world, &view_url);
            let mut view = ViewSocket::open(&view_url);
            view.wait_for_frame(&world);
            view.click(USER_FIELD);
            view.type_text(FIXTURE_USER);
            view.click(PASS_FIELD);
            view.type_text(FIXTURE_PASSWORD);
            view.click(SUBMIT_BUTTON);
            // Long enough for a post the modes let through to arrive (it
            // does within a second in the sign-in test).
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline
                && !site_requests.lock().unwrap().iter().any(|r| r.method == "POST")
            {
                thread::sleep(Duration::from_millis(100));
            }
            view.send(json!({ "type": "done" }));
        })
    };
    let script = format!(
        "await browser.goto('http://console.localhost:{port}/login', {{ waitUntil: 'domcontentloaded' }});\n\
         await ah.requestHumanAttention({{ kind: 'login_expired', title: 'Sign in', expect_response: false, \
           expires_in_secs: 120, personSignIn: {{ site: 'console.localhost' }}, \
           siteModes: {{ default: 'agent', sites: [] }}, driver: 'person' }});\n\
         return {{ path: await browser.evaluate('location.pathname') }};",
        port = site.port
    );
    let output = world.run(
        "agent-handoff",
        &[
            "browser",
            "run-script",
            "--profile",
            CONSOLE_PROFILE,
            "--json",
            "--timeout",
            "180",
        ],
        &script,
    );
    person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    if site.requests().iter().any(|r| r.method != "GET") {
        world.fail(format!(
            "an agent script's handoff let the person's form post: {:?}",
            site.requests()
        ));
    }
    // The person's submit happened and was refused (not merely lost).
    if envelope["error"]["code"] != "SITE_MODE_REFUSED" {
        world.fail(format!(
            "the person's sign-in post should have been refused by the site modes: {envelope}"
        ));
    }
}

/// A sign-in whose page never reaches the person (the automation host does
/// not start) fails, and the profile keeps the site's configured mode with
/// no pending record: nothing was ever widened on disk.
#[test]
fn real_site_sign_in_that_never_hands_off_restores_the_mode() {
    let world = World::new("real_site_sign_in_that_never_hands_off_restores_the_mode");
    let site = console_site();
    let ah_home = write_console_suite(&world, &site);
    // The automation host cannot start (its Electron is a program that
    // exits at once), so the page never loads and nothing waits on a person.
    let mut command = world.command();
    command
        .env("AH_HOME", &ah_home)
        .env("AH_ELECTRON_PATH", "/usr/bin/false")
        .env_remove("CI")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("AH_USER_CONFIG_LOCATION")
        .args([
            "browser",
            "real-sites",
            "sign-in",
            "--site",
            "console",
            "--timeout",
            "60",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = ah_process_output::ReliableOutput::reliable_output(&mut command)
        .unwrap_or_else(|err| world.fail(format!("spawn ah: {err}")));
    world.log(format!(
        "sign-in without a host: {}\n-- stdout --\n{}\n-- stderr --\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    if output.status.success() {
        world.fail("a sign-in whose page never loaded reported success");
    }
    let metadata: Value = serde_json::from_str(
        &fs::read_to_string(world.profiles_dir.join("real-sites-console/metadata.json")).unwrap(),
    )
    .unwrap();
    if metadata["siteModes"]["sites"][0]["mode"] != "read-only"
        || metadata.get("realSitesSignInPending").is_some()
    {
        world.fail(format!("the sign-in left the console widened: {metadata}"));
    }
    if site.requests().iter().any(|r| r.method != "GET") {
        world.fail(format!(
            "something posted to the console: {:?}",
            site.requests()
        ));
    }
}

/// What the sign-in printed to its stderr once its request was raised
/// (`browser_handoff::raised_announcement`): the request's id, how to list
/// it and its remote view's loopback address, before the person answered.
fn check_sign_in_announcement(
    world: &World,
    output: &Output,
    request: &ah_notification_routing::Notification,
) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let view_url = request.payload.extras["visual_handoff_url"].as_str().unwrap_or_default();
    let announced = stderr.contains(&format!(
        "ah browser: waiting for a person: inbox request {} (login_expired: ",
        request.id
    )) && stderr.contains("  list it:     ah inbox list --kind browser_handoff\n")
        && view_url.starts_with("http://127.0.0.1:")
        && stderr.contains(&format!("  remote view: {view_url}\n"));
    if !announced {
        world.fail(format!(
            "the sign-in did not say where its request and view are: {stderr}"
        ));
    }
}

/// A person who presses Done on a page that is no sign-in page has not
/// signed in. The fixture console's sign-in page is behind a bot-check
/// interstitial at an account path ([`INTERSTITIAL_PATH`], no sign-in word
/// in it), as a provider's account host puts one there; the person opens
/// the remote view on the interstitial and presses Done without signing
/// in. The sign-in then loads the console's start page, which still
/// redirects to the sign-in page: it reports not signed in
/// (`still_on_sign_in`) and exits nonzero. (It used to judge only where the
/// page was left, and took the interstitial for a signed-in console.)
#[test]
fn real_site_sign_in_done_on_an_interstitial_is_not_signed_in() {
    let world = World::new("real_site_sign_in_done_on_an_interstitial_is_not_signed_in");
    require_automation_host(&world);
    let site = console_site_behind_an_interstitial();
    let ah_home = write_console_suite(&world, &site);
    let person = {
        let person = world.person();
        let site_requests = site.requests.clone();
        thread::spawn(move || {
            let request = wait_for_request(&person, 1);
            let on_interstitial = site_requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.method == "GET" && r.target.starts_with(INTERSTITIAL_PATH));
            if !on_interstitial {
                person.fail("the sign-in page was not behind the interstitial");
            }
            let mut view = open_the_view(&person, &request);
            view.send(json!({ "type": "done" }));
            request
        })
    };
    let output = real_sites(
        &world,
        &ah_home,
        "sign-in",
        &["sign-in", "--site", "console", "--timeout", "120", "--json"],
    );
    let request = person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    if output.status.success()
        || answer["signed_in"] != false
        || answer["reason"] != "still_on_sign_in"
    {
        world.fail(format!(
            "Done on the interstitial should not sign the console in: {} {answer}",
            output.status
        ));
    }
    if !String::from_utf8_lossy(&output.stderr)
        .contains("site console is not signed in: still_on_sign_in")
    {
        world.fail("the sign-in's error does not say why it is not signed in");
    }
    check_sign_in_announcement(&world, &output, &request);
    // The check loaded the start page (a GET) and was sent to the sign-in
    // page; nothing posted.
    let requests = site.requests();
    let after_done = requests
        .iter()
        .skip_while(|r| !r.target.starts_with(INTERSTITIAL_PATH))
        .any(|r| r.method == "GET" && r.target == "/console");
    if !after_done || requests.iter().any(|r| r.method != "GET") {
        world.fail(format!(
            "expected the start page's GET after the person's turn, and only GETs: {requests:?}"
        ));
    }
    if let Err(metadata) = console_read_only_on_disk(&world) {
        world.fail(format!("the sign-in left the profile widened: {metadata}"));
    }
}

/// The sign-in is strict about `start_url`'s own host: a console whose
/// start page, once the person has signed in, opens on another host (an
/// account host of the same site, [`ACCOUNT_HOST`]) is not reported signed
/// in, since a page on any other host proves nothing about the console.
/// The person really signs in through the remote view; the sign-in reports
/// `left_the_start_page`, exits nonzero, and tells the operator (in its
/// JSON `hint` and its error) to point `start_url` at a page of the
/// console's own host, naming the host the start page opened on.
#[test]
fn real_site_sign_in_whose_start_page_moves_host_says_to_point_start_url_there() {
    let world =
        World::new("real_site_sign_in_whose_start_page_moves_host_says_to_point_start_url_there");
    require_automation_host(&world);
    let site = console_site_that_moves_host();
    let ah_home = write_console_suite(&world, &site);
    let person = {
        let person = world.person();
        let site_requests = site.requests.clone();
        thread::spawn(move || {
            let request = wait_for_request(&person, 1);
            sign_in_through_the_view(&person, &request, &site_requests);
            request
        })
    };
    let output = real_sites(
        &world,
        &ah_home,
        "sign-in",
        &["sign-in", "--site", "console", "--timeout", "120", "--json"],
    );
    let request = person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let hint = answer["hint"].as_str().unwrap_or_default();
    if output.status.success()
        || answer["signed_in"] != false
        || answer["reason"] != "left_the_start_page"
        || !hint.contains(&format!("opened on {ACCOUNT_HOST}"))
        || !hint.contains(
            "set start_url in browser-real-sites.toml to a page of the console's own host",
        )
    {
        world.fail(format!(
            "a start page on another host should not count as signed in: {} {answer}",
            output.status
        ));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains(&format!(
        "site console is not signed in: left_the_start_page: {hint}"
    )) {
        world.fail(format!(
            "the sign-in's error does not say what to change: {stderr}"
        ));
    }
    check_sign_in_announcement(&world, &output, &request);
    if !site.saw("GET", "/home")
        || site.requests().iter().filter(|r| r.method != "GET").count() != 1
    {
        world.fail(format!(
            "expected the person's one sign-in POST and the start page's move: {:?}",
            site.requests()
        ));
    }
    if let Err(metadata) = console_read_only_on_disk(&world) {
        world.fail(format!("the sign-in left the profile widened: {metadata}"));
    }
}

/// The general per-script limit of the Electron host, lowered for a test
/// (`SCRIPT_TIMEOUT_LIMIT_ENV` in `site-modes.ts`; it can only lower it).
const LOWERED_SCRIPT_LIMIT: (&str, &str) = ("AH_AUTOMATION_MAX_SCRIPT_TIMEOUT_MS", "20000");

/// A person who arrives after the host's limit on an agent script has
/// passed can still sign in. With that limit lowered to 20 s (the
/// built-in one is five minutes), an agent's `ah browser run-script` asking
/// for 60 s is refused by the host while one asking for 15 s runs; the
/// sign-in, asking for 90 s, is not cut off: the person comes to it only
/// once 25 s have passed, signs in through the remote view, and the run,
/// longer than 20 s, reports the console signed in. Only the sign-in's own
/// run gets the longer limit (its `personSignIn` option, which no agent
/// script can set).
#[test]
fn real_site_sign_in_outlasts_the_hosts_script_limit() {
    let world = World::new("real_site_sign_in_outlasts_the_hosts_script_limit");
    require_automation_host(&world);
    let site = console_site();
    let ah_home = write_console_suite(&world, &site);
    let script_with = |label: &str, timeout: &str| -> Value {
        let output = world.run_with_env(
            label,
            &[
                "browser",
                "run-script",
                "--profile",
                PROFILE,
                "--json",
                "--timeout",
                timeout,
            ],
            "return 'ran';",
            &[LOWERED_SCRIPT_LIMIT],
        );
        serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
    };
    let long = script_with("agent-long", "60");
    let refused = long["error"]["message"]
        .as_str()
        .is_some_and(|m| m.contains("options.timeoutMs") && m.contains("20000"));
    if !refused {
        world.fail(format!(
            "an agent script past the host's limit should be refused: {long}"
        ));
    }
    let short = script_with("agent-short", "15");
    if short["result"]["payload"] != "ran" {
        world.fail(format!(
            "an agent script within the host's limit should run: {short}"
        ));
    }

    let started = Instant::now();
    let person = {
        let person = world.person();
        let site_requests = site.requests.clone();
        thread::spawn(move || {
            let request = wait_for_request(&person, 1);
            // The person comes to it late: past the agent scripts' limit.
            let arrive = started + Duration::from_secs(25);
            thread::sleep(arrive.saturating_duration_since(Instant::now()));
            sign_in_through_the_view(&person, &request, &site_requests);
            request
        })
    };
    let output = real_sites_with_env(
        &world,
        &ah_home,
        "sign-in",
        &["sign-in", "--site", "console", "--timeout", "90", "--json"],
        &[LOWERED_SCRIPT_LIMIT],
    );
    let took = started.elapsed();
    let request = person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    world.log(format!("the sign-in took {took:?}"));
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    if !output.status.success() || answer["signed_in"] != true || !answer["reason"].is_null() {
        world.fail(format!(
            "the late person's sign-in did not succeed: {} {answer}",
            output.status
        ));
    }
    if took <= Duration::from_secs(20) {
        world.fail(format!(
            "the sign-in ({took:?}) did not outlast the lowered limit"
        ));
    }
    check_sign_in_announcement(&world, &output, &request);
    if !site.saw("POST", "/login")
        || site.requests().iter().filter(|r| r.method != "GET").count() != 1
    {
        world.fail(format!(
            "expected the person's one sign-in POST: {:?}",
            site.requests()
        ));
    }
    if let Err(metadata) = console_read_only_on_disk(&world) {
        world.fail(format!("the sign-in left the profile widened: {metadata}"));
    }
}

/// The real local daemon of a world, as `ah daemon serve` with `AH_HOME` =
/// `ah_home` (its PID file and control socket there) and the world's
/// notification store, in a home of its own; killed when dropped.
struct ServedDaemon {
    child: std::process::Child,
    base: String,
    control_sock: PathBuf,
}

impl Drop for ServedDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl ServedDaemon {
    /// `ah` in the daemon's own environment: the world's variables, home
    /// and `AH_HOME`, and nothing of the runner's own daemon or session (its
    /// socket, PID file and spawner variables), as in
    /// `a_directly_launched_sandboxed_agent_browses_through_the_real_daemon`.
    fn command(world: &World, ah_home: &Path) -> Command {
        let home = world.tmp.path().join("daemon-home");
        fs::create_dir_all(&home).unwrap();
        let mut command = world.command();
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            let ambient = ["AH_", "_AH_", "XDG_"].iter().any(|prefix| name.starts_with(prefix));
            let kept = [
                "AH_DEV_MODE",
                "AH_SANDBOX_TOOLS_DIR",
                "AH_ELECTRON_PATH",
                "AH_AUTOMATION_SESSIONS_DIR",
                "AH_DAEMON_DB_PATH",
            ];
            if ambient && !kept.contains(&name) {
                command.env_remove(name);
            }
        }
        command
            .env("AH_AUTOMATION_SESSIONS_DIR", &world.runtime_dir)
            .env("AH_DAEMON_DB_PATH", &world.database)
            .env_remove("CI")
            .env_remove("GITHUB_ACTIONS")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AH_HOME", ah_home);
        command
    }

    fn start(world: &World, ah_home: &Path) -> Self {
        let log = world.log_path.with_extension("daemon.log");
        let log_file = || OpenOptions::new().create(true).append(true).open(&log).unwrap();
        world.log(format!("daemon log {}", log.display()));
        let child = Self::command(world, ah_home)
            .args(["daemon", "serve", "--idle-timeout", "0"])
            .stdin(Stdio::null())
            .stdout(log_file())
            .stderr(log_file())
            .spawn()
            .unwrap_or_else(|err| world.fail(format!("spawn ah daemon serve: {err}")));
        let mut daemon = Self {
            child,
            base: String::new(),
            control_sock: ah_home.join("daemon.sock"),
        };
        let pid_file = ah_home.join("server.pid");
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let pid: Value = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or(Value::Null);
            if let (Some(port), true) = (
                pid["rest"]["port"].as_u64().filter(|port| *port != 0),
                std::os::unix::net::UnixStream::connect(&daemon.control_sock).is_ok(),
            ) {
                daemon.base = format!("http://127.0.0.1:{port}");
                break;
            }
            if Instant::now() > deadline {
                world.fail(format!(
                    "ah daemon serve never started (log: {})",
                    log.display()
                ));
            }
            thread::sleep(Duration::from_millis(200));
        }
        daemon
    }

    /// A GUI token of the person, as the desktop app gets one: `ah webui
    /// --gui-token`, which the daemon attests on its control socket.
    fn gui_token(&self, world: &World, ah_home: &Path) -> String {
        let output = ah_process_output::ReliableOutput::reliable_output(
            Self::command(world, ah_home)
                .args(["webui", "--gui-token"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .unwrap_or_else(|err| world.fail(format!("spawn ah webui: {err}")));
        let line: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        line["token"].as_str().map(str::to_string).unwrap_or_else(|| {
            world.fail(format!(
                "ah webui --gui-token gave no token: {} {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ))
        })
    }

    /// `method` on `path` of the daemon's REST API with `headers`: the status
    /// and the body.
    fn call(&self, method: reqwest::Method, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
        runtime().block_on(async {
            let mut request =
                reqwest::Client::new().request(method, format!("{}{path}", self.base));
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let response = request.send().await.expect("daemon request");
            let status = response.status().as_u16();
            (status, response.text().await.unwrap_or_default())
        })
    }
}

/// A terminal sign-in's view opens through the daemon, so the inbox's Open
/// is not a dead link. With the real local daemon running, `ah browser
/// real-sites sign-in` registers with it (the person's connection-bound
/// UI credential) and attests its request as that registration's; the
/// daemon's route to the view, `/api/v1/notifications/{id}/remote-view`,
/// then serves the live page to the person's credential (and to nothing
/// else), and the sign-in's stderr names that route. The registration route
/// itself takes only the person's `AhUiToken`, never a page's request.
#[test]
fn real_site_sign_in_view_opens_through_the_daemon() {
    let world = World::new("real_site_sign_in_view_opens_through_the_daemon");
    require_automation_host(&world);
    let site = console_site();
    let ah_home = write_console_suite(&world, &site);
    let daemon = ServedDaemon::start(&world, &ah_home);
    let token = daemon.gui_token(&world, &ah_home);
    let auth = format!("AhUiToken {token}");

    // The registration route: no credential, a page's Origin, the cookie
    // scheme or a made-up token are refused; the person's token registers.
    let register = |headers: &[(&str, &str)]| {
        daemon
            .call(
                reqwest::Method::POST,
                "/api/v1/browser-handoff-hosts",
                headers,
            )
            .0
    };
    let refused = [
        register(&[]),
        register(&[("Authorization", &auth), ("Origin", "http://127.0.0.1:1")]),
        register(&[("Authorization", "AhUiToken not-a-token")]),
        register(&[("Cookie", &format!("ah_ui_session={token}"))]),
    ];
    if refused.iter().any(|status| !(400..500).contains(status)) {
        world.fail(format!(
            "a registration without the person's token was taken: {refused:?}"
        ));
    }
    let (status, body) = daemon.call(
        reqwest::Method::POST,
        "/api/v1/browser-handoff-hosts",
        &[("Authorization", &auth)],
    );
    let registered: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if status != 200 || !registered["id"].is_string() {
        world.fail(format!(
            "the person's registration was refused: {status} {body}"
        ));
    }
    let (status, _) = daemon.call(
        reqwest::Method::DELETE,
        &format!(
            "/api/v1/browser-handoff-hosts/{}",
            registered["id"].as_str().unwrap()
        ),
        &[("Authorization", &auth)],
    );
    if status != 204 {
        world.fail(format!("the registration could not be removed: {status}"));
    }

    let person = {
        let person = world.person();
        let site_requests = site.requests.clone();
        let base = daemon.base.clone();
        let auth = auth.clone();
        thread::spawn(move || {
            let request = wait_for_request(&person, 1);
            let extras = &request.payload.extras;
            let page = |headers: &[(&str, &str)]| {
                runtime().block_on(async {
                    let mut call = reqwest::Client::new().get(format!(
                        "{base}/api/v1/notifications/{}/remote-view",
                        request.id
                    ));
                    for (name, value) in headers {
                        call = call.header(*name, *value);
                    }
                    let response = call.send().await.expect("proxied page");
                    (
                        response.status().as_u16(),
                        response.text().await.unwrap_or_default(),
                    )
                })
            };
            let (status, body) = page(&[("Authorization", &auth)]);
            let (anonymous, _) = page(&[]);
            person.log(format!(
                "proxied page: {status}; without the credential: {anonymous}; extras: {extras}"
            ));
            let opened = status == 200 && body.contains("ah-view-ticket") && anonymous == 401;
            let attested =
                extras.get("raised_by_host").is_some() && extras.get("raised_by_session").is_none();
            sign_in_through_the_view(&person, &request, &site_requests);
            (request, opened, attested, status)
        })
    };
    let output = real_sites(
        &world,
        &ah_home,
        "sign-in",
        &["sign-in", "--site", "console", "--timeout", "120", "--json"],
    );
    let (request, opened, attested, status) =
        person.join().unwrap_or_else(|_| world.fail("the person thread panicked"));
    if !attested || !opened {
        world.fail(format!(
            "the daemon did not serve the sign-in's view to the person (status {status}, attested {attested})"
        ));
    }
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    if !output.status.success() || answer["signed_in"] != true {
        world.fail(format!(
            "the sign-in did not succeed: {} {answer}",
            output.status
        ));
    }
    check_sign_in_announcement(&world, &output, &request);
    let route = format!(
        "  open it:     the inbox's Open (signed in), or {}/api/v1/notifications/{}/remote-view\n",
        daemon.base, request.id
    );
    if !String::from_utf8_lossy(&output.stderr).contains(&route) {
        world.fail("the sign-in did not name the daemon's route to its view");
    }
}
