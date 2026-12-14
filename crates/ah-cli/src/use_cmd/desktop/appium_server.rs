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
//! * **WebDriverAgent on a random reserved port** ([`RESERVED_WDA_PORTS`],
//!   SEC-764). WebDriverAgentMac, which the Mac2 driver starts, has no secret
//!   at all and listens on 10100 unless told otherwise. Each server is given a
//!   random free port of its own reserved range ([`allocate_wda_port`]), set as
//!   the `appium:systemPort` default capability in its config file, and the
//!   sandbox denies that range too.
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

/// Loopback ports WebDriverAgentMac may listen on (SEC-764). WebDriverAgent
/// authenticates no caller, so each desktop session's Appium server is given
/// one of these at random ([`allocate_wda_port`]) as its `appium:systemPort`
/// instead of the fixed default. Sixteen, one per concurrent session like
/// [`RESERVED_APPIUM_PORTS`], because the sandbox profile needs one rule per
/// port (SBPL has no port ranges).
pub const RESERVED_WDA_PORTS: RangeInclusive<u16> = 47250..=47265;

/// The port WebDriverAgentMac, which the Mac2 driver starts, listens on unless
/// a session asks for another one (`appium:systemPort`, default 10100). Agent
/// Harbor always asks for a port of [`RESERVED_WDA_PORTS`]; the sandbox denies
/// this one as well, in case a session reaches the driver without that
/// capability (a server started by an older build, an external endpoint).
pub const MAC2_DEFAULT_SYSTEM_PORT: u16 = 10100;

/// Loopback TCP ports a sandboxed agent must not reach even when it is allowed
/// the network: every port an Appium server of a desktop session can listen
/// on, every port its WebDriverAgentMac can be given, and WebDriverAgent's
/// default port.
pub fn sandbox_denied_loopback_ports() -> Vec<u16> {
    let mut ports: Vec<u16> = RESERVED_APPIUM_PORTS.collect();
    ports.extend(RESERVED_WDA_PORTS);
    ports.push(MAC2_DEFAULT_SYSTEM_PORT);
    ports
}

/// Does nothing listen on loopback `port`? Probed by binding a fresh socket to
/// it, without `SO_REUSEADDR` and without listening, on 127.0.0.1, on 0.0.0.0
/// and on [::1]. On macOS `SO_REUSEADDR` lets a 127.0.0.1 bind succeed beside
/// a listener on the wildcard or on IPv6, so a single reusing probe would call
/// such a port free; never listening keeps the wildcard probe from reaching
/// the firewall. A host without IPv6 is judged by the IPv4 probes.
fn loopback_port_is_free(port: u16) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let bindable = |address: SocketAddr| match bind_probe(address) {
        Ok(()) => true,
        Err(error) => {
            let no_ipv6 = address.is_ipv6()
                && (error.kind() == std::io::ErrorKind::AddrNotAvailable
                    || error.raw_os_error() == Some(libc::EAFNOSUPPORT));
            if !no_ipv6 && error.kind() != std::io::ErrorKind::AddrInUse {
                // Unexpected, and still treated as busy (fail closed).
                tracing::warn!(%address, port, %error, "loopback port probe failed");
            }
            no_ipv6
        }
    };
    bindable((Ipv4Addr::LOCALHOST, port).into())
        && bindable((Ipv4Addr::UNSPECIFIED, port).into())
        && bindable((Ipv6Addr::LOCALHOST, port).into())
}

