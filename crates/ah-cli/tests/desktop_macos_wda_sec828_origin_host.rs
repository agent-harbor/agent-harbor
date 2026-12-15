// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-828: the WebDriverAgentMac server that the pinned Appium Mac2 driver
//! builds and starts sends no CORS headers, and answers 403 to any request
//! that carries an `Origin` header, a cross-site/same-site `Sec-Fetch-Site`
//! header, or a `Host` other than
//! `127.0.0.1:<port>` / `localhost:<port>`.
//!
//! The test starts the dev shell's Nix-pinned `appium`, creates a real Mac2
//! session (which builds WebDriverAgentMac from the patched sources and starts
//! it on a free `appium:systemPort`), then talks raw HTTP/1.1 to that port.
//! Session creation succeeding is itself evidence that the driver's own
//! traffic (Host `127.0.0.1:<port>`, no Origin) still passes.
//!
//! The Linux-runnable source-level check of the same patch is
//! `tests/computer-use/smoke_mac2_wda_sec828_patch_applies_to_pinned_sources.sh`.
//!
//! # Preconditions
//!
//! It needs a GUI login session, the Accessibility grant for the process tree
//! that runs it, macOS Automation Mode without interactive authentication,
//! `xcodebuild` and the dev shell's `appium`. A missing one is reported as
//! `NOT RUN: precondition: ...` and FAILS the test: a skipped runtime check
//! must never read as a pass.
//!
//! Run with:
//! `cargo nextest run -p ah-cli --test desktop_macos_wda_sec828_origin_host --run-ignored only`

#![cfg(target_os = "macos")]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to stdout/stderr

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SYSTEM_STAT: &str = "/usr/bin/stat";
const SYSTEM_KILL: &str = "/bin/kill";

/// Cold DerivedData builds of WebDriverAgentMac were measured at ~90s (see
/// the `desktop_macos_current_user` nextest override); leave headroom.
const WDA_STARTUP_TIMEOUT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------
// Preconditions
// ---------------------------------------------------------------------------

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

fn not_run(reason: &str) -> ! {
    let message = format!("NOT RUN: precondition: {reason}");
    eprintln!("{message}");
    panic!("{message}");
}

/// Check every precondition, reporting the first missing one as NOT RUN.
fn require_preconditions() {
    use ah_process_output::ReliableOutput;

    let console_user = Command::new(SYSTEM_STAT)
        .args(["-f", "%Su", "/dev/console"])
        .reliable_output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default();
    let me = std::env::var("USER").unwrap_or_default();
    if console_user.is_empty() || console_user != me {
        not_run(&format!(
            "no GUI login session owned by this user (console user {console_user:?}, \
             this user {me:?}); log in at the console and re-run"
        ));
    }

    // SAFETY: AXIsProcessTrusted takes no arguments and only reads the
    // calling process's TCC state.
    if !unsafe { AXIsProcessTrusted() } {
        not_run(
            "the Accessibility permission is not granted to the application running \
             this test (System Settings > Privacy & Security > Accessibility)",
        );
    }

    let automation_mode = match Command::new("/usr/bin/automationmodetool").reliable_output() {
        Ok(out) => String::from_utf8_lossy(&out.stdout).to_string(),
        Err(err) => not_run(&format!("cannot run automationmodetool: {err}")),
    };
    if !automation_mode.contains("DOES NOT REQUIRE user authentication") {
        not_run(&format!(
            "macOS Automation Mode still requires interactive authentication; run \
             `sudo automationmodetool enable-automationmode-without-authentication` \
             (automationmodetool reported: {})",
            automation_mode.trim()
        ));
    }

    match Command::new("xcodebuild").arg("-version").reliable_output() {
        Ok(out) if out.status.success() => {}
        Ok(out) => not_run(&format!(
            "`xcodebuild -version` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(err) => not_run(&format!("cannot run xcodebuild: {err}")),
    }

    if which::which("appium").is_err() {
        not_run("`appium` is not on PATH; run inside the Nix dev shell");
    }
}

// ---------------------------------------------------------------------------
// Raw HTTP
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct RawResponse {
    status: u16,
    /// Header names lowercased.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RawResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn has_access_control_header(&self) -> bool {
        self.headers.iter().any(|(n, _)| n.starts_with("access-control-"))
    }

    fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

/// Send `request` verbatim and read one response, framed by Content-Length
/// (the WebDriverAgentMac server always sends one) or by connection close.
fn raw_http(port: u16, request: &[u8], timeout: Duration) -> std::io::Result<RawResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(request)?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("connection closed before a full header block: {buf:?}"),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status =
        status_line
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("bad status line {status_line:?}"),
                )
            })?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();

    let mut body = buf[header_end + 4..].to_vec();
    let content_length = headers
        .iter()
        .find(|(n, _)| n == "content-length")
        .and_then(|(_, v)| v.parse::<usize>().ok());
    match content_length {
        Some(len) => {
            while body.len() < len {
                let n = stream.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body.truncate(len);
        }
        None => {
            stream.read_to_end(&mut body)?;
        }
    }
    Ok(RawResponse {
        status,
        headers,
        body,
    })
}

