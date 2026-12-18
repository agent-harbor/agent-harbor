// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a desktop session's Appium server is launched so that only Agent
//! Harbor can drive it (`specs/Computer-Use/Computer-Use.md` § "Appium
//! Topology", issue SEC-498).
//!
//! An Appium server is an unauthenticated WebDriver endpoint: whoever can send
//! it `POST /session` drives every application in the login session it runs in,
//! Terminal included. On macOS that server runs in the operator's own login
//! session, so the endpoint has to be closed to everybody else. Three measures
//! do that, and this module is where each one lives:
//!
//! * **A per-server secret base path.** Appium serves its WebDriver routes only
//!   under `--base-path`; any other path answers 404 (measured against the
//!   store's Appium 3.3.0: `/status` and `POST /session` 404 without the path,
//!   200 with it; only a static `/welcome` page answers). [`new_base_path`] is
//!   256 random bits, and the endpoint a session records is the origin *plus*
//!   that path ([`endpoint_with_base_path`]). The path never travels in argv
//!   (other users read argv with `ps`): it reaches Appium in a `0600` config
//!   file ([`write_server_config`]) inside a directory only the operator can
//!   enter ([`ensure_private_dir`]).
//! * **A reserved port range** ([`RESERVED_APPIUM_PORTS`]) instead of an
//!   arbitrary ephemeral port, so the macOS sandbox can deny the whole range to
//!   sandboxed agents ([`sandbox_denied_loopback_ports`]) even when they are
//!   allowed the network; an agent in the operator's own uid could otherwise
//!   read the secret from the registry and use it.
//! * **A host-death guard** ([`spawn_guarded`]). The server is detached so
//!   another `ah` process can restart it, which also meant it outlived a
//!   lifecycle host that died without running its teardown (SIGKILL, a crash):
//!   nothing ever stopped it. The launcher now leaves a watcher beside it that
//!   stops the server once the host process is gone.

use std::ops::RangeInclusive;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail};

/// Loopback ports a session's Appium server may listen on. Sixteen is more
/// than the number of concurrent current-user sessions a host can have (macOS
/// admits one GUI login per user), and few enough that the sandbox profile
/// lists each port as its own rule (SBPL has no port ranges).
pub const RESERVED_APPIUM_PORTS: RangeInclusive<u16> = 47230..=47245;

/// The port WebDriverAgentMac, which the Mac2 driver starts, listens on unless
/// a session asks for another one (`appium:systemPort`, default 10100). It is
/// as unauthenticated as Appium, so the sandbox denies it too.
pub const MAC2_DEFAULT_SYSTEM_PORT: u16 = 10100;

/// Loopback TCP ports a sandboxed agent must not reach even when it is allowed
/// the network: every port an Appium server of a desktop session can listen
/// on, and the Mac2 driver's WebDriverAgent port.
pub fn sandbox_denied_loopback_ports() -> Vec<u16> {
    let mut ports: Vec<u16> = RESERVED_APPIUM_PORTS.collect();
    ports.push(MAC2_DEFAULT_SYSTEM_PORT);
    ports
}

/// The first port of [`RESERVED_APPIUM_PORTS`] nothing listens on, as an
/// `http://127.0.0.1:<port>` endpoint with no path yet.
///
/// The probe binds and releases the port, so a race with another process
/// binding it in between remains; [`super::macos_appium::start_server`] then
/// fails on the busy port rather than serving somewhere unexpected.
pub fn allocate_reserved_endpoint() -> Result<String> {
    for port in RESERVED_APPIUM_PORTS {
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return Ok(format!("http://127.0.0.1:{port}"));
        }
    }
    bail!(
        "every port Agent Harbor reserves for desktop-session Appium servers ({}-{}) is in use; \
         stop a desktop session (`ah desktop session kill`) and try again",
        RESERVED_APPIUM_PORTS.start(),
        RESERVED_APPIUM_PORTS.end()
    )
}

/// A fresh secret base path: `/ah-` and 64 hex digits (256 bits from the OS
/// random source).
pub fn new_base_path() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("/ah-{hex}")
}

/// An endpoint split into what Appium is configured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
    /// The base path, `None` when the endpoint names none (an endpoint that
    /// still has to be given a secret).
    pub base_path: Option<String>,
}