/// Bind a new TCP socket to `address` and close it again.
fn bind_probe(address: std::net::SocketAddr) -> std::io::Result<()> {
    use std::mem::size_of;
    use std::os::fd::{FromRawFd, OwnedFd};

    let domain = if address.is_ipv6() {
        libc::AF_INET6
    } else {
        libc::AF_INET
    };
    // Close-on-exec from the start where the kernel allows it, so a child
    // another thread spawns meanwhile does not inherit a socket bound to a
    // reserved port.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let kind = libc::SOCK_STREAM;
    // SAFETY: plain socket creation with constant arguments; the descriptor is
    // owned (and closed) below.
    let fd = unsafe { libc::socket(domain, kind, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor nothing else owns; `OwnedFd` closes
    // it on every return path below.
    let _socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // macOS and the BSDs have no `SOCK_CLOEXEC`: set it right away. A narrow
    // window remains between `socket` and this call.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        // SAFETY: `fd` is a valid descriptor owned by `_socket`; F_SETFD only
        // changes its descriptor flags.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            // `_socket` closes `fd` as this returns.
            return Err(std::io::Error::last_os_error());
        }
    }
    let rc = match address {
        std::net::SocketAddr::V4(v4) => {
            // SAFETY: all-zero is a valid `sockaddr_in`.
            let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_port = v4.port().to_be();
            sin.sin_addr = libc::in_addr {
                s_addr: u32::from(*v4.ip()).to_be(),
            };
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            {
                sin.sin_len = size_of::<libc::sockaddr_in>() as u8;
            }
            // SAFETY: `sin` is a valid, fully initialised `sockaddr_in`.
            unsafe {
                libc::bind(
                    fd,
                    &sin as *const libc::sockaddr_in as *const libc::sockaddr,
                    size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            }
        }
        std::net::SocketAddr::V6(v6) => {
            // SAFETY: all-zero is a valid `sockaddr_in6`.
            let mut sin6: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sin6.sin6_port = v6.port().to_be();
            sin6.sin6_addr = libc::in6_addr {
                s6_addr: v6.ip().octets(),
            };
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            {
                sin6.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
            }
            // SAFETY: `sin6` is a valid, fully initialised `sockaddr_in6`.
            unsafe {
                libc::bind(
                    fd,
                    &sin6 as *const libc::sockaddr_in6 as *const libc::sockaddr,
                    size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                )
            }
        }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The first port of [`RESERVED_APPIUM_PORTS`] nothing listens on, as an
/// `http://127.0.0.1:<port>` endpoint with no path yet.
///
/// The probe binds and releases the port, so a race with another process
/// binding it in between remains; [`super::macos_appium::start_server`] then
/// fails on the busy port rather than serving somewhere unexpected.
pub fn allocate_reserved_endpoint() -> Result<String> {
    for port in RESERVED_APPIUM_PORTS {
        if loopback_port_is_free(port) {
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

/// A random port of [`RESERVED_WDA_PORTS`] for a new server's
/// WebDriverAgentMac: not in `taken` (the ports other sessions' servers were
/// given; WebDriverAgent binds only at a server's first WebDriver session, so
/// a probe alone would not see them) and free now.
///
/// Random rather than first-free so the port of a session is not predictable
/// from the number of sessions. Like [`allocate_reserved_endpoint`], the probe
/// races with another process binding the port before WebDriverAgent does; the
/// Mac2 driver then fails the WebDriver session on the busy port.
pub fn allocate_wda_port(taken: &[u16]) -> Result<u16> {
    pick_random_port(&RESERVED_WDA_PORTS, |port| {
        !taken.contains(&port) && loopback_port_is_free(port)
    })
    .ok_or_else(|| {
        anyhow!(
            "every port Agent Harbor reserves for the macOS WebDriverAgent ({}-{}) is in use; \
             stop a desktop session (`ah desktop session kill`) and try again",
            RESERVED_WDA_PORTS.start(),
            RESERVED_WDA_PORTS.end()
        )
    })
}

/// A port of `range`, tried in an order drawn from the OS random source, for
/// which `usable` holds; `None` when it holds for none. Only ports of `range`
/// are ever offered to `usable`.
fn pick_random_port(
    range: &RangeInclusive<u16>,
    mut usable: impl FnMut(u16) -> bool,
) -> Option<u16> {
    use rand::seq::SliceRandom;
    let mut order: Vec<u16> = range.clone().collect();
    order.shuffle(&mut rand::rngs::OsRng);
    order.into_iter().find(|&port| usable(port))
}

/// What a desktop session knows about its Appium server.
///
/// Persisted next to the session's `DesktopSession` metadata rather than inside
/// it. The domain type is a cross-platform contract with several struct-literal
/// construction sites, and this is a macOS-substrate detail: only the macOS
/// current-user path owns an Appium process it has to be able to find again
/// from a *different* `ah` process. Keeping it in a sidecar means no
/// cross-platform schema churn for a platform-local fact.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppiumServerRecord {
    /// Process id of the running `appium server`.
    pub pid: u32,
    /// Where it listens, including the secret base path; the same value as
    /// `DesktopSession::appium_endpoint` (SEC-498).
    pub endpoint: String,
    /// How many times this session's server has been restarted. Preserved
    /// across restarts, which is how a caller can tell recovery apart from a
    /// server that never died.
    pub restart_count: u32,
    /// The port of [`RESERVED_WDA_PORTS`] this server's
    /// WebDriverAgentMac listens on (SEC-764). `None` in a record written by an
    /// older build, whose server leaves WebDriverAgent on its default port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wda_port: Option<u16>,
}

/// The WebDriverAgent ports held by the servers of sessions other than
/// `own_session_id`, from the session records `records` (file name, contents)
/// of the metadata directory: only `<session>.appium.json` files of another
/// session that parse and whose server pid `alive` accepts.
pub fn wda_ports_held_by_others(
    own_session_id: &str,
    records: impl IntoIterator<Item = (String, Vec<u8>)>,
    alive: impl Fn(u32) -> bool,
) -> Vec<u16> {
    let own = format!("{own_session_id}.appium.json");
    records
        .into_iter()
        .filter(|(name, _)| name.ends_with(".appium.json") && *name != own)
        .filter_map(|(_, bytes)| serde_json::from_slice::<AppiumServerRecord>(&bytes).ok())
        .filter(|record| alive(record.pid))
        .filter_map(|record| record.wda_port)
        .collect()
}

/// Does `record` still name the server with pid `pid`? A start that failed
/// removes its record only then, so it never removes the record of a
/// replacement server saved in the meantime.
pub fn record_names_pid(record: Option<&AppiumServerRecord>, pid: u32) -> bool {
    record.is_some_and(|record| record.pid == pid)
}

/// Open (creating it `0600`, never through a link) and exclusively `flock`
/// the file at `path`, retrying for up to `timeout` while another process
/// holds it; the lock is released when the returned file is dropped.
#[cfg(unix)]
pub fn lock_exclusive(path: &Path, timeout: std::time::Duration) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("open lock file {}", path.display()))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            std::io::ErrorKind::WouldBlock => {
                bail!(
                    "another Agent Harbor process has held {} for over {} s; try again",
                    path.display(),
                    timeout.as_secs()
                )
            }
            _ => return Err(error).with_context(|| format!("lock {}", path.display())),
        }
    }
}

/// Stop the WebDriverAgentMac left listening on TCP `port` by a server that
/// was killed or crashed (SEC-764), unless `held_by_others` (the ports other
/// live sessions' servers were given) names the port: then the listener is
/// another session's. Only a process of this user whose command names
/// WebDriverAgent is signalled ([`wda_pids_to_stop`]). SIGTERM, then SIGKILL
/// after 3 s. Best effort: it reports nothing.
#[cfg(unix)]
pub fn stop_wda_listeners(port: u16, held_by_others: &[u16]) {
    // SAFETY: getuid cannot fail.
    let me = unsafe { libc::getuid() };
    let candidates = if held_by_others.contains(&port) {
        Vec::new()
    } else {
        listening_pids(port)
    };
    let pids = wda_pids_to_stop(
        port,
        held_by_others,
        &candidates,
        process_owner_and_command,
        me,
    );
    for &pid in &pids {
        // SAFETY: plain signal delivery to a pid checked above.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    // SAFETY: signal 0 delivers nothing; it only checks existence and
    // permission.
    let alive = |pid: u32| unsafe { libc::kill(pid as libc::pid_t, 0) == 0 };
    while pids.iter().any(|&pid| alive(pid)) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    for &pid in pids.iter().filter(|&&pid| alive(pid)) {
        // SAFETY: as above.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

/// Which of `candidates` (the pids listening on `port`) to stop: none when
/// another live session's server holds `port`; otherwise those `info` (owner
/// uid, command) attributes to `me` with a command naming WebDriverAgent (the
/// runner app, `WebDriverAgentRunner-Runner`), never pid 0, pid 1 or this
/// process, and never one whose owner or command is unknown.
fn wda_pids_to_stop(
    port: u16,
    held_by_others: &[u16],
    candidates: &[u32],
    info: impl Fn(u32) -> Option<(u32, String)>,
    me: u32,
) -> Vec<u32> {
    if held_by_others.contains(&port) {
        return Vec::new();
    }
    let own_pid = std::process::id();
    candidates
        .iter()
        .copied()
        .filter(|&pid| pid > 1 && pid != own_pid)
        .filter(|&pid| {
            info(pid).is_some_and(|(uid, command)| uid == me && command.contains("WebDriverAgent"))
        })
        .collect()
}

/// Pids `lsof` reports listening on TCP `port`.
#[cfg(unix)]
fn listening_pids(port: u16) -> Vec<u32> {
    use ah_process_output::ReliableOutput;
    let lsof = if cfg!(target_os = "macos") {
        "/usr/sbin/lsof"
    } else {
        "lsof"
    };
    let Ok(out) = std::process::Command::new(lsof)
        .arg("-nP")
        .arg(format!("-iTCP:{port}"))
        .args(["-sTCP:LISTEN", "-t"])
        .stdin(Stdio::null())
        .reliable_output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// The (effective) uid owning `pid` and its command (full path on macOS),
/// from `ps`.
#[cfg(unix)]
fn process_owner_and_command(pid: u32) -> Option<(u32, String)> {
    use ah_process_output::ReliableOutput;
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "uid=,comm=", "-p"])
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .reliable_output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let (uid, command) = line.split_once(char::is_whitespace)?;
    Some((uid.parse().ok()?, command.trim().to_string()))
}

/// The `alwaysMatch` capabilities of a Mac2 `POST /session`, bound to
/// `bundle_id` when one is given, and with WebDriverAgentMac on `wda_port`
/// (`appium:systemPort`, SEC-764) when one is given.
///
/// `noReset`/`skipAppKill` keep the driver from restarting or terminating the
/// target: a current-user session attaches to the application the operator (or
/// the test) already launched.
pub fn mac2_session_capabilities(
    bundle_id: Option<&str>,
    wda_port: Option<u16>,
) -> serde_json::Value {
    let mut always_match = serde_json::json!({
        "platformName": "mac",
        "appium:automationName": "Mac2",
        "appium:noReset": true,
        "appium:skipAppKill": true,
    });
    if let Some(bundle_id) = bundle_id {
        always_match["appium:bundleId"] = serde_json::Value::String(bundle_id.to_string());
    }
    if let Some(wda_port) = wda_port {
        always_match["appium:systemPort"] = serde_json::json!(wda_port);
    }
    always_match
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
/// `wda_port`, when given, becomes the server's `appium:systemPort` default
/// capability: every Mac2 session the server creates then starts
/// WebDriverAgentMac on that port rather than on 10100 (SEC-764), whatever
/// client asked for the session.
///
/// `dir` must be private ([`ensure_private_dir`]); the earlier file is removed
/// first and the new one created exclusively, so nothing that was in its place
/// is ever written through.
#[cfg(unix)]
pub fn write_server_config(
    dir: &Path,
    address: &ServerAddress,
    base_path: &str,
    wda_port: Option<u16>,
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
    let mut config = serde_json::json!({
        "server": {
            "address": address.host,
            "port": address.port,
            "base-path": base_path,
            "log-level": "info",
        }
    });
    if let Some(wda_port) = wda_port {
        config["server"]["default-capabilities"] =
            serde_json::json!({ "appium:systemPort": wda_port });
    }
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
        let config = write_server_config(&private, &address, &new_base_path(), None).unwrap();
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
        let config = write_server_config(&private, &address, &base, Some(47252)).unwrap();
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
        assert_eq!(
            parsed["server"]["default-capabilities"]["appium:systemPort"],
            47252
        );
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
        let config = write_server_config(&private, &address, &base, None).unwrap();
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

    /// Every loopback TCP listener of this user: (pid, command, address, port),
    /// from `lsof` with full command names.
    #[cfg(target_os = "macos")]
    fn tcp_listeners_of_this_user() -> Vec<(u32, String, String, u16)> {
        use ah_process_output::ReliableOutput;
        let uid = unsafe { libc::getuid() };
        let out = std::process::Command::new("lsof")
            .args(["-nP", "+c", "0", "-a", "-iTCP", "-sTCP:LISTEN", "-u"])
            .arg(uid.to_string())
            .args(["-F", "pcn"])
            .reliable_output()
            .expect("run lsof");
        let mut listeners = Vec::new();
        let (mut pid, mut command) = (0u32, String::new());
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let (tag, value) = line.split_at(line.len().min(1));
            match tag {
                "p" => pid = value.parse().unwrap_or(0),
                "c" => command = value.to_string(),
                "n" => {
                    let parsed = value
                        .rsplit_once(':')
                        .and_then(|(address, port)| Some((address, port.parse::<u16>().ok()?)));
                    if let Some((address, port)) = parsed {
                        listeners.push((pid, command.clone(), address.to_string(), port));
                    }
                }
                _ => {}
            }
        }
        listeners
    }

    /// SEC-764 against a real Mac2 session: WebDriverAgentMac, started for a
    /// session of a server launched the way a desktop session launches it,
    /// listens only on the port of [`RESERVED_WDA_PORTS`] the server was given
    /// (every TCP listener of every WebDriverAgent process is checked, so a
    /// listener anywhere else fails), only on loopback, never on the driver's
    /// default 10100, and stops when the server does. The session is created
    /// without `appium:systemPort`, so the server's default capability alone
    /// must place it. At the base WebDriverAgent listened on 10100.
    ///
    /// Needs a macOS GUI login with Accessibility granted, Xcode, and an Appium
    /// with the Mac2 driver: `AH_TEST_APPIUM_BIN=<appium> cargo test ... --
    /// --ignored a_real_mac2_session` (the flake's `appium` launcher works).
    /// The first run builds WebDriverAgent (~90 s).
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "needs a macOS GUI session, Xcode and a real Appium with Mac2 in AH_TEST_APPIUM_BIN"]
    async fn a_real_mac2_session_runs_webdriveragent_only_on_its_reserved_port() {
        use super::super::macos_appium::Mac2Client;

        let appium = std::path::PathBuf::from(
            std::env::var_os("AH_TEST_APPIUM_BIN").expect("AH_TEST_APPIUM_BIN names an Appium"),
        );
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", MAC2_DEFAULT_SYSTEM_PORT)).is_err(),
            "precondition: something already listens on {MAC2_DEFAULT_SYSTEM_PORT}; stop it first"
        );
        // Without the grant the test cannot run; it must fail, never pass.
        // macOS attributes the grant to the responsible app (the terminal or
        // IDE that launched the test), which this check also reflects.
        if !super::super::macos_substrate::is_trusted(false) {
            panic!(
                "NOT RUN: no Mac2 permission (Accessibility not granted to {}); grant it to \
                 the app that runs this test in System Settings > Privacy & Security",
                std::env::current_exe()
                    .map(|exe| exe.display().to_string())
                    .unwrap_or_else(|_| "this test process".into())
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("private");
        let address = parse_endpoint(&allocate_reserved_endpoint().unwrap()).unwrap();
        let base = new_base_path();
        let wda = allocate_wda_port(&[]).unwrap();
        let config = write_server_config(&private, &address, &base, Some(wda)).unwrap();
        let host = detached_sleep(900);
        let server = spawn_guarded(&appium, &config, &private.join("appium.log"), host).unwrap();

        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline
            && http_status(address.port, "GET", &format!("{base}/status")) != 200
        {
            std::thread::sleep(Duration::from_millis(500));
        }
        let client = Mac2Client::new(&endpoint_with_base_path(&address, &base));
        let session = client.create_session(None).await;

        let listeners = tcp_listeners_of_this_user();
        let wda_pids: std::collections::BTreeSet<u32> = listeners
            .iter()
            .filter(|(_, command, _, port)| {
                command.contains("WebDriverAgent")
                    || *port == wda
                    || *port == MAC2_DEFAULT_SYSTEM_PORT
            })
            .map(|(pid, ..)| *pid)
            .filter(|pid| *pid != server)
            .collect();
        let wda_listeners: Vec<_> =
            listeners.iter().filter(|(pid, ..)| wda_pids.contains(pid)).cloned().collect();
        let default_open =
            std::net::TcpStream::connect(("127.0.0.1", MAC2_DEFAULT_SYSTEM_PORT)).is_ok();

        if let Ok(id) = &session {
            client.delete_session(id).await;
        }
        kill_quietly(host);
        let stopped = wait_gone(server, Duration::from_secs(30));
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline && std::net::TcpStream::connect(("127.0.0.1", wda)).is_ok()
        {
            std::thread::sleep(Duration::from_millis(250));
        }
        let wda_open_after = std::net::TcpStream::connect(("127.0.0.1", wda)).is_ok();
        kill_quietly(server);

        let log = std::fs::read_to_string(private.join("appium.log")).unwrap_or_default();
        let tail: String = log.lines().rev().take(40).collect::<Vec<_>>().join("\n");
        let id = session.unwrap_or_else(|e| {
            let error = format!("{e:#}");
            let lower = error.to_lowercase();
            // XCTest automation mode off, Accessibility revoked, a declined
            // authorization prompt: the session could not run, not a pass.
            if [
                "not authorized",
                "accessibility",
                "automation mode",
                "ktccservice",
                "not permitted to",
            ]
            .iter()
            .any(|needle| lower.contains(needle))
            {
                panic!(
                    "NOT RUN (likely missing Mac2 permission): {error}\nAppium log tail:\n{tail}"
                );
            }
            panic!("control: a Mac2 session opens: {error}\nAppium log tail:\n{tail}")
        });
        assert!(!id.is_empty());
        assert!(
            !wda_listeners.is_empty(),
            "control: no WebDriverAgent listener found; listeners: {listeners:?}"
        );
        for (pid, command, addr, port) in &wda_listeners {
            assert!(
                RESERVED_WDA_PORTS.contains(port) && *port == wda,
                "WebDriverAgent ({command}, pid {pid}) listens on {addr}:{port}, outside its \
                 reserved port {wda}: {wda_listeners:?}"
            );
            assert!(
                addr == "127.0.0.1" || addr == "[::1]" || addr == "localhost",
                "WebDriverAgent ({command}, pid {pid}) listens beyond loopback on {addr}:{port}"
            );
        }
        assert!(
            !default_open,
            "something listens on WebDriverAgent's default port {MAC2_DEFAULT_SYSTEM_PORT}"
        );
        assert!(stopped, "the real Appium outlived its host");
        assert!(
            !wda_open_after,
            "WebDriverAgent kept listening on {wda} after its Appium server stopped"
        );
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

    /// The allocators hand out only reserved ports, which is what lets the
    /// sandbox deny them all; the denied list covers both ranges and
    /// WebDriverAgent's default port (SEC-764).
    #[test]
    fn servers_listen_only_on_ports_the_sandbox_denies() {
        let endpoint = allocate_reserved_endpoint().unwrap();
        let port = parse_endpoint(&endpoint).unwrap().port;
        assert!(RESERVED_APPIUM_PORTS.contains(&port), "{endpoint}");
        let wda = allocate_wda_port(&[]).unwrap();
        assert!(RESERVED_WDA_PORTS.contains(&wda), "{wda}");
        let denied = sandbox_denied_loopback_ports();
        assert!(denied.contains(&port));
        assert!(denied.contains(&wda));
        assert!(RESERVED_APPIUM_PORTS.clone().all(|p| denied.contains(&p)));
        assert!(
            RESERVED_WDA_PORTS.clone().all(|p| denied.contains(&p)),
            "a WebDriverAgent port is missing from the sandbox's deny list: {denied:?}"
        );
        assert!(denied.contains(&MAC2_DEFAULT_SYSTEM_PORT));
        assert!(
            !RESERVED_WDA_PORTS.contains(&MAC2_DEFAULT_SYSTEM_PORT)
                && RESERVED_APPIUM_PORTS.end() < RESERVED_WDA_PORTS.start(),
            "the ranges overlap each other or the default"
        );
    }

    /// SEC-764: the WebDriverAgent picker offers the probe only ports of the
    /// reserved range, returns only those, and varies its answer (a fixed
    /// port, like the driver's 10100, would be predictable).
    #[test]
    fn the_wda_picker_stays_in_its_range_and_is_random() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            let mut offered = Vec::new();
            let port = pick_random_port(&RESERVED_WDA_PORTS, |p| {
                offered.push(p);
                true
            })
            .unwrap();
            assert!(RESERVED_WDA_PORTS.contains(&port), "{port}");
            assert!(
                offered.iter().all(|p| RESERVED_WDA_PORTS.contains(p)),
                "probed outside the range: {offered:?}"
            );
            seen.insert(port);
        }
        assert!(
            seen.len() > 1,
            "200 picks all returned {seen:?}: the order is not random"
        );
        // Only the one usable port is ever returned.
        let only = *RESERVED_WDA_PORTS.start() + 7;
        assert_eq!(
            pick_random_port(&RESERVED_WDA_PORTS, |p| p == only),
            Some(only)
        );
    }

    /// SEC-764: a session's capabilities ask for WebDriverAgent on the port
    /// the server was given, which is one of the reserved range.
    #[test]
    fn a_mac2_session_asks_for_its_reserved_wda_port() {
        let wda = allocate_wda_port(&[]).unwrap();
        let caps = mac2_session_capabilities(Some("com.apple.Terminal"), Some(wda));
        let asked = caps["appium:systemPort"].as_u64().expect("appium:systemPort is set");
        assert!(
            RESERVED_WDA_PORTS.contains(&(asked as u16)) && asked == u64::from(wda),
            "{caps}"
        );
        assert_eq!(caps["appium:automationName"], "Mac2");
        assert_eq!(caps["appium:bundleId"], "com.apple.Terminal");
        assert!(mac2_session_capabilities(None, None).get("appium:systemPort").is_none());
    }

    /// SEC-764: the ports other sessions hold come only from other sessions'
    /// records that parse and whose server is alive.
    #[test]
    fn wda_ports_held_by_others_skips_own_dead_and_unparseable_records() {
        let record = |pid: u32, port: Option<u16>| {
            serde_json::to_vec(&AppiumServerRecord {
                pid,
                endpoint: "http://127.0.0.1:47230/ah-x".into(),
                restart_count: 0,
                wda_port: port,
            })
            .unwrap()
        };
        let records = vec![
            ("own.appium.json".to_string(), record(10, Some(47250))),
            ("live.appium.json".to_string(), record(11, Some(47251))),
            ("dead.appium.json".to_string(), record(12, Some(47252))),
            ("old.appium.json".to_string(), record(13, None)),
            ("broken.appium.json".to_string(), b"{not json".to_vec()),
            ("other.json".to_string(), record(14, Some(47254))),
        ];
        let ports = wda_ports_held_by_others("own", records, |pid| pid != 12);
        assert_eq!(ports, vec![47251]);
    }

    /// A record written before SEC-764 has no `wdaPort` and still loads; one
    /// without a port does not write the key.
    #[test]
    fn a_record_without_a_wda_port_still_loads() {
        let old: AppiumServerRecord = serde_json::from_str(
            r#"{"pid":42,"endpoint":"http://127.0.0.1:47230/ah-x","restartCount":1}"#,
        )
        .unwrap();
        assert_eq!(old.wda_port, None);
        assert_eq!(old.pid, 42);
        assert!(!serde_json::to_string(&old).unwrap().contains("wdaPort"));
        let new: AppiumServerRecord =
            serde_json::from_str(r#"{"pid":42,"endpoint":"e","restartCount":0,"wdaPort":47255}"#)
                .unwrap();
        assert_eq!(new.wda_port, Some(47255));
    }

    /// Only this user's WebDriverAgent processes are signalled, never pid 0/1
    /// or ourselves, and nothing at all on a port another live session holds.
    #[test]
    fn only_this_users_webdriveragent_is_stopped() {
        let me = 501;
        let own = std::process::id();
        let runner = "/Users/u/Library/Developer/Xcode/DerivedData/WebDriverAgentMac-x/Build/\
                      Products/Debug/WebDriverAgentRunner-Runner.app/Contents/MacOS/\
                      WebDriverAgentRunner-Runner";
        let info = |pid: u32| match pid {
            0 | 1 | 100 | 101 => Some((me, runner.to_string())),
            102 => Some((me, "/usr/bin/python3".to_string())),
            200 => Some((0, runner.to_string())),
            _ if pid == own => Some((me, runner.to_string())),
            _ => None,
        };
        let candidates = [0, 1, 100, 101, 102, 200, 300, own];
        assert_eq!(
            wda_pids_to_stop(47251, &[], &candidates, info, me),
            vec![100, 101]
        );
        assert_eq!(
            wda_pids_to_stop(47251, &[47250, 47251], &candidates, info, me),
            Vec::<u32>::new(),
            "another live session's WebDriverAgent was selected"
        );
    }

    /// A failed start removes its record only while the record still names
    /// its own server.
    #[test]
    fn a_failed_start_keeps_a_replacements_record() {
        let record = |pid| AppiumServerRecord {
            pid,
            endpoint: "e".into(),
            restart_count: 0,
            wda_port: Some(47250),
        };
        assert!(record_names_pid(Some(&record(7)), 7));
        assert!(!record_names_pid(Some(&record(8)), 7));
        assert!(!record_names_pid(None, 7));
    }

    /// A port something listens on beside loopback IPv4 — the wildcard, or
    /// [::1] — is not free, though a 127.0.0.1 bind alone may succeed.
    #[test]
    fn a_port_held_on_ipv6_or_the_wildcard_is_not_free() {
        for address in [
            std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
            std::net::SocketAddr::from((std::net::Ipv4Addr::UNSPECIFIED, 0)),
        ] {
            let Ok(listener) = std::net::TcpListener::bind(address) else {
                continue; // no IPv6 on this host
            };
            let port = listener.local_addr().unwrap().port();
            assert!(
                !loopback_port_is_free(port),
                "a port listened on at {address} was judged free"
            );
            drop(listener);
        }
    }

    /// SEC-764: a full range is an error, never a port outside it; ports
    /// other sessions were given are skipped even while nothing listens on
    /// them yet.
    #[test]
    fn the_wda_picker_fails_when_the_range_is_exhausted() {
        assert_eq!(pick_random_port(&RESERVED_WDA_PORTS, |_| false), None);
        let all: Vec<u16> = RESERVED_WDA_PORTS.collect();
        let error = allocate_wda_port(&all).unwrap_err().to_string();
        assert!(error.contains("47250-47265"), "{error}");
        let mut most = all.clone();
        let spare = most.remove(3);
        // A port nobody else was given but something listens on is skipped
        // too; asserted only when this test is what holds it.
        if let Ok(held) = std::net::TcpListener::bind(("127.0.0.1", spare)) {
            let error = allocate_wda_port(&most).unwrap_err().to_string();
            assert!(error.contains("47250-47265"), "{error}");
            drop(held);
        }
        // Released, it is the only answer. A parallel test may probe it for a
        // moment, so retry briefly; a port held for good by another process on
        // this host proves nothing either way.
        let mut answer = None;
        for _ in 0..50 {
            if let Ok(port) = allocate_wda_port(&most) {
                answer = Some(port);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if answer.is_some() || loopback_port_is_free(spare) {
            assert_eq!(answer, Some(spare));
        }
    }
}
