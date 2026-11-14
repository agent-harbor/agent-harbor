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
//!
//! The Electron automation host must be built from this checkout
//! (`yarn workspace agent-harbor-gui run build:dev`). Without it the tests
//! fail with that instruction rather than skip.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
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
            }))
            .unwrap(),
        )
        .expect("metadata.json");
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.current_dir(repo_root())
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_DAEMON_DB_PATH", &self.database)
            .env("TMPDIR", self.tmp.path())
            .env_remove("AH_TENANT_ID")
            .env_remove("AH_SESSION_ID")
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
        let mut command = self.command();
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
        let output = self.run(
            label,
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
    fn open(view_url: &str) -> Self {
        let url = url::Url::parse(view_url).expect("view url");
        let host = url.host_str().expect("host").to_string();
        let port = url.port().expect("port");
        let stream = TcpStream::connect((host.as_str(), port)).expect("connect view");
        stream.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        use base64::Engine as _;
        let key = base64::engine::general_purpose::STANDARD.encode(rand_bytes::<16>());
        let mut stream_w = stream.try_clone().unwrap();
        write!(
            stream_w,
            "GET {}/ws HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: \
             Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: \
             http://{host}:{port}\r\n\r\n",
            url.path()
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
            assert!(Instant::now() < deadline, "no WebSocket handshake answer");
            socket.fill();
        };
        let head = String::from_utf8_lossy(&socket.buffer[..end]).to_string();
        assert!(
            head.starts_with("HTTP/1.1 101"),
            "handshake refused: {head}"
        );
        socket.buffer.drain(..end + 4);
        socket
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
    if payload["answerCalls"] != json!(["reportHandoffOutcome", "requestHumanAttention"])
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