/// After a refusal the server closes the connection: the next read is EOF.
fn connection_is_closed_after(port: u16, request: &[u8]) -> bool {
    let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    if stream.write_all(request).is_err() {
        return false;
    }
    let mut all = Vec::new();
    // read_to_end returns Ok only on EOF; a timeout means the server kept it open.
    stream.read_to_end(&mut all).is_ok()
}

fn json_request(method: &str, port: u16, path: &str, body: Option<&Value>) -> Vec<u8> {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn get_request(path: &str, extra_headers: &[(&str, String)]) -> Vec<u8> {
    request_with("GET", path, extra_headers)
}

/// A request with a JSON body and arbitrary extra headers, kept open
/// (no `Connection: close`) so pipelining and server-side closes are visible.
fn json_request_with_headers(
    method: &str,
    path: &str,
    body: &Value,
    extra_headers: &[(&str, String)],
) -> Vec<u8> {
    let body = body.to_string();
    let mut request = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in extra_headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str(&format!(
        "Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    request.into_bytes()
}

/// Write `request` in one write and read until the server closes the
/// connection. Errors (including a read timeout) if it never closes.
fn read_until_close(port: u16, request: &[u8], timeout: Duration) -> std::io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.write_all(request)?;
    let mut all = Vec::new();
    stream.read_to_end(&mut all)?;
    Ok(all)
}

/// Status codes of every complete response in `buf`, framed by Content-Length.
fn response_statuses(mut buf: &[u8]) -> Vec<u16> {
    let mut statuses = Vec::new();
    while let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        statuses.push(status);
        let len = lines
            .filter_map(|l| l.split_once(':'))
            .find(|(n, _)| n.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let next = (end + 4 + len).min(buf.len());
        buf = &buf[next..];
    }
    statuses
}

/// A body-less request with an arbitrary method and headers, written verbatim
/// (repeated names are sent repeatedly).
fn request_with(method: &str, path: &str, headers: &[(&str, String)]) -> Vec<u8> {
    let mut request = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.into_bytes()
}

/// The primary non-loopback IPv4 address of this host, if it has one. The UDP
/// `connect` only selects a route; it sends nothing (192.0.2.1 is TEST-NET-1).
fn non_loopback_ipv4() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("192.0.2.1", 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

fn assert_listener_is_ipv4_loopback_only(port: u16) {
    use ah_process_output::ReliableOutput;

    let lsof = Command::new("/usr/sbin/lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fn"])
        .reliable_output()
        .expect("run lsof");
    // One socket can appear under several descriptors; compare distinct names.
    let mut names: Vec<String> = String::from_utf8_lossy(&lsof.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix('n'))
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    assert_eq!(
        names,
        vec![format!("127.0.0.1:{port}")],
        "the WebDriverAgentMac listener must be bound to 127.0.0.1 only; lsof: {}",
        String::from_utf8_lossy(&lsof.stdout)
    );

    let connect_timeout = Duration::from_secs(3);
    let v6 = std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port));
    assert!(
        TcpStream::connect_timeout(&v6, connect_timeout).is_err(),
        "[::1]:{port} must not accept connections"
    );
    if let Some(ip) = non_loopback_ipv4() {
        let addr = std::net::SocketAddr::new(ip, port);
        assert!(
            TcpStream::connect_timeout(&addr, connect_timeout).is_err(),
            "{addr} must not accept connections"
        );
    }
}

fn free_loopback_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("reserve a free loopback port")
}

// ---------------------------------------------------------------------------
// Appium server and Mac2 session
// ---------------------------------------------------------------------------

struct AppiumServer {
    child: Child,
    port: u16,
    log_path: PathBuf,
    session_id: Option<String>,
    _home: tempfile::TempDir,
}