/// Split `endpoint` into host, port and base path.
pub fn parse_endpoint(endpoint: &str) -> Result<ServerAddress> {
    let url =
        url::Url::parse(endpoint).with_context(|| format!("parse Appium endpoint {endpoint}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("Appium endpoint is missing a host: {endpoint}"))?
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("Appium endpoint is missing a port: {endpoint}"))?;
    let path = url.path().trim_end_matches('/');
    Ok(ServerAddress {
        host,
        port,
        base_path: (!path.is_empty()).then(|| path.to_string()),
    })
}

/// `origin` with `base_path` appended: the endpoint a client must use.
pub fn endpoint_with_base_path(address: &ServerAddress, base_path: &str) -> String {
    format!("http://{}:{}{}", address.host, address.port, base_path)
}

/// `endpoint` without its path, for messages: the base path is the
/// credential, and a message may be shown, logged or pasted.
pub fn redacted_endpoint(endpoint: &str) -> String {
    match parse_endpoint(endpoint) {
        Ok(address) => format!(
            "http://{}:{}{}",
            address.host,
            address.port,
            if address.base_path.is_some() {
                "/<secret>"
            } else {
                ""
            }
        ),
        Err(_) => "<unparseable endpoint>".to_string(),
    }
}

/// Create `dir` (`0700`; its parent must exist), or verify an existing one:
/// a real directory (`lstat`) owned by this user with no group or other
/// access. Anything else is refused, never used
/// ([`ah_domain_types::private_dir::ensure_private_dir`]).
#[cfg(unix)]
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    ah_domain_types::private_dir::ensure_private_dir(dir)
        .with_context(|| format!("private directory {}", dir.display()))
}

/// Create `path` exclusively, `0600`, never through a link, holding
/// `contents` ([`ah_domain_types::private_dir::write_new_private_file`]).
#[cfg(unix)]
pub fn write_new_private_file(path: &Path, contents: &[u8]) -> Result<()> {
    ah_domain_types::private_dir::write_new_private_file(path, contents)
        .with_context(|| format!("create {}", path.display()))
}

/// Write the Appium config file that carries the server's address and secret
/// base path, replacing an earlier one of the same session.
///
/// `dir` must be private ([`ensure_private_dir`]); the earlier file is removed
/// first and the new one created exclusively, so nothing that was in its place
/// is ever written through.
#[cfg(unix)]
pub fn write_server_config(
    dir: &Path,
    address: &ServerAddress,
    base_path: &str,
) -> Result<std::path::PathBuf> {
    ensure_private_dir(dir)?;
    let path = dir.join("appium-server.json");
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("remove {}", path.display()));
        }
    }
    let config = serde_json::json!({
        "server": {
            "address": address.host,
            "port": address.port,
            "base-path": base_path,
            "log-level": "info",
        }
    });
    write_new_private_file(&path, &serde_json::to_vec_pretty(&config)?)?;
    Ok(path)
}

/// Open the server's log for appending, creating it `0600` (Appium writes its
/// base path into it).
#[cfg(unix)]
pub fn open_private_log(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open Appium log {}", path.display()))?;
    // An existing log from before this rule may be wider; narrow it.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restrict Appium log {}", path.display()))?;
    Ok(file)
}

/// The launcher script: run Appium in the background with the config file,
/// leave a watcher that stops it once the host process is gone, and print
/// Appium's pid.
///
/// `$0` the Appium executable, `$1` the config file, `$2` the log, `$3` the pid
/// of the process whose life bounds the server. The watcher compares the host's
/// start time (`ps -o lstart=`) on every tick, so a pid reused by an unrelated
/// process does not keep the server alive. If the host is already gone when
/// the watcher starts, the server is stopped at once. The watcher ends with
/// the server: it never signals a pid after Appium itself has exited.
const GUARDED_LAUNCHER: &str = r#""$0" server --config "$1" </dev/null >>"$2" 2>&1 &
apid=$!
(
  start=$(ps -o lstart= -p "$3" 2>/dev/null)
  while kill -0 "$apid" 2>/dev/null; do
    if [ -z "$start" ] || [ "$(ps -o lstart= -p "$3" 2>/dev/null)" != "$start" ]; then
      kill "$apid" 2>/dev/null
      exit 0
    fi
    sleep 1
  done
) </dev/null >/dev/null 2>&1 &
printf %s "$apid""#;

/// Start `appium` detached, configured by `config`, logging to `log`, and
/// bounded by the life of process `host_pid`; return Appium's pid.
///
/// Detached through a launcher shell that exits at once, so the server and its
/// watcher are reparented away from the caller (the reason is on
/// `super::macos_appium::start_server`). The launcher leads its own process
/// group, so a Ctrl-C in the shell that created the session does not reach
/// them.
#[cfg(unix)]
pub fn spawn_guarded(appium: &Path, config: &Path, log: &Path, host_pid: u32) -> Result<u32> {
    use ah_process_output::ReliableOutput;
    use std::os::unix::process::CommandExt;

    if host_pid <= 1 {
        bail!("refusing to bound an Appium server by pid {host_pid}");
    }
    // Create (or narrow) the log before the shell appends to it.
    drop(open_private_log(log)?);

    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(GUARDED_LAUNCHER)
        .arg(appium)
        .arg(config)
        .arg(log)
        .arg(host_pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.process_group(0);

    let launcher = command
        .reliable_output()
        .with_context(|| format!("spawn Appium server from {}", appium.display()))?;
    if !launcher.status.success() {
        bail!(
            "the Appium launcher shell exited with {}: {}",
            launcher.status,
            String::from_utf8_lossy(&launcher.stderr).trim()
        );
    }
    String::from_utf8_lossy(&launcher.stdout).trim().parse().with_context(|| {
        format!(
            "the Appium launcher shell did not report a pid (stdout {:?}, stderr {:?})",
            String::from_utf8_lossy(&launcher.stdout),
            String::from_utf8_lossy(&launcher.stderr)
        )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    fn alive(pid: u32) -> bool {
        // A zombie still answers signal 0; the processes here are reparented
        // away from the test, so they are reaped by init, not left as ours.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    fn wait_gone(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        !alive(pid)
    }

    /// A detached `sleep` standing in for the lifecycle host: its life bounds
    /// the server. Reparented away (the shell backgrounds it and exits), so
    /// killing it does not leave a zombie of ours answering signal 0.
    fn detached_sleep(seconds: u32) -> u32 {
        use ah_process_output::ReliableOutput;
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!(
                "sleep {seconds} </dev/null >/dev/null 2>&1 & echo $!"
            ))
            .reliable_output()
            .expect("spawn a detached sleep");
        String::from_utf8_lossy(&out.stdout).trim().parse().expect("its pid")
    }

    /// A stand-in Appium: records the config path it was given and runs until
    /// signalled, like the server.
    fn fake_appium(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("fake-appium");
        std::fs::write(
            &path,
            "#!/bin/sh\n# $1=server $2=--config $3=<file>\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/argv\"\nexec sleep 300\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn kill_quietly(pid: u32) {
        if pid > 1 {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
    }

    /// SEC-498: a server whose lifecycle host dies without running its teardown
    /// (SIGKILL) must not keep serving the operator's login session. At the
    /// base the server was detached with nothing watching the host, and lived
    /// on indefinitely.
    #[test]
    fn the_server_stops_when_its_host_dies_without_teardown() {
        let dir = tempfile::tempdir().unwrap();
        let appium = fake_appium(dir.path());
        let private = dir.path().join("private");
        ensure_private_dir(&private).unwrap();
        let address = ServerAddress {
            host: "127.0.0.1".into(),
            port: *RESERVED_APPIUM_PORTS.start(),
            base_path: None,
        };
        let config = write_server_config(&private, &address, &new_base_path()).unwrap();
        let host = detached_sleep(300);
        let server = spawn_guarded(&appium, &config, &private.join("appium.log"), host).unwrap();

        // Control: while the host lives, the server keeps running.
        std::thread::sleep(Duration::from_millis(2500));
        let up_with_host = alive(server);

        kill_quietly(host);
        let stopped = wait_gone(server, Duration::from_secs(10));
        kill_quietly(server);

        assert!(
            up_with_host,
            "the guard stopped the server while its host was alive"
        );
        assert!(
            stopped,
            "the Appium server outlived its SIGKILLed lifecycle host"
        );
    }

    /// The secret base path reaches Appium only through the config file: argv
    /// (readable by other users with `ps`) names the file, never the path.
    #[test]
    fn the_base_path_travels_in_a_private_file_not_in_argv() {
        let dir = tempfile::tempdir().unwrap();
        let appium = fake_appium(dir.path());
        let private = dir.path().join("private");
        ensure_private_dir(&private).unwrap();
        let base = new_base_path();
        let address = ServerAddress {
            host: "127.0.0.1".into(),
            port: 47231,
            base_path: None,
        };
        let config = write_server_config(&private, &address, &base).unwrap();
        let host = detached_sleep(60);
        let server = spawn_guarded(&appium, &config, &private.join("appium.log"), host).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.path().join("argv").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap_or_default();
        kill_quietly(server);
        kill_quietly(host);

        assert!(argv.contains("--config"), "argv: {argv}");
        assert!(
            !argv.contains(&base),
            "the secret base path is in argv: {argv}"
        );
        let meta = std::fs::symlink_metadata(&config).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let parsed: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(parsed["server"]["base-path"], base.as_str());
        assert_eq!(parsed["server"]["port"], 47231);
        let log = std::fs::symlink_metadata(private.join("appium.log")).unwrap();
        assert_eq!(
            log.permissions().mode() & 0o777,
            0o600,
            "the log carries the path"
        );
    }

    /// `GET path` over plain HTTP/1.0 to 127.0.0.1:`port`, returning the
    /// status code (0 when nothing answers).
    fn http_status(port: u16, method: &str, path: &str) -> u16 {
        use std::io::Read;
        let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
            return 0;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let body = if method == "POST" { "{}" } else { "" };
        let request = format!(
            "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        if stream.write_all(request.as_bytes()).is_err() {
            return 0;
        }
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        response
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    /// SEC-498 against the real server: Appium launched the way a session launches
    /// it answers WebDriver only under the secret base path. Without the path,
    /// `/status` and `POST /session` are 404 — at the base the same server
    /// answered both on the bare origin, to any local process.
    ///
    /// Needs a real Appium: run with `AH_TEST_APPIUM_BIN=<appium> cargo test
    /// ... -- --ignored a_real_appium` (the flake's `appium` package works; no
    /// platform driver is needed for these routes).
    #[test]
    #[ignore = "needs a real Appium binary in AH_TEST_APPIUM_BIN"]
    fn a_real_appium_answers_only_under_its_secret_base_path() {
        let appium = std::path::PathBuf::from(
            std::env::var_os("AH_TEST_APPIUM_BIN").expect("AH_TEST_APPIUM_BIN names an Appium"),
        );
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        let endpoint = allocate_reserved_endpoint().unwrap();
        let address = parse_endpoint(&endpoint).unwrap();
        let base = new_base_path();
        let config = write_server_config(&private, &address, &base).unwrap();
        let host = detached_sleep(300);
        let server = spawn_guarded(&appium, &config, &private.join("appium.log"), host).unwrap();

        let deadline = Instant::now() + Duration::from_secs(90);
        let mut with_secret = 0;
        while Instant::now() < deadline {
            with_secret = http_status(address.port, "GET", &format!("{base}/status"));
            if with_secret == 200 {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let bare_status = http_status(address.port, "GET", "/status");
        let bare_session = http_status(address.port, "POST", "/session");
        let wrong_secret = http_status(address.port, "GET", &format!("{}/status", new_base_path()));
        kill_quietly(host);
        let stopped = wait_gone(server, Duration::from_secs(15));
        kill_quietly(server);

        // The refusals first: with no base path configured (the base's
        // launch), the bare origin answers and these are what fail.
        assert_eq!(bare_status, 404, "GET /status answered without the secret");
        assert_eq!(
            bare_session, 404,
            "POST /session answered without the secret"
        );
        assert_eq!(wrong_secret, 404, "a different secret was accepted");
        assert_eq!(
            with_secret, 200,
            "control: the server answers under its base path"
        );
        assert!(stopped, "the real Appium outlived its host");
    }

    #[test]
    fn base_paths_are_long_random_and_distinct() {
        let a = new_base_path();
        let b = new_base_path();
        assert_ne!(a, b);
        assert!(a.starts_with("/ah-") && a.len() == 4 + 64, "{a}");
        assert!(a[4..].bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn endpoints_round_trip_and_redact_the_secret() {
        let origin = parse_endpoint("http://127.0.0.1:47230").unwrap();
        assert_eq!(origin.base_path, None);
        let with = endpoint_with_base_path(&origin, "/ah-abc");
        assert_eq!(with, "http://127.0.0.1:47230/ah-abc");
        let parsed = parse_endpoint(&with).unwrap();
        assert_eq!(parsed.base_path.as_deref(), Some("/ah-abc"));
        assert_eq!(parsed.port, 47230);
        let shown = redacted_endpoint(&with);
        assert!(!shown.contains("abc"), "{shown}");
        assert_eq!(
            redacted_endpoint("http://127.0.0.1:47230"),
            "http://127.0.0.1:47230"
        );
    }

    /// The allocator hands out only reserved ports, which is what lets the
    /// sandbox deny them all; the denied list covers the range and the Mac2
    /// WebDriverAgent port.
    #[test]
    fn servers_listen_only_on_ports_the_sandbox_denies() {
        let endpoint = allocate_reserved_endpoint().unwrap();
        let port = parse_endpoint(&endpoint).unwrap().port;
        assert!(RESERVED_APPIUM_PORTS.contains(&port), "{endpoint}");
        let denied = sandbox_denied_loopback_ports();
        assert!(denied.contains(&port));
        assert!(RESERVED_APPIUM_PORTS.clone().all(|p| denied.contains(&p)));
        assert!(denied.contains(&MAC2_DEFAULT_SYSTEM_PORT));
    }
}