impl AppiumServer {
    fn start(log_dir: &Path) -> Self {
        let home = tempfile::TempDir::new().expect("tempdir");
        let port = free_loopback_port();
        let log_path = log_dir.join(format!("appium-{}.log", std::process::id()));
        let log = fs::File::create(&log_path).expect("create appium log");
        let child = Command::new("appium")
            .args(["--address", "127.0.0.1", "--port", &port.to_string()])
            .env("XDG_CACHE_HOME", home.path())
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("clone log handle"))
            .stderr(log)
            .spawn()
            .expect("spawn appium");
        let server = Self {
            child,
            port,
            log_path,
            session_id: None,
            _home: home,
        };

        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let ready = raw_http(
                port,
                &json_request("GET", port, "/status", None),
                Duration::from_secs(5),
            )
            .map(|r| r.status == 200)
            .unwrap_or(false);
            if ready {
                return server;
            }
            assert!(
                Instant::now() < deadline,
                "appium did not answer /status within 60s; log={}",
                server.log_path.display()
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Create a Mac2 session whose WebDriverAgentMac listens on `wda_port`.
    fn create_mac2_session(&mut self, wda_port: u16) {
        let caps = json!({
            "capabilities": {
                "alwaysMatch": {
                    "platformName": "mac",
                    "appium:automationName": "Mac2",
                    "appium:systemPort": wda_port,
                    "appium:serverStartupTimeout": WDA_STARTUP_TIMEOUT.as_millis() as u64,
                    "appium:noReset": true,
                    "appium:skipAppKill": true
                }
            }
        });
        let response = raw_http(
            self.port,
            &json_request("POST", self.port, "/session", Some(&caps)),
            WDA_STARTUP_TIMEOUT + Duration::from_secs(60),
        )
        .unwrap_or_else(|err| {
            panic!(
                "create Mac2 session: {err}; log={}",
                self.log_path.display()
            )
        });
        assert_eq!(
            response.status,
            200,
            "Mac2 session creation failed (this includes the driver's own requests to \
             WebDriverAgentMac being refused): {}; log={}",
            response.body_text(),
            self.log_path.display()
        );
        let body: Value = serde_json::from_slice(&response.body).expect("session JSON");
        self.session_id = body["value"]["sessionId"].as_str().map(str::to_string);
        assert!(self.session_id.is_some(), "no sessionId in {body}");
    }
}

impl Drop for AppiumServer {
    fn drop(&mut self) {
        if let Some(id) = self.session_id.take() {
            let _ = raw_http(
                self.port,
                &json_request("DELETE", self.port, &format!("/session/{id}"), None),
                Duration::from_secs(60),
            );
        }
        // SIGTERM first so the Mac2 driver can stop its xcodebuild child.
        let _ = Command::new(SYSTEM_KILL).args(["-TERM", &self.child.id().to_string()]).status();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS runtime check: needs a GUI login, Accessibility, Automation Mode, Xcode and the dev-shell appium"]
fn e2e_macos_wda_sec828_refuses_origin_and_foreign_host() {
    require_preconditions();

    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/desktop-macos-wda-sec828");
    fs::create_dir_all(&log_dir).expect("create log dir");

    let mut appium = AppiumServer::start(&log_dir);
    let wda_port = free_loopback_port();
    appium.create_mac2_session(wda_port);
    let log = appium.log_path.display().to_string();
    let timeout = Duration::from_secs(30);
    let loopback_host = format!("127.0.0.1:{wda_port}");

    // Control: a same-host request addressed by the loopback address is served.
    let ok = raw_http(
        wda_port,
        &get_request(
            "/status",
            &[
                ("Host", loopback_host.clone()),
                ("Connection", "close".into()),
            ],
        ),
        timeout,
    )
    .expect("GET /status with a loopback Host");
    assert_eq!(
        ok.status, 200,
        "GET /status, Host {loopback_host}: {ok:?}; log={log}"
    );
    assert!(
        !ok.has_access_control_header(),
        "WebDriverAgentMac must send no Access-Control-* header: {:?}",
        ok.headers
    );

    let ok_localhost = raw_http(
        wda_port,
        &get_request(
            "/status",
            &[
                ("Host", format!("LocalHost:{wda_port}")),
                ("Connection", "close".into()),
            ],
        ),
        timeout,
    )
    .expect("GET /status with Host localhost");
    assert_eq!(
        ok_localhost.status, 200,
        "Host localhost (any case) is served: {ok_localhost:?}"
    );

    // An Origin header is refused, even with a loopback Host.
    let with_origin = get_request(
        "/status",
        &[
            ("Host", loopback_host.clone()),
            ("Origin", "https://example.com".into()),
        ],
    );
    let refused = raw_http(wda_port, &with_origin, timeout).expect("GET /status with Origin");
    assert_eq!(
        refused.status, 403,
        "Origin must be refused: {refused:?}; log={log}"
    );
    assert!(
        refused.header("access-control-allow-origin").is_none()
            && !refused.has_access_control_header(),
        "a refusal must not carry CORS headers: {:?}",
        refused.headers
    );
    assert!(
        refused.body_text().contains("Forbidden"),
        "refusal body: {}",
        refused.body_text()
    );
    assert!(
        connection_is_closed_after(wda_port, &with_origin),
        "the server must close the connection after refusing a request with Origin"
    );

    // A Host naming another host on the right port is refused.
    let foreign = raw_http(
        wda_port,
        &get_request(
            "/status",
            &[("Host", format!("attacker.example:{wda_port}"))],
        ),
        timeout,
    )
    .expect("GET /status with a foreign Host");
    assert_eq!(
        foreign.status, 403,
        "foreign Host must be refused: {foreign:?}"
    );
    assert!(
        !foreign.has_access_control_header(),
        "{:?}",
        foreign.headers
    );

    // The loopback address on another port is refused.
    let other_port = wda_port.wrapping_add(1).max(1);
    let wrong_port = raw_http(
        wda_port,
        &get_request("/status", &[("Host", format!("127.0.0.1:{other_port}"))]),
        timeout,
    )
    .expect("GET /status with the wrong Host port");
    assert_eq!(
        wrong_port.status, 403,
        "wrong Host port must be refused: {wrong_port:?}"
    );

    // No Host header at all is refused.
    let no_host = raw_http(wda_port, &get_request("/status", &[]), timeout)
        .expect("GET /status without Host");
    assert_eq!(
        no_host.status, 403,
        "missing Host must be refused: {no_host:?}"
    );

    // Each of these gets exactly the given status, no CORS headers, and the
    // connection closed (a header-level rejection).
    let cases: Vec<(&str, u16, Vec<u8>)> = vec![
        (
            "a repeated Host header (RFC 7230 5.4)",
            400,
            request_with(
                "GET",
                "/status",
                &[
                    ("Host", loopback_host.clone()),
                    ("Host", loopback_host.clone()),
                ],
            ),
        ),
        (
            "Origin: null",
            403,
            request_with(
                "GET",
                "/status",
                &[("Host", loopback_host.clone()), ("Origin", "null".into())],
            ),
        ),
        (
            "an OPTIONS preflight",
            403,
            request_with(
                "OPTIONS",
                "/session",
                &[
                    ("Host", loopback_host.clone()),
                    ("Origin", "https://example.com".into()),
                    ("Access-Control-Request-Method", "POST".into()),
                    ("Access-Control-Request-Headers", "content-type".into()),
                ],
            ),
        ),
        (
            "Host localhost. (trailing dot)",
            403,
            request_with(
                "GET",
                "/status",
                &[("Host", format!("localhost.:{wda_port}"))],
            ),
        ),
        (
            "Host [::1]",
            403,
            request_with("GET", "/status", &[("Host", format!("[::1]:{wda_port}"))]),
        ),
    ];
    for (label, expected, request) in &cases {
        let r = raw_http(wda_port, request, timeout)
            .unwrap_or_else(|err| panic!("{label}: {err}; log={log}"));
        assert_eq!(r.status, *expected, "{label}: {r:?}; log={log}");
        assert!(
            !r.has_access_control_header(),
            "{label}: no Access-Control-* header expected: {:?}",
            r.headers
        );
        assert!(
            connection_is_closed_after(wda_port, request),
            "{label}: the server must close the connection after rejecting it"
        );
    }

    // The listener is bound to 127.0.0.1 only: lsof lists exactly one
    // listening address for the port, and neither ::1 nor a non-loopback
    // address of this host accepts a connection on it.
    assert_listener_is_ipv4_loopback_only(wda_port);

    // Sec-Fetch-Site cross-site / same-site is refused; `none` (what a browser
    // sends for a user-typed navigation) and absence are not.
    for site in ["cross-site", "same-site", "Cross-Site"] {
        let r = raw_http(
            wda_port,
            &get_request(
                "/status",
                &[
                    ("Host", loopback_host.clone()),
                    ("Sec-Fetch-Site", site.to_string()),
                ],
            ),
            timeout,
        )
        .expect("GET /status with Sec-Fetch-Site");
        assert_eq!(
            r.status, 403,
            "Sec-Fetch-Site {site} must be refused: {r:?}"
        );
        assert!(!r.has_access_control_header(), "{:?}", r.headers);
    }
    let fetch_none = raw_http(
        wda_port,
        &get_request(
            "/status",
            &[
                ("Host", loopback_host.clone()),
                ("Sec-Fetch-Site", "none".into()),
                ("Connection", "close".into()),
            ],
        ),
        timeout,
    )
    .expect("GET /status with Sec-Fetch-Site none");
    assert_eq!(
        fetch_none.status, 200,
        "Sec-Fetch-Site none is served: {fetch_none:?}"
    );

    // A refused request's route does not run. The WDA session id comes from
    // a served /status; the setting is read, a refused POST tries to flip it,
    // and a served read shows it unchanged. A served POST then flips it (so
    // the refused one would have been observable) and a second one restores it.
    let wda_session = serde_json::from_slice::<Value>(&ok.body).expect("status JSON")["sessionId"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| {
            panic!(
                "WebDriverAgentMac /status names no session: {}",
                ok.body_text()
            )
        });
    let settings_path = format!("/session/{wda_session}/appium/settings");
    let read_setting = || -> bool {
        let r = raw_http(
            wda_port,
            &get_request(
                &settings_path,
                &[
                    ("Host", loopback_host.clone()),
                    ("Connection", "close".into()),
                ],
            ),
            timeout,
        )
        .expect("GET settings");
        assert_eq!(r.status, 200, "GET settings: {r:?}; log={log}");
        serde_json::from_slice::<Value>(&r.body).expect("settings JSON")["value"]["boundElementsByIndex"]
            .as_bool()
            .unwrap_or_else(|| panic!("no boundElementsByIndex setting: {}", r.body_text()))
    };
    let set_setting = |value: bool, extra: &[(&str, String)]| -> RawResponse {
        let mut headers = vec![("Host", loopback_host.clone())];
        headers.extend(extra.iter().cloned());
        headers.push(("Connection", "close".into()));
        raw_http(
            wda_port,
            &json_request_with_headers(
                "POST",
                &settings_path,
                &json!({ "settings": { "boundElementsByIndex": value } }),
                &headers,
            ),
            timeout,
        )
        .expect("POST settings")
    };
    let original = read_setting();

    let refused_set = set_setting(!original, &[("Origin", "https://example.com".into())]);
    assert_eq!(
        refused_set.status, 403,
        "POST settings with Origin: {refused_set:?}"
    );
    assert_eq!(
        read_setting(),
        original,
        "a refused POST must not change the setting"
    );

    let refused_set = set_setting(!original, &[("Sec-Fetch-Site", "cross-site".into())]);
    assert_eq!(
        refused_set.status, 403,
        "POST settings with Sec-Fetch-Site: {refused_set:?}"
    );
    assert_eq!(
        read_setting(),
        original,
        "a refused POST must not change the setting"
    );

    let served_set = set_setting(!original, &[]);
    assert_eq!(
        served_set.status, 200,
        "control POST settings: {served_set:?}; log={log}"
    );
    assert_eq!(
        read_setting(),
        !original,
        "control: a served POST changes the setting"
    );
    assert_eq!(
        set_setting(original, &[]).status,
        200,
        "restore the setting"
    );
    assert_eq!(read_setting(), original, "setting restored");

    // Pipelining: a refused request followed by a valid one in the same write
    // on a keep-alive connection yields exactly one 403 and then EOF, and the
    // refused request's route still does not run.
    let mut pipelined = json_request_with_headers(
        "POST",
        &settings_path,
        &json!({ "settings": { "boundElementsByIndex": !original } }),
        &[
            ("Host", loopback_host.clone()),
            ("Origin", "https://example.com".into()),
        ],
    );
    pipelined.extend_from_slice(&get_request("/status", &[("Host", loopback_host.clone())]));
    let raw = read_until_close(wda_port, &pipelined, timeout)
        .expect("the server must close the connection after the 403");
    assert_eq!(
        response_statuses(&raw),
        vec![403],
        "pipelined refused+valid must yield exactly one 403 then EOF: {}",
        String::from_utf8_lossy(&raw)
    );
    assert_eq!(
        read_setting(),
        original,
        "the pipelined refused POST must not change the setting"
    );

    // The session the driver created is still usable after the refusals: the
    // driver's own proxied traffic is unaffected.
    let session_id = appium.session_id.clone().expect("session id");
    let source = raw_http(
        appium.port,
        &json_request(
            "GET",
            appium.port,
            &format!("/session/{session_id}/source"),
            None,
        ),
        Duration::from_secs(120),
    )
    .expect("GET page source through Appium");
    assert_eq!(
        source.status,
        200,
        "Appium -> WebDriverAgentMac proxying must keep working: {}; log={log}",
        source.body_text()
    );
}
